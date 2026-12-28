//! Gateway-owned, append-only invocation history. A synchronized admission
//! precedes dispatch; a missing completion after disconnect/crash means unknown.
//! No caller payloads, response bodies, credentials or MCP session IDs are stored.
mod completion;
mod projection;
pub(crate) mod search;
mod storage;
use projection::{read_page, read_recent, recent_call, recent_value, tool_actor, tool_summary};

use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use axum::http::Method;
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use serde_json::{Value, json};

use super::{
    audit::ToolObservation,
    journal_actor::{self, Authors},
};

const MAX_RECORD_BYTES: usize = 2048;
const COMPLETION_RESERVE: u64 = 512;
const IDENTIFY_RESERVE: u64 = 256;
const OUTCOME_RESERVE: u64 = COMPLETION_RESERVE + IDENTIFY_RESERVE;
pub(super) const MAX_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(super) struct JournalError;

impl std::fmt::Display for JournalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Gateway invocation journal unavailable")
    }
}
impl std::error::Error for JournalError {}

#[derive(Clone)]
pub(super) struct AuditJournal(Arc<Mutex<JournalFile>>);
struct JournalFile {
    file: File,
    bytes: u64,
    cap: u64,
    pending: u64,
    poisoned: bool,
    calls: Vec<IndexedCall>,
    authors: Authors,
    tool_count: usize,
    updates: tokio::sync::watch::Sender<u64>,
    sink_notify: Option<std::sync::Arc<tokio::sync::Notify>>,
}
#[derive(Clone)]
struct IndexedCall {
    fields: search::Fields,
    started_at: u64,
    completed_at: Option<u64>,
    tool: Option<String>,
    // Only admissions created in this process can still be active.
    active: bool,
}

/// An admitted call has exactly one durable terminal record on EOF or on
/// ordinary cancellation/disconnect. After a process crash, unmatched started
/// records are reported as interrupted on recovery (never as successful).
pub(super) struct AuditTicket {
    journal: AuditJournal,
    id: u64,
    started: std::time::Instant,
    finalized: bool,
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis())
}

fn serialize(record: Value) -> Result<Vec<u8>, JournalError> {
    let mut bytes = serde_json::to_vec(&record).map_err(|_| JournalError)?;
    if bytes.len() + 1 > MAX_RECORD_BYTES {
        return Err(JournalError);
    }
    bytes.push(b'\n');
    Ok(bytes)
}
fn valid_call_identity(service: &str, principal: &VerifiedPrincipal) -> bool {
    service.len() <= 96
        && service
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        && principal.subject.len() <= 256
        && principal.client_id.len() <= 256
}

fn started_record(service: &str, principal: &VerifiedPrincipal, method: &Method) -> Value {
    json!({
        "event":"started", "at_ms":now_ms(), "service":service,
        "subject":principal.subject, "client_id":principal.client_id,
        // Private journal only; never put the login in public recent snapshots.
        "oidc_login": (principal.username != principal.subject
            && !principal.username.is_empty()
            && principal.username.len() <= 128
            && principal.username.chars().all(|c| !c.is_control()))
            .then_some(principal.username.as_str()),
        "http_method":method.as_str(),
    })
}

fn reserve_started_capacity(inner: &JournalFile, data_len: usize) -> Result<(), JournalError> {
    let reserve = (inner.pending + 1).saturating_mul(OUTCOME_RESERVE);
    if inner
        .bytes
        .saturating_add(data_len as u64)
        .saturating_add(reserve)
        > inner.cap
    {
        return Err(JournalError);
    }
    Ok(())
}

fn append_started(inner: &mut JournalFile, mut value: Value) -> Result<u64, JournalError> {
    let id = inner.bytes;
    value["id"] = json!(id);
    inner.authors.project(&mut value);
    let data = serialize(value.clone())?;
    reserve_started_capacity(inner, data.len())?;
    inner.append(&data)?;
    inner.authors.learn(&value);
    inner.calls.push(IndexedCall {
        fields: search::Fields::started(&value, true),
        started_at: id,
        completed_at: None,
        tool: None,
        active: true,
    });
    inner.pending += 1;
    Ok(id)
}

fn call_index(inner: &JournalFile, id: u64) -> Result<usize, JournalError> {
    inner
        .calls
        .binary_search_by_key(&id, |call| call.started_at)
        .map_err(|_| JournalError)
}
fn append_identified(inner: &mut JournalFile, id: u64, tool: String) -> Result<(), JournalError> {
    let index = call_index(inner, id)?;
    if inner.calls[index].tool.is_some() {
        return Ok(());
    }
    if !inner.calls[index].active {
        return Err(JournalError);
    }
    let data = serialize(json!({"event":"identified", "id":id, "tool":tool}))?;
    if data.len() as u64 > IDENTIFY_RESERVE {
        return Err(JournalError);
    }
    inner.append(&data)?;
    inner.calls[index].tool = Some(tool);
    inner.tool_count += 1;
    publish_change(inner);
    Ok(())
}

fn append_started_ticket(
    journal: AuditJournal,
    value: Value,
    started: std::time::Instant,
) -> Result<AuditTicket, JournalError> {
    let id = {
        let mut inner = journal.0.lock().map_err(|_| JournalError)?;
        append_started(&mut inner, value)?
    };
    Ok(AuditTicket {
        journal,
        id,
        started,
        finalized: false,
    })
}

impl AuditJournal {
    pub(super) async fn wait_for_change(&self, after: u64) -> Result<(), JournalError> {
        let mut receiver = {
            let inner = self.0.lock().map_err(|_| JournalError)?;
            if inner.bytes != after {
                return Ok(());
            }
            inner.updates.subscribe()
        };
        let _ = tokio::time::timeout(std::time::Duration::from_secs(4), receiver.changed()).await;
        Ok(())
    }

    pub(super) fn watch_changes(
        &self,
    ) -> Result<std::sync::Arc<tokio::sync::Notify>, JournalError> {
        let mut inner = self.0.lock().map_err(|_| JournalError)?;
        let notify = inner
            .sink_notify
            .get_or_insert_with(|| std::sync::Arc::new(tokio::sync::Notify::new()));
        Ok(notify.clone())
    }

    #[cfg(test)]
    pub(super) async fn begin(
        &self,
        service: &str,
        principal: &VerifiedPrincipal,
        method: &Method,
    ) -> Result<AuditTicket, JournalError> {
        self.begin_session(service, principal, method, None).await
    }

    pub(super) async fn begin_session(
        &self,
        service: &str,
        principal: &VerifiedPrincipal,
        method: &Method,
        session: Option<u128>,
    ) -> Result<AuditTicket, JournalError> {
        if !valid_call_identity(service, principal) {
            return Err(JournalError);
        }
        let mut value = started_record(service, principal, method);
        if let Some(label) = session {
            value["session_label"] = json!(format!("session-{label:032x}"));
        }
        let journal = self.clone();
        let started = std::time::Instant::now();
        tokio::task::spawn_blocking(move || append_started_ticket(journal, value, started))
            .await
            .map_err(|_| JournalError)?
    }

    /// Persist only the validated tool name after the request body is parsed,
    /// before the upstream Hand starts executing that tool. Never persist args.
    #[cfg(test)]
    pub(super) async fn has_tool(&self, id: u64) -> Result<bool, JournalError> {
        let journal = self.clone();
        tokio::task::spawn_blocking(move || {
            let inner = journal.0.lock().map_err(|_| JournalError)?;
            projection::contains_tool(&inner, id)
        })
        .await
        .map_err(|_| JournalError)?
    }

    pub(super) async fn tool_summary(&self, id: u64) -> Result<Option<Value>, JournalError> {
        let journal = self.clone();
        tokio::task::spawn_blocking(move || {
            let inner = journal.0.lock().map_err(|_| JournalError)?;
            tool_summary(&inner, id)
        })
        .await
        .map_err(|_| JournalError)?
    }

    pub(super) async fn tool_actor(&self, id: u64) -> Result<Option<Value>, JournalError> {
        let journal = self.clone();
        tokio::task::spawn_blocking(move || {
            let inner = journal.0.lock().map_err(|_| JournalError)?;
            tool_actor(&inner, id)
        })
        .await
        .map_err(|_| JournalError)?
    }

    pub(super) async fn tool_actors(&self, ids: Vec<u64>) -> Result<Vec<Value>, JournalError> {
        if ids.len() > 100 {
            return Err(JournalError);
        }
        let journal = self.clone();
        tokio::task::spawn_blocking(move || {
            let inner = journal.0.lock().map_err(|_| JournalError)?;
            ids.into_iter()
                .map(|id| {
                    let actor = tool_actor(&inner, id)?.unwrap_or(Value::Null);
                    Ok(json!({"id":id,"actor":actor}))
                })
                .collect()
        })
        .await
        .map_err(|_| JournalError)?
    }

    pub(super) async fn identify(&self, id: u64, tool: String) -> Result<(), JournalError> {
        if !super::audit::valid_name(&tool) {
            return Err(JournalError);
        }
        let journal = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut inner = journal.0.lock().map_err(|_| JournalError)?;
            append_identified(&mut inner, id, tool)
        })
        .await
        .map_err(|_| JournalError)?
    }

    /// Read a bounded whole-line page for the existing private Gateway identity
    /// contract. The reader never mutates the journal or acquires its writer lock.
    pub(super) async fn page(&self, cursor: u64, max_bytes: usize) -> Result<Value, JournalError> {
        if !(2048..=65536).contains(&max_bytes) {
            return Err(JournalError);
        }
        let journal = self.clone();
        tokio::task::spawn_blocking(move || {
            let inner = journal.0.lock().map_err(|_| JournalError)?;
            read_page(&inner, cursor, max_bytes)
        })
        .await
        .map_err(|_| JournalError)?
    }

    /// Durable, indexed and paginated projection of all retained public MCP
    /// exchanges. No request/response payload or principal leaves Gateway.
    /// A finite journal capacity still requires an explicit archival policy.
    pub(super) async fn recent(
        &self,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Value, JournalError> {
        if !(1..=100).contains(&limit) {
            return Err(JournalError);
        }
        let journal = self.clone();
        tokio::task::spawn_blocking(move || {
            let inner = journal.0.lock().map_err(|_| JournalError)?;
            read_recent(&inner, before, limit)
        })
        .await
        .map_err(|_| JournalError)?
    }

    /// Test-only bulk reader; production readers use bounded pages.
    #[cfg(test)]
    fn read_all(&self) -> Result<Vec<Value>, JournalError> {
        let inner = self.0.lock().map_err(|_| JournalError)?;
        let mut file = inner.file.try_clone().map_err(|_| JournalError)?;
        file.seek(SeekFrom::Start(0)).map_err(|_| JournalError)?;
        let reader = BufReader::new(file);
        reader
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(&line.map_err(|_| JournalError)?)
                    .map_err(|_| JournalError)
            })
            .collect()
    }
}

fn publish_change(inner: &JournalFile) {
    inner.updates.send_replace(inner.bytes);
    if let Some(notify) = &inner.sink_notify {
        notify.notify_one();
    }
}

#[cfg(test)]
mod tests;
