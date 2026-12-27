//! Durable, owner-controlled admission budgets. Output is never pruned implicitly.
use crate::engine::EngineError;
use cap_std::fs::{Dir, OpenOptions};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use uuid::Uuid;

const FILE: &str = "job_capacity.json";
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    // None disables the *record-count* ceiling, not the byte/identity ceilings.
    pub retained: Option<usize>,
    pub identities: usize,
    pub output_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            retained: Some(256),
            identities: 16384,
            output_bytes: 512 * 1024 * 1024,
        }
    }
}
impl Limits {
    pub fn validate(self) -> Result<Self, EngineError> {
        if self.retained == Some(0)
            || self.identities == 0
            || self.identities > 16384
            || self.output_bytes < 32 * 1024 * 1024
            || self.output_bytes > 1024 * 1024 * 1024 * 1024
        {
            return Err(EngineError::Invalid("invalid job capacity settings"));
        }
        Ok(self)
    }
}
fn storage() -> EngineError {
    EngineError::Rejected("Job capacity settings storage unavailable".into())
}
fn read_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}
pub(crate) fn load(dir: &Dir) -> Result<Limits, EngineError> {
    let meta = match dir.symlink_metadata(FILE) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Limits::default()),
        Err(_) => return Err(storage()),
    };
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 4096 {
        return Err(storage());
    }
    read_existing(dir)
}
fn read_existing(dir: &Dir) -> Result<Limits, EngineError> {
    let mut bytes = Vec::new();
    dir.open_with(FILE, &read_options())
        .map_err(|_| storage())?
        .take(4097)
        .read_to_end(&mut bytes)
        .map_err(|_| storage())?;
    if bytes.len() > 4096 {
        return Err(storage());
    }
    serde_json::from_slice::<Limits>(&bytes)
        .map_err(|_| storage())?
        .validate()
}
pub(crate) fn persist(dir: &Dir, limits: Limits) -> Result<(), EngineError> {
    limits.validate()?;
    let temp = format!(".job-capacity-{}.tmp", Uuid::new_v4());
    let result = write_temp(dir, &temp, limits);
    if result.is_err() {
        let _ = dir.remove_file(&temp);
    }
    result
}
fn write_temp(dir: &Dir, temp: &str, limits: Limits) -> Result<(), EngineError> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = dir.open_with(temp, &options).map_err(|_| storage())?;
    serde_json::to_writer(&mut file, &limits).map_err(|_| storage())?;
    file.write_all(b"\n").map_err(|_| storage())?;
    file.sync_all().map_err(|_| storage())?;
    dir.rename(temp, dir, FILE).map_err(|_| storage())?;
    crate::jobs::sync_directory(dir)
}
