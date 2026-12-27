//! Gateway-owned, append-only invocation history. A synchronized admission
//! precedes dispatch; a missing completion after disconnect/crash means unknown.
//! No caller payloads, response bodies, credentials or MCP session IDs are stored.
pub(crate) mod search;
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
fn replay_started(calls: &mut Vec<IndexedCall>, record: &Value, offset: u64) {
    if record.get("id").and_then(Value::as_u64) != Some(offset) {
        return;
    }
    calls.push(IndexedCall {
        fields: search::Fields::started(record, false),
        started_at: offset,
        completed_at: None,
        tool: None,
        active: false,
    });
}

fn replay_existing(calls: &mut [IndexedCall], record: &Value, offset: u64) {
    let Some(id) = record.get("id").and_then(Value::as_u64) else {
        return;
    };
    let Ok(index) = calls.binary_search_by_key(&id, |call| call.started_at) else {
        return;
    };
    if calls[index].tool.is_none()
        && let Some(name) = record.get("tool").and_then(Value::as_str)
        && super::audit::valid_name(name)
    {
        calls[index].tool = Some(name.to_owned());
    }
    if record["event"] == "completed" {
        calls[index].fields.finish(record);
        calls[index].completed_at = Some(offset);
        calls[index].active = false;
    }
}

fn replay_record(calls: &mut Vec<IndexedCall>, record: &Value, offset: u64) {
    match record.get("event").and_then(Value::as_str) {
        Some("started") => replay_started(calls, record, offset),
        Some("identified" | "completed") => replay_existing(calls, record, offset),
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

fn validate_journal_settings(root: &Path, max_bytes: u64) -> Result<(), JournalError> {
    if !root.is_absolute() || !(65536..=1_073_741_824).contains(&max_bytes) {
        return Err(JournalError);
    }
    Ok(())
}

fn prepare_journal_root(root: &Path) -> Result<(), JournalError> {
    fs::create_dir_all(root).map_err(|_| JournalError)?;
    let metadata = fs::symlink_metadata(root).map_err(|_| JournalError)?;
    if !metadata.file_type().is_dir() {
        return Err(JournalError);
    }
    set_private_directory_permissions(root, &metadata)
}

#[cfg(unix)]
fn set_private_directory_permissions(
    root: &Path,
    metadata: &fs::Metadata,
) -> Result<(), JournalError> {
    use std::os::unix::fs::PermissionsExt;
    if metadata.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).map_err(|_| JournalError)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_private_directory_permissions(_: &Path, _: &fs::Metadata) -> Result<(), JournalError> {
    Ok(())
}

fn validate_journal_path(path: &Path) -> Result<(), JournalError> {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return Ok(());
    };
    if !metadata.file_type().is_file() {
        return Err(JournalError);
    }
    validate_private_file_metadata(&metadata)
}

#[cfg(unix)]
fn validate_private_file_metadata(metadata: &fs::Metadata) -> Result<(), JournalError> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if metadata.nlink() != 1 || metadata.permissions().mode() & 0o077 != 0 {
        return Err(JournalError);
    }
    Ok(())
}

#[cfg(not(unix))]
fn validate_private_file_metadata(_: &fs::Metadata) -> Result<(), JournalError> {
    Ok(())
}

fn open_locked_journal(path: &Path) -> Result<File, JournalError> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path).map_err(|_| JournalError)?;
    file.try_lock().map_err(|_| JournalError)?;
    Ok(file)
}

#[derive(Default)]
struct Replay {
    calls: Vec<IndexedCall>,
    authors: Authors,
}

fn replay_journal(file: &File, bytes: u64) -> Result<Replay, JournalError> {
    let mut reader = BufReader::new(file.try_clone().map_err(|_| JournalError)?);
    let mut replay = Replay::default();
    let mut offset = 0u64;
    while offset < bytes {
        offset += replay_next_record(&mut reader, &mut replay, offset)?;
    }
    Ok(replay)
}

fn replay_next_record(
    reader: &mut BufReader<File>,
    replay: &mut Replay,
    offset: u64,
) -> Result<u64, JournalError> {
    let mut line = Vec::new();
    let length = std::io::Read::take(reader, (MAX_RECORD_BYTES + 1) as u64)
        .read_until(b'\n', &mut line)
        .map_err(|_| JournalError)?;
    if length == 0 || length > MAX_RECORD_BYTES || line.last() != Some(&b'\n') {
        return Err(JournalError);
    }
    let record = serde_json::from_slice(&line).map_err(|_| JournalError)?;
    replay_record(&mut replay.calls, &record, offset);
    if record["event"] == "started" && record["id"].as_u64() == Some(offset) {
        replay.authors.learn(&record);
    }
    Ok(length as u64)
}

fn journal_from_file(file: File, bytes: u64, cap: u64, replay: Replay) -> AuditJournal {
    let Replay { calls, authors } = replay;
    let tool_count = calls.iter().filter(|entry| entry.tool.is_some()).count();
    AuditJournal(Arc::new(Mutex::new(JournalFile {
        file,
        bytes,
        cap,
        pending: 0,
        poisoned: false,
        calls,
        authors,
        tool_count,
        sink_notify: None,
    })))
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

fn append_identified(inner: &mut JournalFile, id: u64, tool: String) -> Result<(), JournalError> {
    let index = inner
        .calls
        .binary_search_by_key(&id, |call| call.started_at)
        .map_err(|_| JournalError)?;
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
    Ok(())
}

fn seek_page_cursor(file: &mut File, cursor: u64) -> Result<(), JournalError> {
    if cursor > 0 {
        file.seek(SeekFrom::Start(cursor - 1))
            .map_err(|_| JournalError)?;
        let mut last = [0u8];
        std::io::Read::read_exact(file, &mut last).map_err(|_| JournalError)?;
        if last[0] != b'\n' {
            return Err(JournalError);
        }
    }
    file.seek(SeekFrom::Start(cursor))
        .map_err(|_| JournalError)?;
    Ok(())
}

fn read_page_record(reader: &mut BufReader<File>) -> Result<(Value, u64), JournalError> {
    let mut bytes = Vec::new();
    let length = std::io::Read::take(reader, (MAX_RECORD_BYTES + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| JournalError)?;
    if length == 0 || length > MAX_RECORD_BYTES || bytes.last() != Some(&b'\n') {
        return Err(JournalError);
    }
    Ok((
        serde_json::from_slice(&bytes).map_err(|_| JournalError)?,
        length as u64,
    ))
}

fn read_page_records(
    reader: &mut BufReader<File>,
    cursor: u64,
    total: u64,
    max_bytes: usize,
) -> Result<(Vec<Value>, u64), JournalError> {
    let mut next = cursor;
    let mut records = Vec::new();
    while next < total && records.len() < 128 {
        let (record, length) = read_page_record(&mut *reader)?;
        if next.saturating_sub(cursor).saturating_add(length) > max_bytes as u64 {
            if next == cursor {
                return Err(JournalError);
            }
            break;
        }
        records.push(record);
        next += length;
    }
    Ok((records, next))
}

fn page_value(cursor: u64, next: u64, total: u64, cap: u64, records: Vec<Value>) -> Value {
    json!({"cursor":cursor,"next_cursor":next,"eof":next == total,
        "records":records,"total_bytes":total,"limit_bytes":cap,"version":1})
}

fn read_page(inner: &JournalFile, cursor: u64, max_bytes: usize) -> Result<Value, JournalError> {
    if inner.poisoned || cursor > inner.bytes {
        return Err(JournalError);
    }
    let mut file = inner.file.try_clone().map_err(|_| JournalError)?;
    seek_page_cursor(&mut file, cursor)?;
    let mut reader = BufReader::new(file);
    let (records, next) = read_page_records(&mut reader, cursor, inner.bytes, max_bytes)?;
    Ok(page_value(cursor, next, inner.bytes, inner.cap, records))
}

fn recent_selection(
    calls: &[IndexedCall],
    before: Option<u64>,
    limit: usize,
) -> (Vec<IndexedCall>, bool) {
    let end = before.map_or(calls.len(), |cursor| {
        calls.partition_point(|entry| entry.started_at < cursor)
    });
    let selected: Vec<_> = calls[..end]
        .iter()
        .rev()
        .filter(|call| call.tool.is_some())
        .take(limit + 1)
        .cloned()
        .collect();
    let has_more = selected.len() > limit;
    (selected.into_iter().take(limit).collect(), has_more)
}

fn recent_call(file: &mut File, call: &IndexedCall) -> Result<Value, JournalError> {
    let started = read_record(file, call.started_at)?;
    let completed = call
        .completed_at
        .map(|offset| read_record(file, offset))
        .transpose()?;
    let phase = recent_phase(completed.as_ref(), call.active);
    Ok(json!({
        "phase":phase, "id":call.started_at,
        "service":started.get("service").and_then(Value::as_str).unwrap_or(""),
        "occurred_at_ms":started.get("at_ms").and_then(Value::as_u64).unwrap_or(0),
        "tool":call.tool,
        "http_status":completed.as_ref().and_then(|v|v.get("http_status")).cloned().unwrap_or(Value::Null),
        "mcp_outcome":completed.as_ref().and_then(|v|v.get("mcp_outcome")).cloned().unwrap_or(Value::Null),
        "duration_ms":completed.as_ref().and_then(|v|v.get("duration_ms")).cloned().unwrap_or(Value::Null),
    }))
}

fn contains_tool(inner: &JournalFile, id: u64) -> Result<bool, JournalError> {
    if inner.poisoned {
        return Err(JournalError);
    }
    let Ok(index) = inner.calls.binary_search_by_key(&id, |c| c.started_at) else {
        return Ok(false);
    };
    Ok(inner.calls[index].tool.is_some())
}

fn tool_summary(inner: &JournalFile, id: u64) -> Result<Option<Value>, JournalError> {
    if inner.poisoned {
        return Err(JournalError);
    }
    let Ok(index) = inner.calls.binary_search_by_key(&id, |c| c.started_at) else {
        return Ok(None);
    };
    let call = &inner.calls[index];
    if call.tool.is_none() {
        return Ok(None);
    }
    let mut file = inner.file.try_clone().map_err(|_| JournalError)?;
    recent_call(&mut file, call).map(Some)
}

fn tool_actor(inner: &JournalFile, id: u64) -> Result<Option<Value>, JournalError> {
    if !contains_tool(inner, id)? {
        return Ok(None);
    }
    let mut reader = inner.file.try_clone().map_err(|_| JournalError)?;
    Ok(Some(journal_actor::actor(&read_record(&mut reader, id)?)))
}

fn recent_phase(completed: Option<&Value>, active: bool) -> &'static str {
    match completed {
        Some(record)
            if record.get("mcp_outcome").and_then(Value::as_str) == Some("interrupted") =>
        {
            "interrupted"
        }
        Some(_) => "finished",
        None if active => "processing",
        None => "interrupted",
    }
}

fn recent_value(inner: &JournalFile, records: Vec<Value>, limit: usize, has_more: bool) -> Value {
    json!({
        "version":1,"records":records,"limit":limit,"total_calls":inner.tool_count,
        "has_more":has_more,
        "next_before":records.last().and_then(|value|value.get("id")).cloned().unwrap_or(Value::Null),
        "journal_bytes":inner.bytes,"journal_limit_bytes":inner.cap,"scan_limited":false
    })
}

fn read_recent(
    inner: &JournalFile,
    before: Option<u64>,
    limit: usize,
) -> Result<Value, JournalError> {
    if inner.poisoned {
        return Err(JournalError);
    }
    let (selected, has_more) = recent_selection(&inner.calls, before, limit);
    let mut reader = inner.file.try_clone().map_err(|_| JournalError)?;
    let records = selected
        .iter()
        .map(|call| recent_call(&mut reader, call))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(recent_value(inner, records, limit, has_more))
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
    /// A private persistent directory must be mounted writable by the Gateway
    /// UID. Never silently create another in-memory or temporary audit store.
    pub(super) fn open(root: &Path, max_bytes: u64) -> Result<Self, JournalError> {
        validate_journal_settings(root, max_bytes)?;
        prepare_journal_root(root)?;
        let path = root.join("events.ndjson");
        validate_journal_path(&path)?;
        let mut file = open_locked_journal(&path)?;
        let bytes = file.metadata().map_err(|_| JournalError)?.len();
        if bytes > max_bytes {
            return Err(JournalError);
        }
        let calls = replay_journal(&file, bytes)?;
        file.seek(SeekFrom::End(0)).map_err(|_| JournalError)?;
        Ok(journal_from_file(file, bytes, max_bytes, calls))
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

    pub(super) async fn begin(
        &self,
        service: &str,
        principal: &VerifiedPrincipal,
        method: &Method,
    ) -> Result<AuditTicket, JournalError> {
        if !valid_call_identity(service, principal) {
            return Err(JournalError);
        }
        let value = started_record(service, principal, method);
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
            contains_tool(&inner, id)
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

fn completion_event(
    id: u64,
    elapsed: std::time::Duration,
    http_status: u16,
    tool: Option<ToolObservation>,
) -> (Value, Option<String>) {
    let status = tool.as_ref().map_or("unknown", |tool| tool.outcome.name());
    let tool_name = tool.map(|tool| tool.tool);
    let value = json!({
        "event":"completed", "id":id, "at_ms":now_ms(),
        "duration_ms":elapsed.as_secs_f64()*1000.0,
        "http_status":http_status, "mcp_outcome":status, "tool":tool_name.clone(),
    });
    (value, tool_name)
}

#[derive(Clone, Copy)]
enum TerminalRecordKind {
    Completion,
    Interruption,
}

fn terminal_index(inner: &JournalFile, id: u64) -> Result<Option<usize>, JournalError> {
    let index = inner
        .calls
        .binary_search_by_key(&id, |call| call.started_at)
        .map_err(|_| JournalError)?;
    Ok(inner.calls[index].completed_at.is_none().then_some(index))
}

fn append_terminal_bytes(
    inner: &mut JournalFile,
    value: Value,
    kind: TerminalRecordKind,
) -> Result<u64, JournalError> {
    let data = match serialize(value) {
        Ok(data) => data,
        Err(error) => {
            if matches!(kind, TerminalRecordKind::Interruption) {
                inner.poisoned = true;
            }
            return Err(error);
        }
    };
    if data.len() as u64 > COMPLETION_RESERVE {
        if matches!(kind, TerminalRecordKind::Interruption) {
            inner.poisoned = true;
        }
        return Err(JournalError);
    }
    let offset = inner.bytes;
    inner.append(&data)?;
    Ok(offset)
}

fn finalize_terminal_index(
    inner: &mut JournalFile,
    index: usize,
    offset: u64,
    tool_name: Option<String>,
) {
    if inner.calls[index].tool.is_none()
        && let Some(tool) = tool_name
    {
        inner.calls[index].tool = Some(tool);
        inner.tool_count += 1;
    }
    inner.calls[index].completed_at = Some(offset);
    inner.calls[index].active = false;
    inner.pending = inner.pending.saturating_sub(1);
}

fn append_terminal_record(
    inner: &mut JournalFile,
    id: u64,
    value: Value,
    tool_name: Option<String>,
    kind: TerminalRecordKind,
) -> Result<(), JournalError> {
    let Some(index) = terminal_index(inner, id)? else {
        return Ok(());
    };
    let mut fields = inner.calls[index].fields.clone();
    fields.finish(&value);
    let offset = append_terminal_bytes(inner, value, kind)?;
    inner.calls[index].fields = fields;
    finalize_terminal_index(inner, index, offset, tool_name);
    if let Some(notify) = &inner.sink_notify {
        notify.notify_one();
    }
    Ok(())
}

fn append_completion(
    inner: &mut JournalFile,
    id: u64,
    value: Value,
    tool_name: Option<String>,
) -> Result<(), JournalError> {
    append_terminal_record(inner, id, value, tool_name, TerminalRecordKind::Completion)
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
        let (value, tool_name) =
            completion_event(self.id, self.started.elapsed(), http_status, tool);
        let id = self.id;
        let journal = self.journal.clone();
        tokio::task::spawn_blocking(move || {
            let mut inner = journal.0.lock().map_err(|_| JournalError)?;
            append_completion(&mut inner, id, value, tool_name)
        })
        .await
        .map_err(|_| JournalError)??;
        self.finalized = true;
        Ok(())
    }
}

fn interruption_event(id: u64, elapsed: std::time::Duration) -> Value {
    json!({
        "event":"completed", "id":id, "at_ms":now_ms(),
        "duration_ms":elapsed.as_secs_f64()*1000.0,
        "http_status":Value::Null, "mcp_outcome":"interrupted", "tool":Value::Null,
    })
}

fn append_interruption(
    inner: &mut JournalFile,
    id: u64,
    elapsed: std::time::Duration,
) -> Result<(), JournalError> {
    append_terminal_record(
        inner,
        id,
        interruption_event(id, elapsed),
        None,
        TerminalRecordKind::Interruption,
    )
}

impl Drop for AuditTicket {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        let Ok(mut inner) = self.journal.0.lock() else {
            return;
        };
        let _ = append_interruption(&mut inner, self.id, self.started.elapsed());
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

    fn tool(name: &str, outcome: super::super::audit::ResultKind) -> ToolObservation {
        ToolObservation {
            tool: name.into(),
            outcome,
        }
    }

    async fn complete_call(
        journal: &AuditJournal,
        service: &str,
        status: u16,
        observation: Option<ToolObservation>,
    ) {
        journal
            .begin(service, &principal(), &Method::POST)
            .await
            .unwrap()
            .complete(status, observation)
            .await
            .unwrap();
    }

    async fn identified_call(journal: &AuditJournal, service: &str, name: &str) -> AuditTicket {
        let ticket = journal
            .begin(service, &principal(), &Method::POST)
            .await
            .unwrap();
        journal.identify(ticket.id(), name.into()).await.unwrap();
        ticket
    }

    fn assert_first_journal_records(rows: &[Value]) {
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0]["event"], "started");
        assert_eq!(rows[1]["mcp_outcome"], "succeeded");
        assert_eq!(rows[2]["service"], "ghidra");
        assert_eq!(rows[3]["tool"], "run_analysis");
        assert_eq!(rows[4]["mcp_outcome"], "interrupted");
    }

    async fn assert_reopened_interruption(path: &std::path::Path, rows: &[Value]) {
        let reopened = AuditJournal::open(path, MAX_BYTES).unwrap();
        assert_eq!(reopened.read_all().unwrap(), rows);
        assert_eq!(
            reopened.recent(None, 1).await.unwrap()["records"][0]["phase"],
            "interrupted"
        );
        drop(reopened);
    }

    async fn write_successful_action(journal: &AuditJournal) {
        complete_call(
            journal,
            "analysis-g",
            200,
            Some(tool(
                "list_actions",
                super::super::audit::ResultKind::Succeeded,
            )),
        )
        .await;
    }

    async fn write_interrupted_action(journal: &AuditJournal) -> Vec<Value> {
        let unknown = identified_call(journal, "ghidra", "run_analysis").await;
        assert_eq!(
            journal.recent(None, 1).await.unwrap()["records"][0]["phase"],
            "processing"
        );
        drop(unknown);
        journal.read_all().unwrap()
    }

    async fn write_interruption_fixture(journal: &AuditJournal) -> Vec<Value> {
        write_successful_action(journal).await;
        let rows = write_interrupted_action(journal).await;
        assert_first_journal_records(&rows);
        rows
    }

    async fn assert_invalid_pages(journal: &AuditJournal) {
        assert!(journal.page(1, 2048).await.is_err());
        assert!(journal.page(u64::MAX, 2048).await.is_err());
        assert!(journal.page(0, 1000).await.is_err());
    }

    #[tokio::test]
    async fn journal_persists_started_completed_and_interruption_without_panel() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        let rows = write_interruption_fixture(&journal).await;
        assert_eq!(
            journal.recent(None, 1).await.unwrap()["records"][0]["phase"],
            "interrupted"
        );
        assert_invalid_pages(&journal).await;
        drop(journal);
        assert_reopened_interruption(&path, &rows).await;
        fs::remove_dir_all(path).unwrap();
    }

    async fn write_server_success(journal: &AuditJournal) {
        complete_call(
            journal,
            "server",
            200,
            Some(tool(
                "terminal_exec",
                super::super::audit::ResultKind::Succeeded,
            )),
        )
        .await;
    }

    async fn write_ghidra_failure(journal: &AuditJournal) {
        complete_call(
            journal,
            "ghidra",
            500,
            Some(tool(
                "worker_status",
                super::super::audit::ResultKind::RpcError,
            )),
        )
        .await;
    }

    async fn write_completed_recent_calls(journal: &AuditJournal) {
        write_server_success(journal).await;
        write_ghidra_failure(journal).await;
    }

    async fn write_recent_fixture(journal: &AuditJournal) -> AuditTicket {
        write_completed_recent_calls(journal).await;
        identified_call(journal, "playwright", "browser_open").await
    }

    fn assert_recent_order(rows: &[Value]) {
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
    }

    fn assert_recent_privacy(recent: &Value) {
        assert!(recent.to_string().find("fixture-user").is_none());
        assert!(recent.to_string().find("fixture-client").is_none());
    }

    async fn assert_recent_projection(journal: &AuditJournal) {
        let recent = journal.recent(None, 3).await.unwrap();
        assert_recent_order(recent["records"].as_array().unwrap());
        assert_recent_privacy(&recent);
        assert_eq!(
            journal.recent(None, 1).await.unwrap()["records"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(journal.recent(None, 0).await.is_err());
    }

    #[tokio::test]
    async fn recent_calls_pair_outcomes_and_hide_principals() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        let running = write_recent_fixture(&journal).await;
        assert_recent_projection(&journal).await;
        drop(running);
        assert_eq!(
            journal.recent(None, 1).await.unwrap()["records"][0]["phase"],
            "interrupted"
        );
        drop(journal);
        fs::remove_dir_all(path).unwrap();
    }

    fn failure_query() -> search::Search {
        search::Search::parse(
            [
                ("status".into(), "failed".into()),
                ("service".into(), "ghidra".into()),
                ("tool".into(), "worker_status".into()),
                ("min".into(), "0".into()),
            ]
            .into(),
        )
        .unwrap()
    }
    fn assert_search_cursor(reopened: &AuditJournal) {
        let first = reopened.search_index(Default::default()).unwrap();
        let before = first["next_before"].to_string();
        let second = reopened
            .search_index(search::Search::parse([("before".into(), before)].into()).unwrap())
            .unwrap();
        assert_eq!(second["records"].as_array().unwrap().len(), 2);
        assert_eq!(second["has_more"], false);
    }
    #[tokio::test]
    async fn history_search_survives_replay_and_skips_unrelated_pages() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        write_ghidra_failure(&journal).await;
        for _ in 0..101 {
            write_server_success(&journal).await;
        }
        let page = journal.search_index(failure_query()).unwrap();
        assert_eq!(page["records"].as_array().unwrap().len(), 1);
        assert_eq!(page["records"][0]["id"], 0);
        assert!(!page.to_string().contains("fixture-user"));
        drop(journal);
        let reopened = AuditJournal::open(&path, MAX_BYTES).unwrap();
        assert_eq!(page, reopened.search_index(failure_query()).unwrap());
        assert_search_cursor(&reopened);
        drop(reopened);
        fs::remove_dir_all(path).unwrap();
    }

    async fn write_page_fixture(journal: &AuditJournal) {
        for _ in 0..180 {
            complete_call(
                journal,
                "ghidra",
                200,
                Some(tool(
                    "list_actions",
                    super::super::audit::ResultKind::Succeeded,
                )),
            )
            .await;
        }
    }

    async fn read_all_pages(journal: &AuditJournal) -> Vec<Value> {
        let mut cursor = 0u64;
        let mut records = Vec::new();
        loop {
            let page = journal.page(cursor, 65536).await.unwrap();
            assert!(page["records"].as_array().unwrap().len() <= 128);
            let next = page["next_cursor"].as_u64().unwrap();
            records.extend(page["records"].as_array().unwrap().iter().cloned());
            if page["eof"] == true {
                return records;
            }
            assert!(next > cursor);
            cursor = next;
        }
    }

    async fn assert_recent_pagination(journal: &AuditJournal) {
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
    }

    #[tokio::test]
    async fn journal_pages_are_bounded_complete_and_recoverable() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        write_page_fixture(&journal).await;
        assert_eq!(read_all_pages(&journal).await.len(), 360);
        assert_recent_pagination(&journal).await;
        drop(journal);
        let reopened = AuditJournal::open(&path, MAX_BYTES).unwrap();
        assert_eq!(
            reopened.recent(None, 100).await.unwrap()["total_calls"],
            180
        );
        drop(reopened);
        fs::remove_dir_all(path).unwrap();
    }

    async fn assert_protocol_projection(journal: &AuditJournal, running: &AuditTicket) {
        let current = journal.recent(None, 100).await.unwrap();
        assert_eq!(current["total_calls"], 1);
        assert_eq!(current["records"].as_array().unwrap().len(), 1);
        assert_eq!(current["records"][0]["tool"], "list.tools");
        assert_eq!(current["records"][0]["phase"], "processing");
        assert_eq!(journal.read_all().unwrap().len(), 4);
        assert_ne!(running.id(), 0);
    }

    #[tokio::test]
    async fn protocol_requests_remain_in_raw_audit_but_not_tool_history() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        complete_call(&journal, "server", 200, None).await;
        let running = identified_call(&journal, "server", "list.tools").await;
        assert_protocol_projection(&journal, &running).await;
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
        append_crash_fixture(&path);
        assert_crash_recovery(&path).await;
        fs::remove_dir_all(path).unwrap();
    }

    fn append_crash_fixture(path: &std::path::Path) {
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
    }

    async fn assert_crash_recovery(path: &std::path::Path) {
        let reopened = AuditJournal::open(path, MAX_BYTES).unwrap();
        let latest = reopened.recent(None, 1).await.unwrap();
        assert_eq!(latest["records"][0]["phase"], "interrupted");
        assert_eq!(latest["records"][0]["mcp_outcome"], Value::Null);
        assert_eq!(latest["total_calls"], 1);
        drop(reopened);
    }

    #[tokio::test]
    async fn completed_http_without_observable_tool_result_is_finished_not_pending() {
        let path = temp();
        let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
        let pending = identified_call(&journal, "server", "terminal_exec").await;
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
