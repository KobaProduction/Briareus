//! Gateway-owned, append-only invocation history. A synchronized admission
//! precedes dispatch; a missing completion after disconnect/crash means unknown.
//! No caller payloads, response bodies, credentials or MCP session IDs are stored.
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

use super::audit::ToolObservation;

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
    tool_count: usize,
}
#[derive(Clone)]
struct IndexedCall {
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
fn replay_record(calls: &mut Vec<IndexedCall>, record: &Value, offset: u64) {
    match record.get("event").and_then(Value::as_str) {
        Some("started") if record.get("id").and_then(Value::as_u64) == Some(offset) => {
            calls.push(IndexedCall {
                started_at: offset,
                completed_at: None,
                tool: None,
                active: false,
            });
        }
        Some("identified" | "completed") => {
            let Some(id) = record.get("id").and_then(Value::as_u64) else {
                return;
            };
            let Ok(index) = calls.binary_search_by_key(&id, |c| c.started_at) else {
                return;
            };
            if calls[index].tool.is_none()
                && let Some(name) = record.get("tool").and_then(Value::as_str)
                && super::audit::valid_name(name)
            {
                calls[index].tool = Some(name.to_string());
            }
            if record["event"] == "completed" {
                calls[index].completed_at = Some(offset);
                calls[index].active = false;
            }
        }
        _ => {}
    }
}

fn read_record(file: &mut File, offset: u64) -> Result<Value, JournalError> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|_| JournalError)?;
    let mut bytes = Vec::new();
    let mut limited = BufReader::new(std::io::Read::take(file, (MAX_RECORD_BYTES + 1) as u64));
    let n = limited
        .read_until(b'\n', &mut bytes)
        .map_err(|_| JournalError)?;
    if n == 0 || n > MAX_RECORD_BYTES || bytes.last() != Some(&b'\n') {
        return Err(JournalError);
    }
    serde_json::from_slice(&bytes).map_err(|_| JournalError)
}

impl JournalFile {
    fn append(&mut self, data: &[u8]) -> Result<(), JournalError> {
        if self.poisoned {
            return Err(JournalError);
        }
        let write = (|| {
            self.file.seek(SeekFrom::End(0)).map_err(|_| JournalError)?;
            self.file.write_all(data).map_err(|_| JournalError)?;
            self.file.sync_data().map_err(|_| JournalError)
        })();
        if write.is_err() {
            self.poisoned = true;
            return Err(JournalError);
        }
        self.bytes += data.len() as u64;
        Ok(())
    }
}

impl AuditJournal {
    /// A private persistent directory must be mounted writable by the Gateway
    /// UID. Never silently create another in-memory or temporary audit store.
    pub(super) fn open(root: &Path, max_bytes: u64) -> Result<Self, JournalError> {
        if !root.is_absolute() || !(65536..=1_073_741_824).contains(&max_bytes) {
            return Err(JournalError);
        }
        fs::create_dir_all(root).map_err(|_| JournalError)?;
        let root_meta = fs::symlink_metadata(root).map_err(|_| JournalError)?;
        if !root_meta.file_type().is_dir() {
            return Err(JournalError);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if root_meta.permissions().mode() & 0o077 != 0 {
                fs::set_permissions(root, fs::Permissions::from_mode(0o700))
                    .map_err(|_| JournalError)?;
            }
        }
        let path = root.join("events.ndjson");
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if !meta.file_type().is_file() {
                return Err(JournalError);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                if meta.nlink() != 1 || meta.permissions().mode() & 0o077 != 0 {
                    return Err(JournalError);
                }
            }
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path).map_err(|_| JournalError)?;
        file.try_lock().map_err(|_| JournalError)?;
        let bytes = file.metadata().map_err(|_| JournalError)?.len();
        if bytes > max_bytes {
            return Err(JournalError);
        }
        let mut reader = BufReader::new(file.try_clone().map_err(|_| JournalError)?);
        let mut length = 0u64;
        let mut calls: Vec<IndexedCall> = Vec::new();
        while length < bytes {
            let mut line = Vec::new();
            let n = std::io::Read::take(&mut reader, (MAX_RECORD_BYTES + 1) as u64)
                .read_until(b'\n', &mut line)
                .map_err(|_| JournalError)?;
            if n == 0 || n > MAX_RECORD_BYTES || line.last() != Some(&b'\n') {
                return Err(JournalError);
            }
            let record: Value = serde_json::from_slice(&line).map_err(|_| JournalError)?;
            replay_record(&mut calls, &record, length);
            length += n as u64;
        }
        file.seek(SeekFrom::End(0)).map_err(|_| JournalError)?;
        Ok(Self(Arc::new(Mutex::new(JournalFile {
            file,
            bytes,
            cap: max_bytes,
            pending: 0,
            poisoned: false,
            tool_count: calls.iter().filter(|entry| entry.tool.is_some()).count(),
            calls,
        }))))
    }

    pub(super) async fn begin(
        &self,
        service: &str,
        principal: &VerifiedPrincipal,
        method: &Method,
    ) -> Result<AuditTicket, JournalError> {
        if service.len() > 96
            || !service
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || principal.subject.len() > 256
            || principal.client_id.len() > 256
        {
            return Err(JournalError);
        }
        let value = json!({
            "event":"started", "at_ms":now_ms(), "service":service,
            "subject":principal.subject, "client_id":principal.client_id,
            "http_method":method.as_str(),
        });
        let journal = self.clone();
        let started = std::time::Instant::now();
        tokio::task::spawn_blocking(move || {
            let mut inner = journal.0.lock().map_err(|_| JournalError)?;
            let id = inner.bytes;
            let mut value = value;
            value["id"] = json!(id);
            let data = serialize(value)?;
            let reserve = (inner.pending + 1).saturating_mul(OUTCOME_RESERVE);
            if inner
                .bytes
                .saturating_add(data.len() as u64)
                .saturating_add(reserve)
                > inner.cap
            {
                return Err(JournalError);
            }
            inner.append(&data)?;
            inner.calls.push(IndexedCall {
                started_at: id,
                completed_at: None,
                tool: None,
                active: true,
            });
            inner.pending += 1;
            drop(inner);
            Ok(AuditTicket {
                journal,
                id,
                started,
                finalized: false,
            })
        })
        .await
        .map_err(|_| JournalError)?
    }

    /// Persist only the validated tool name after the request body is parsed,
    /// before the upstream Hand starts executing that tool. Never persist args.
    pub(super) async fn identify(&self, id: u64, tool: String) -> Result<(), JournalError> {
        if !super::audit::valid_name(&tool) {
            return Err(JournalError);
        }
        let journal = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut inner = journal.0.lock().map_err(|_| JournalError)?;
            let index = inner
                .calls
                .binary_search_by_key(&id, |c| c.started_at)
                .map_err(|_| JournalError)?;
            if inner.calls[index].tool.is_some() {
                return Ok(());
            }
            if !inner.calls[index].active {
                return Err(JournalError);
            }
            let value = json!({"event":"identified", "id":id, "tool":tool});
            let data = serialize(value)?;
            if data.len() as u64 > IDENTIFY_RESERVE {
                return Err(JournalError);
            }
            inner.append(&data)?;
            inner.calls[index].tool = Some(tool);
            inner.tool_count += 1;
            Ok(())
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
            if inner.poisoned || cursor > inner.bytes {
                return Err(JournalError);
            }
            let mut reader = inner.file.try_clone().map_err(|_| JournalError)?;
            if cursor > 0 {
                reader
                    .seek(SeekFrom::Start(cursor - 1))
                    .map_err(|_| JournalError)?;
                let mut last = [0u8];
                std::io::Read::read_exact(&mut reader, &mut last).map_err(|_| JournalError)?;
                if last[0] != b'\n' {
                    return Err(JournalError);
                }
            }
            reader
                .seek(SeekFrom::Start(cursor))
                .map_err(|_| JournalError)?;
            let mut reader = BufReader::new(reader);
            let mut next = cursor;
            let mut records = Vec::new();
            while next < inner.bytes && records.len() < 128 {
                let mut bytes = Vec::new();
                let n = std::io::Read::take(&mut reader, (MAX_RECORD_BYTES + 1) as u64)
                    .read_until(b'\n', &mut bytes)
                    .map_err(|_| JournalError)?;
                if n == 0 || n > MAX_RECORD_BYTES || bytes.last() != Some(&b'\n') {
                    return Err(JournalError);
                }
                if next.saturating_sub(cursor).saturating_add(n as u64) > max_bytes as u64 {
                    if next == cursor {
                        return Err(JournalError);
                    }
                    break;
                }
                records.push(serde_json::from_slice::<Value>(&bytes).map_err(|_| JournalError)?);
                next += n as u64;
            }
            Ok(
                json!({"cursor":cursor,"next_cursor":next,"eof":next == inner.bytes,
                "records":records,"total_bytes":inner.bytes,"limit_bytes":inner.cap,"version":1}),
            )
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
            if inner.poisoned { return Err(JournalError); }
            let end = before.map_or(inner.calls.len(), |cursor| {
                inner.calls.partition_point(|entry| entry.started_at < cursor)
            });
            let selected: Vec<_> = inner.calls[..end].iter().rev()
                .filter(|call| call.tool.is_some()).take(limit + 1).collect();
            let has_more = selected.len() > limit;
            let mut reader = inner.file.try_clone().map_err(|_| JournalError)?;
            let mut records = Vec::with_capacity(limit);
            for call in selected.into_iter().take(limit) {
                let started = read_record(&mut reader, call.started_at)?;
                let completed = call.completed_at.map(|offset| read_record(&mut reader, offset)).transpose()?;
                let phase = match completed.as_ref() {
                    Some(record) if record.get("mcp_outcome").and_then(Value::as_str) == Some("interrupted") => "interrupted",
                    Some(_) => "finished",
                    None if call.active => "processing",
                    // A previous Gateway instance cannot still own an in-flight call.
                    None => "interrupted",
                };
                records.push(json!({
                    "phase":phase,
                    "id":call.started_at,
                    "service":started.get("service").and_then(Value::as_str).unwrap_or(""),
                    "occurred_at_ms":started.get("at_ms").and_then(Value::as_u64).unwrap_or(0),
                    "tool":call.tool,
                    "http_status":completed.as_ref().and_then(|v|v.get("http_status")).cloned().unwrap_or(Value::Null),
                    "mcp_outcome":completed.as_ref().and_then(|v|v.get("mcp_outcome")).cloned().unwrap_or(Value::Null),
                    "duration_ms":completed.as_ref().and_then(|v|v.get("duration_ms")).cloned().unwrap_or(Value::Null),
                }));
            }
            Ok(json!({
                "version":1,"records":records,"limit":limit,
                "total_calls":inner.tool_count,
                "has_more":has_more,
                "next_before":records.last().and_then(|v|v.get("id")).cloned().unwrap_or(Value::Null),
                "journal_bytes":inner.bytes,"journal_limit_bytes":inner.cap,
                "scan_limited":false
            }))
        }).await.map_err(|_| JournalError)?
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

impl AuditTicket {
    pub(super) fn id(&self) -> u64 {
        self.id
    }

    pub(super) async fn complete(
        mut self,
        http_status: u16,
        tool: Option<ToolObservation>,
    ) -> Result<(), JournalError> {
        let status = tool.as_ref().map_or("unknown", |tool| tool.outcome.name());
        let tool_name = tool.map(|tool| tool.tool);
        let value = json!({
            "event":"completed", "id":self.id, "at_ms":now_ms(),
            "duration_ms":self.started.elapsed().as_secs_f64()*1000.0,
            "http_status":http_status, "mcp_outcome":status,
            "tool":tool_name.clone(),
        });
        let id = self.id;
        let journal = self.journal.clone();
        tokio::task::spawn_blocking(move || {
            let mut inner = journal.0.lock().map_err(|_| JournalError)?;
            let index = inner
                .calls
                .binary_search_by_key(&id, |c| c.started_at)
                .map_err(|_| JournalError)?;
            if inner.calls[index].completed_at.is_some() {
                return Ok(());
            }
            let data = serialize(value)?;
            if data.len() as u64 > COMPLETION_RESERVE {
                return Err(JournalError);
            }
            let completed_at = inner.bytes;
            inner.append(&data)?;
            inner.calls[index].completed_at = Some(completed_at);
            if inner.calls[index].tool.is_none()
                && let Some(tool) = tool_name
            {
                inner.calls[index].tool = Some(tool);
                inner.tool_count += 1;
            }
            inner.calls[index].active = false;
            inner.pending = inner.pending.saturating_sub(1);
            Ok(())
        })
        .await
        .map_err(|_| JournalError)??;
        self.finalized = true;
        Ok(())
    }
}

impl Drop for AuditTicket {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        // The streaming response owns this ticket. Dropping the body before EOF
        // must not leave the UI showing an unbounded 'processing' state.
        // The synchronized, small emergency record uses the reservation taken
        // at admission; persistent write failure continues to poison the journal.
        let Ok(mut inner) = self.journal.0.lock() else {
            return;
        };
        let Ok(index) = inner
            .calls
            .binary_search_by_key(&self.id, |call| call.started_at)
        else {
            return;
        };
        if inner.calls[index].completed_at.is_some() {
            return;
        }
        let event = json!({
            "event":"completed", "id":self.id, "at_ms":now_ms(),
            "duration_ms":self.started.elapsed().as_secs_f64()*1000.0,
            "http_status":Value::Null, "mcp_outcome":"interrupted",
            "tool":Value::Null,
        });
        let Ok(data) = serialize(event) else {
            inner.poisoned = true;
            return;
        };
        if data.len() as u64 > COMPLETION_RESERVE {
            inner.poisoned = true;
            return;
        }
        let completed_at = inner.bytes;
        if inner.append(&data).is_ok() {
            inner.calls[index].completed_at = Some(completed_at);
            inner.calls[index].active = false;
            inner.pending = inner.pending.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> std::path::PathBuf {
        static ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "briareus-gateway-audit-{}-{}",
            std::process::id(),
            ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ))
    }

    fn principal() -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: "fixture-user".into(),
            client_id: "fixture-client".into(),
            username: "fixture-user".into(),
            display_name: "Fixture".into(),
            roles: vec![],
            scopes: vec![],
            expires_at: 1_900_000_000,
        }
    }

    #[tokio::test]
    async fn journal_persists_started_completed_and_interruption_without_panel() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        let done = journal
            .begin("analysis-g", &principal(), &Method::POST)
            .await
            .unwrap();
        done.complete(
            200,
            Some(ToolObservation {
                tool: "list_actions".into(),
                outcome: super::super::audit::ResultKind::Succeeded,
            }),
        )
        .await
        .unwrap();
        let unknown = journal
            .begin("ghidra", &principal(), &Method::POST)
            .await
            .unwrap();
        journal
            .identify(unknown.id(), "run_analysis".into())
            .await
            .unwrap();
        let processing = journal.recent(None, 1).await.unwrap();
        assert_eq!(processing["records"][0]["phase"], "processing");
        assert_eq!(processing["records"][0]["tool"], "run_analysis");
        drop(unknown);
        let rows = journal.read_all().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0]["event"], "started");
        assert_eq!(rows[1]["mcp_outcome"], "succeeded");
        assert_eq!(rows[2]["service"], "ghidra");
        assert_eq!(rows[3]["tool"], "run_analysis");
        assert_eq!(rows[4]["mcp_outcome"], "interrupted");
        let interrupted = journal.recent(None, 1).await.unwrap();
        assert_eq!(interrupted["records"][0]["phase"], "interrupted");
        assert!(journal.page(1, 2048).await.is_err());
        assert!(journal.page(u64::MAX, 2048).await.is_err());
        assert!(journal.page(0, 1000).await.is_err());
        drop(journal);
        let reopened = AuditJournal::open(&path, MAX_BYTES).unwrap();
        assert_eq!(reopened.read_all().unwrap(), rows);
        assert_eq!(
            reopened.recent(None, 1).await.unwrap()["records"][0]["phase"],
            "interrupted"
        );
        drop(reopened);
        fs::remove_dir_all(path).unwrap();
    }

    #[tokio::test]
    async fn recent_calls_pair_outcomes_and_hide_principals() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        journal
            .begin("server", &principal(), &Method::POST)
            .await
            .unwrap()
            .complete(
                200,
                Some(ToolObservation {
                    tool: "terminal_exec".into(),
                    outcome: super::super::audit::ResultKind::Succeeded,
                }),
            )
            .await
            .unwrap();
        journal
            .begin("ghidra", &principal(), &Method::POST)
            .await
            .unwrap()
            .complete(
                500,
                Some(ToolObservation {
                    tool: "worker_status".into(),
                    outcome: super::super::audit::ResultKind::RpcError,
                }),
            )
            .await
            .unwrap();
        let running = journal
            .begin("playwright", &principal(), &Method::POST)
            .await
            .unwrap();
        journal
            .identify(running.id(), "browser_open".into())
            .await
            .unwrap();
        let recent = journal.recent(None, 3).await.unwrap();
        let rows = recent["records"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["service"], "playwright");
        assert_eq!(rows[0]["phase"], "processing");
        assert!(rows[0]["duration_ms"].is_null());
        assert_eq!(rows[1]["service"], "ghidra");
        assert_eq!(rows[1]["http_status"], 500);
        assert_eq!(rows[1]["phase"], "finished");
        assert_eq!(rows[2]["service"], "server");
        assert_eq!(rows[2]["tool"], "terminal_exec");
        assert_eq!(rows[2]["mcp_outcome"], "succeeded");
        assert_eq!(rows[2]["phase"], "finished");
        assert!(recent.to_string().find("fixture-user").is_none());
        assert!(recent.to_string().find("fixture-client").is_none());
        assert_eq!(
            journal.recent(None, 1).await.unwrap()["records"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(journal.recent(None, 0).await.is_err());
        drop(running);
        assert_eq!(
            journal.recent(None, 1).await.unwrap()["records"][0]["phase"],
            "interrupted"
        );
        drop(journal);
        fs::remove_dir_all(path).unwrap();
    }

    #[tokio::test]
    async fn journal_pages_are_bounded_complete_and_recoverable() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        for _ in 0..180 {
            journal
                .begin("ghidra", &principal(), &Method::POST)
                .await
                .unwrap()
                .complete(
                    200,
                    Some(ToolObservation {
                        tool: "list_actions".into(),
                        outcome: super::super::audit::ResultKind::Succeeded,
                    }),
                )
                .await
                .unwrap();
        }
        let mut cursor = 0u64;
        let mut all = Vec::new();
        loop {
            let page = journal.page(cursor, 65536).await.unwrap();
            assert!(page["records"].as_array().unwrap().len() <= 128);
            let next = page["next_cursor"].as_u64().unwrap();
            all.extend(page["records"].as_array().unwrap().iter().cloned());
            if page["eof"] == true {
                break;
            }
            assert!(next > cursor);
            cursor = next;
        }
        assert_eq!(all.len(), 360);
        let first = journal.recent(None, 100).await.unwrap();
        assert_eq!(first["total_calls"], 180);
        assert_eq!(first["records"].as_array().unwrap().len(), 100);
        assert_eq!(first["has_more"], true);
        let second = journal
            .recent(first["next_before"].as_u64(), 100)
            .await
            .unwrap();
        assert_eq!(second["total_calls"], 180);
        assert_eq!(second["records"].as_array().unwrap().len(), 80);
        assert_eq!(second["has_more"], false);
        assert!(
            first["records"][99]["id"].as_u64().unwrap()
                > second["records"][0]["id"].as_u64().unwrap()
        );
        drop(journal);
        let reopened = AuditJournal::open(&path, MAX_BYTES).unwrap();
        assert_eq!(
            reopened.recent(None, 100).await.unwrap()["total_calls"],
            180
        );
        drop(reopened);
        fs::remove_dir_all(path).unwrap();
    }

    #[tokio::test]
    async fn protocol_requests_remain_in_raw_audit_but_not_tool_history() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        journal
            .begin("server", &principal(), &Method::POST)
            .await
            .unwrap()
            .complete(200, None)
            .await
            .unwrap();
        let running = journal
            .begin("server", &principal(), &Method::POST)
            .await
            .unwrap();
        journal
            .identify(running.id(), "list.tools".into())
            .await
            .unwrap();
        let current = journal.recent(None, 100).await.unwrap();
        assert_eq!(current["total_calls"], 1);
        assert_eq!(current["records"].as_array().unwrap().len(), 1);
        assert_eq!(current["records"][0]["tool"], "list.tools");
        assert_eq!(current["records"][0]["phase"], "processing");
        assert_eq!(journal.read_all().unwrap().len(), 4);
        drop(running);
        drop(journal);
        let reopened = AuditJournal::open(&path, MAX_BYTES).unwrap();
        assert_eq!(reopened.recent(None, 100).await.unwrap()["total_calls"], 1);
        assert_eq!(
            reopened.recent(None, 100).await.unwrap()["records"][0]["tool"],
            "list.tools"
        );
        drop(reopened);
        fs::remove_dir_all(path).unwrap();
    }

    #[tokio::test]
    async fn journal_refuses_second_writer_and_full_capacity() {
        let path = temp();
        let journal = AuditJournal::open(&path, 65536).unwrap();
        assert!(AuditJournal::open(&path, 65536).is_err());
        let mut full = false;
        for _ in 0..500 {
            let ticket = journal.begin("ghidra", &principal(), &Method::POST).await;
            match ticket {
                Ok(ticket) => ticket.complete(200, None).await.unwrap(),
                Err(_) => {
                    full = true;
                    break;
                }
            }
        }
        assert!(full);
        drop(journal);
        fs::remove_dir_all(path).unwrap();
    }

    #[tokio::test]
    async fn recovered_previous_process_pending_entry_is_interrupted_not_processing() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        drop(journal);
        // Simulates a crash: the old durable admission exists without EOF,
        // and no ticket Drop handler could append a terminal record.
        let file = path.join("events.ndjson");
        let record = json!({
            "event":"started", "id":0,"at_ms":now_ms(),"service":"server",
            "subject":"fixture-user", "client_id":"fixture-client", "http_method":"POST",
        });
        OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(&serialize(record).unwrap())
            .unwrap();
        let identified = json!({"event":"identified", "id":0, "tool":"terminal_exec"});
        OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(&serialize(identified).unwrap())
            .unwrap();
        let reopened = AuditJournal::open(&path, MAX_BYTES).unwrap();
        let latest = reopened.recent(None, 1).await.unwrap();
        assert_eq!(latest["records"][0]["phase"], "interrupted");
        assert_eq!(latest["records"][0]["mcp_outcome"], Value::Null);
        assert_eq!(latest["total_calls"], 1);
        drop(reopened);
        fs::remove_dir_all(path).unwrap();
    }

    #[tokio::test]
    async fn completed_http_without_observable_tool_result_is_finished_not_pending() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        let pending = journal
            .begin("server", &principal(), &Method::POST)
            .await
            .unwrap();
        journal
            .identify(pending.id(), "terminal_exec".into())
            .await
            .unwrap();
        pending.complete(200, None).await.unwrap();
        let latest = journal.recent(None, 1).await.unwrap();
        assert_eq!(latest["records"][0]["phase"], "finished");
        assert_eq!(latest["records"][0]["mcp_outcome"], "unknown");
        assert_eq!(latest["records"][0]["http_status"], 200);
        drop(journal);
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn corrupted_journal_is_preserved_and_refused() {
        let path = temp();
        let journal = AuditJournal::open(&path, 65536).unwrap();
        drop(journal);
        let file = path.join("events.ndjson");
        OpenOptions::new()
            .append(true)
            .open(&file)
            .unwrap()
            .write_all(br#"{"partial":true"#)
            .unwrap();
        assert!(AuditJournal::open(&path, 65536).is_err());
        assert!(fs::metadata(&file).unwrap().len() > 0);
        fs::remove_dir_all(path).unwrap();
    }
}
