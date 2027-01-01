use super::*;

fn journal_directory(root: &Path) -> Result<Dir, EngineError> {
    let parent = Dir::open_ambient_dir(root, ambient_authority()).map_err(|_| storage())?;
    match parent.create_dir("analyzer-jobs") {
        Ok(()) => sync_directory(&parent)?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(storage()),
    }
    let meta = parent
        .symlink_metadata("analyzer-jobs")
        .map_err(|_| storage())?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(storage());
    }
    parent.open_dir("analyzer-jobs").map_err(|_| storage())
}

fn journal_lock_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}

fn locked_journal(dir: &Dir) -> Result<std::fs::File, EngineError> {
    let lock = dir
        .open_with(".lock", &journal_lock_options())
        .map_err(|_| storage())?;
    if !lock.metadata().map_err(|_| storage())?.is_file() {
        return Err(storage());
    }
    let lock = lock.into_std();
    #[cfg(unix)]
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|_| EngineError::Rejected("Another Ghidra router owns the job journal".into()))?;
    #[cfg(not(unix))]
    return Err(EngineError::Configuration);
    Ok(lock)
}

pub(super) fn journal_record_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}

fn journal_record_name(name: &str) -> Result<Option<Uuid>, EngineError> {
    if name == ".lock"
        || name == "job_capacity.json"
        || (name.starts_with(".job-capacity-") && name.ends_with(".tmp"))
        || (name.starts_with(".job-") && name.ends_with(".tmp"))
    {
        return Ok(None);
    }
    Ok(Some(job_id(
        name.strip_suffix(".json").ok_or_else(storage)?,
    )?))
}

fn read_journal_record(dir: &Dir, name: &str, id: Uuid) -> Result<Record, EngineError> {
    let file = dir
        .open_with(name, &journal_record_options())
        .map_err(|_| storage())?;
    if !file.metadata().map_err(|_| storage())?.is_file() {
        return Err(storage());
    }
    let mut bytes = Vec::new();
    file.take(MAX_LINK_RECORD + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| storage())?;
    if bytes.len() as u64 > MAX_LINK_RECORD {
        return Err(storage());
    }
    let record = linked_log::read(dir, id, &bytes)?;
    if record.job_id != id || bytes.len() as u64 > record.record_limit() {
        return Err(storage());
    }
    Ok(record)
}

fn record_dependency_valid(record: &Record) -> bool {
    if let Some(spec) = &record.project_spec {
        record.dependency_selection.is_some() == spec.dependency_job_id.is_some()
            && record
                .dependency_selection
                .as_ref()
                .is_none_or(|selection| selection.valid_for(spec))
    } else {
        record.dependency_selection.is_none()
    }
}

pub(super) fn serialize_project_event(event: &Value) -> Result<String, EngineError> {
    let rows = event
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(event));
    if rows.is_empty() || rows.iter().any(|r| !r.is_object()) {
        return Err(EngineError::InvalidResponse);
    }
    let mut text = String::new();
    for row in rows {
        text.push_str(&serde_json::to_string(row).map_err(|_| storage())?);
        text.push('\n');
    }
    Ok(text)
}

fn read_journal_records(dir: &Dir) -> Result<HashMap<Uuid, Record>, EngineError> {
    let mut records = HashMap::new();
    for entry in dir.entries().map_err(|_| storage())? {
        let entry = entry.map_err(|_| storage())?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(storage)?;
        let Some(id) = journal_record_name(name)? else {
            continue;
        };
        let record = read_checked_record(dir, &entry, name, id, records.len())?;
        if records.insert(id, record).is_some() {
            return Err(storage());
        }
    }
    Ok(records)
}

fn read_checked_record(
    dir: &Dir,
    entry: &cap_std::fs::DirEntry,
    name: &str,
    id: Uuid,
    count: usize,
) -> Result<Record, EngineError> {
    let meta = entry.metadata().map_err(|_| storage())?;
    if !meta.is_file() || meta.len() > MAX_LINK_RECORD || count >= 16384 {
        return Err(storage());
    }
    let record = read_journal_record(dir, name, id)?;
    if !record_dependency_valid(&record) {
        return Err(storage());
    }
    Ok(record)
}

fn interrupted_record(mut record: Record) -> Record {
    let dispatched = record.state == State::Running;
    let (state, code) = if dispatched {
        (State::OutcomeUnknown, "outcome_unknown")
    } else {
        (State::Cancelled, "interrupted")
    };
    record.error_code = Some(code.into());
    record.finish(
        state,
        None,
        Some("Analyzer restarted; job was not replayed".into()),
        !dispatched,
    );
    record
}

pub(super) fn durable_record_bytes(record: &Record) -> Result<Vec<u8>, EngineError> {
    let bytes = serde_json::to_vec(record).map_err(|_| storage())?;
    if bytes.len() as u64 > record.record_limit() {
        return Err(storage());
    }
    Ok(bytes)
}

pub(super) fn journal_write_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn write_journal_file(
    dir: &Dir,
    temp: &str,
    target: &str,
    previous: Option<&Record>,
    record: &mut Record,
) -> Result<(), EngineError> {
    let bytes = linked_log::write(dir, previous, record)?;
    let mut file = dir
        .open_with(temp, &journal_write_options())
        .map_err(|_| storage())?;
    file.write_all(&bytes).map_err(|_| storage())?;
    file.sync_all().map_err(|_| storage())?;
    dir.rename(temp, dir, target).map_err(|_| storage())?;
    sync_directory(dir)?;
    if record.state.terminal() {
        linked_log::cleanup(dir, record)?;
    }
    Ok(())
}
impl Journal {
    fn recover_interrupted(&mut self) -> Result<(), EngineError> {
        let records = self
            .records
            .values()
            .filter(|record| !record.state.terminal())
            .cloned()
            .collect::<Vec<_>>();
        for mut record in records {
            if record.recoverable() {
                record.restored = true;
                self.records.insert(record.job_id, record);
                continue;
            }
            self.put(interrupted_record(record))?;
        }
        Ok(())
    }

    fn clean_terminal_logs<'a>(
        dir: &Dir,
        records: impl Iterator<Item = &'a Record>,
    ) -> Result<(), EngineError> {
        for record in records.filter(|r| r.state.terminal()) {
            linked_log::cleanup(dir, record)?;
        }
        Ok(())
    }
    fn last_sequence(records: &HashMap<Uuid, Record>) -> u64 {
        records
            .values()
            .map(|r| r.sequence)
            .max()
            .unwrap_or_default()
    }
    pub(super) fn open(root: &Path) -> Result<Self, EngineError> {
        let dir = journal_directory(root)?;
        Self::load(dir)
    }

    fn load(dir: Dir) -> Result<Self, EngineError> {
        let lock = locked_journal(&dir)?;
        let records = read_journal_records(&dir)?;
        let limits = crate::job_capacity::load(&dir)?;
        Self::clean_terminal_logs(&dir, records.values())?;
        let mut journal = Self {
            notify: None,
            dir,
            _lock: lock,
            sequence: Self::last_sequence(&records),
            records,
            limits,
            cancellations: HashMap::new(),
            closing: Default::default(),
            stopping: false,
            failed: false,
        };
        journal.recover_interrupted()?;
        Ok(journal)
    }

    pub(super) fn put(&mut self, mut record: Record) -> Result<(), EngineError> {
        if self.failed {
            return Err(storage());
        }
        self.persist(&mut record)?;
        let committed = self.records.entry(record.job_id).insert_entry(record);
        if let Some(notify) = &self.notify {
            Self::announce(committed.get(), notify);
        }
        Ok(())
    }

    fn persist(&mut self, record: &mut Record) -> Result<(), EngineError> {
        let temp = format!(".job-{}.tmp", Uuid::new_v4());
        let target = format!("{}.json", record.job_id);
        let previous = self.records.get(&record.job_id);
        let result = write_journal_file(&self.dir, &temp, &target, previous, record);
        if result.is_err() {
            let _ = self.dir.remove_file(&temp);
            self.failed = true;
            return result;
        }
        Ok(())
    }

    fn announce(record: &Record, notify: &super::JobNotifier) {
        // Every reader of the compact queue sees the new record before its
        // hint. The bounded publisher coalesces per project without awaiting I/O.

        notify(&record.project_id);
        if let Some(destination) = &record.destination_project_id
            && destination != &record.project_id
        {
            notify(destination);
        }
    }
}
