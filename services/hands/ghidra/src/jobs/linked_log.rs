//! Append evidence first, then atomically replace the small job header.
//! A crash can leave an uncommitted tail, never a published partial receipt.
//! Finished records return to the original standalone JSON format.
use super::*;

#[derive(Serialize, Deserialize)]
struct Header<T> {
    linked_events_v1: T,
}

fn external(r: &Record) -> bool {
    r.state == State::Running
        && !r.output_discarded
        && r.output_bytes > 0
        && r.project_spec
            .as_ref()
            .is_some_and(|s| s.link_guid_candidates)
}

fn filename(id: Uuid) -> String {
    format!(".job-events-{id}.tmp")
}

fn private_file(file: &cap_std::fs::File) -> Result<u64, EngineError> {
    let meta = file.metadata().map_err(|_| storage())?;
    if !meta.is_file() {
        return Err(storage());
    }
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err(storage());
        }
    }
    Ok(meta.len())
}

fn append(dir: &Dir, id: Uuid, offset: usize, delta: &[u8]) -> Result<(), EngineError> {
    let mut options = if offset == 0 {
        journal_write_options()
    } else {
        OpenOptions::new()
    };
    options.append(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let mut file = dir
        .open_with(filename(id), &options)
        .map_err(|_| storage())?;
    if private_file(&file)? != offset as u64 {
        return Err(storage());
    }
    file.write_all(delta).map_err(|_| storage())?;
    file.sync_all().map_err(|_| storage())?;
    if offset == 0 {
        sync_directory(dir)?;
    }
    Ok(())
}

pub(super) fn write(
    dir: &Dir,
    previous: Option<&Record>,
    record: &mut Record,
) -> Result<Vec<u8>, EngineError> {
    if !external(record) {
        return durable_record_bytes(record);
    }
    let before = previous
        .filter(|r| external(r))
        .map_or("", |r| r.output.as_str());
    let tail = record.output.strip_prefix(before).ok_or_else(storage)?;
    if record.output_bytes != record.output.len() || record.output_bytes > MAX_LINK_OUTPUT {
        return Err(storage());
    }
    if !tail.is_empty() {
        append(dir, record.job_id, before.len(), tail.as_bytes())?;
    }
    let output = std::mem::take(&mut record.output);
    let bytes = serde_json::to_vec(&Header {
        linked_events_v1: &*record,
    });
    record.output = output;
    let bytes = bytes.map_err(|_| storage())?;
    if bytes.len() as u64 > MAX_RECORD {
        return Err(storage());
    }
    Ok(bytes)
}

pub(super) fn read(dir: &Dir, id: Uuid, bytes: &[u8]) -> Result<Record, EngineError> {
    if !bytes.starts_with(b"{\"linked_events_v1\":") {
        return serde_json::from_slice(bytes).map_err(|_| storage());
    }
    let Header {
        linked_events_v1: mut r,
    }: Header<Record> = serde_json::from_slice(bytes).map_err(|_| storage())?;
    if r.job_id != id || !external(&r) || !r.output.is_empty() || r.output_bytes > MAX_LINK_OUTPUT {
        return Err(storage());
    }
    let file = dir
        .open_with(filename(id), &journal_record_options())
        .map_err(|_| storage())?;
    let size = private_file(&file)?;
    if size < r.output_bytes as u64 || size > MAX_LINK_OUTPUT as u64 {
        return Err(storage());
    }
    file.take(r.output_bytes as u64)
        .read_to_string(&mut r.output)
        .map_err(|_| storage())?;
    if r.output.len() != r.output_bytes
        || r.output_sha256 != format!("{:x}", Sha256::digest(r.output.as_bytes()))
    {
        return Err(storage());
    }
    Ok(r)
}

// Called only after publishing the standalone record or after recovery under the journal lock.
pub(super) fn cleanup(dir: &Dir, r: &Record) -> Result<(), EngineError> {
    if !r
        .project_spec
        .as_ref()
        .is_some_and(|s| s.link_guid_candidates)
    {
        return Ok(());
    }
    match dir.remove_file(filename(r.job_id)) {
        Ok(()) => sync_directory(dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(storage()),
    }
}
