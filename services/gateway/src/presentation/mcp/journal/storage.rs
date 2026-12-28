use super::*;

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
        && super::super::audit::valid_name(name)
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

pub(super) fn read_record(file: &mut File, offset: u64) -> Result<Value, JournalError> {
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
    pub(super) fn append(&mut self, data: &[u8]) -> Result<(), JournalError> {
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
        updates: tokio::sync::watch::channel(bytes).0,
        sink_notify: None,
    })))
}

impl AuditJournal {
    /// A private persistent directory must be mounted writable by the Gateway
    /// UID. Never silently create another in-memory or temporary audit store.
    pub(in super::super) fn open(root: &Path, max_bytes: u64) -> Result<Self, JournalError> {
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
}
