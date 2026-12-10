//! Durable, fail-closed device reservations. A Hand restart must never
//! silently reuse an Appium device whose remote session may still exist.
//!
//! The persistent file contains only approved profile identifiers, never
//! native WebDriver session IDs, user data or lease tokens.
use crate::{Error, profiles::Profiles};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::Mutex,
};
use uuid::Uuid;

const MAX_FILE: u64 = 32 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u8,
    reserved: BTreeSet<String>,
}

pub struct StateStore {
    path: PathBuf,
    // Preserve this file descriptor and its advisory lock for the entire Hand
    // lifetime. Two deployments cannot manipulate the same device reservations.
    _lock: File,
    known: Mutex<BTreeSet<String>>,
}

fn open_state_lock(path: &Path) -> Result<File, Error> {
    let name = path.with_extension("lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(name)
        .map_err(|_| Error::Configuration)?;
    // Keep the process-level lock for the entire reservation-store lifetime.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(Error::Busy);
    }
    Ok(file)
}

fn decode_reserved(file: File) -> Result<BTreeSet<String>, Error> {
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Configuration)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(Error::Configuration);
    }
    let decoded: Snapshot = serde_json::from_slice(&bytes).map_err(|_| Error::Configuration)?;
    if decoded.version != 1 {
        return Err(Error::Configuration);
    }
    Ok(decoded.reserved)
}

fn read_reserved(path: &Path) -> Result<BTreeSet<String>, Error> {
    match File::open(path) {
        Ok(file) => decode_reserved(file),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(_) => Err(Error::Configuration),
    }
}

fn validate_reserved(profiles: &Profiles, reserved: &BTreeSet<String>) -> Result<(), Error> {
    for id in reserved {
        profiles.get(id).map_err(|_| Error::Configuration)?;
    }
    Ok(())
}
fn write_atomic_reservations(
    path: &Path,
    parent: &Path,
    tmp: &Path,
    ids: &BTreeSet<String>,
) -> Result<(), Error> {
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(tmp)
        .map_err(|_| Error::Uncertain)?;
    let bytes = encode_reserved_snapshot(ids)?;
    output.write_all(&bytes).map_err(|_| Error::Uncertain)?;
    output.sync_all().map_err(|_| Error::Uncertain)?;
    fs::rename(tmp, path).map_err(|_| Error::Uncertain)?;
    File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| Error::Uncertain)
}
fn encode_reserved_snapshot(ids: &BTreeSet<String>) -> Result<Vec<u8>, Error> {
    let bytes = serde_json::to_vec(&Snapshot {
        version: 1,
        reserved: ids.clone(),
    })
    .map_err(|_| Error::Uncertain)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(Error::Uncertain);
    }
    Ok(bytes)
}
impl StateStore {
    pub fn open(path: PathBuf, profiles: &Profiles) -> Result<Self, Error> {
        if !path.is_absolute() || !path.parent().is_some_and(Path::is_dir) {
            return Err(Error::Configuration);
        }
        let lock = open_state_lock(&path)?;
        let reserved = read_reserved(&path)?;
        // Unknown reservations remain fenced; never discard an orphaned device.
        validate_reserved(profiles, &reserved)?;
        Ok(Self {
            path,
            _lock: lock,
            known: Mutex::new(reserved),
        })
    }

    pub fn reserved(&self) -> Result<BTreeSet<String>, Error> {
        self.known
            .lock()
            .map(|g| g.clone())
            .map_err(|_| Error::Uncertain)
    }

    pub fn reserve(&self, id: &str) -> Result<(), Error> {
        let mut known = self.known.lock().map_err(|_| Error::Uncertain)?;
        if !known.insert(id.to_owned()) {
            return Err(Error::Uncertain);
        }
        self.persist(&known)
    }

    pub fn release(&self, id: &str) -> Result<(), Error> {
        let mut known = self.known.lock().map_err(|_| Error::Uncertain)?;
        if !known.remove(id) {
            return Err(Error::Uncertain);
        }
        self.persist(&known)
    }

    fn persist(&self, ids: &BTreeSet<String>) -> Result<(), Error> {
        let parent = self.path.parent().ok_or(Error::Configuration)?;
        let name = self.path.file_name().ok_or(Error::Configuration)?;
        let tmp = parent.join(format!(
            ".{}.{}.tmp",
            name.to_string_lossy(),
            Uuid::new_v4().simple(),
        ));
        let result = write_atomic_reservations(&self.path, parent, &tmp, ids);
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result
    }
}
