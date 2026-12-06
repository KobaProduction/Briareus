//! Ownership records for native Cargo intermediate directories. Legacy roots
//! without a record stay unclassified; a missing owner is not deletion authority.
use anyhow::{Context, Result, ensure};
#[path = "cache_eviction.rs"]
mod eviction;
pub use eviction::{RetentionPolicy, available_bytes, prune};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawFd,
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
struct Owner {
    version: u32,
    workspace_root: PathBuf,
    build_directory: PathBuf,
    lease_key: String,
}

pub fn lease_key(root: &Path) -> String {
    format!("cargo-{:x}", Sha256::digest(root.as_os_str().as_bytes()))
}

pub fn build_key(cache: &Path, build: &Path) -> Option<String> {
    let relative = build.strip_prefix(cache.join("builds/cargo")).ok()?;
    let parts: Vec<_> = relative.components().collect();
    if parts.len() != 2 {
        return None;
    }
    let a = parts[0].as_os_str().to_str()?;
    let b = parts[1].as_os_str().to_str()?;
    (a.len() == 2 && b.len() == 14 && a.bytes().chain(b.bytes()).all(|v| v.is_ascii_hexdigit()))
        .then(|| format!("{a}{b}"))
}

pub fn ordinary_build_path(cache: &Path, build: &Path) -> bool {
    if build_key(cache, build).is_none() {
        return false;
    }
    let Ok(relative) = build.strip_prefix(cache) else {
        return false;
    };
    let mut path = cache.to_path_buf();
    for component in relative.components() {
        path.push(component);
        match path.symlink_metadata() {
            Ok(meta) if meta.file_type().is_dir() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
            _ => return false,
        }
    }
    true
}

fn ordinary_directory(path: &Path, create: bool) -> Result<()> {
    if create {
        match fs::create_dir(path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    ensure!(
        path.symlink_metadata()?.file_type().is_dir(),
        "invalid cache directory"
    );
    Ok(())
}

fn record_directory(cache: &Path, create: bool) -> Result<PathBuf> {
    let directory = cache.join(".owners");
    ordinary_directory(&directory, create)?;
    let directory = directory.join("cargo");
    ordinary_directory(&directory, create)?;
    Ok(directory)
}

fn missing(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
}

fn read_record(path: &Path) -> Result<(File, Owner)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    decode_record(file)
}

fn decode_record(mut file: File) -> Result<(File, Owner)> {
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 16 * 1024,
        "invalid cache owner record"
    );
    let mut bytes = Vec::new();
    (&mut file).take(16 * 1024 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 16 * 1024, "oversized cache owner record");
    let owner = serde_json::from_slice(&bytes)?;
    Ok((file, owner))
}

pub fn record(cache: &Path, root: &Path, build: &Path, touch: bool) -> Result<()> {
    let key = build_key(cache, build).context("invalid native Cargo build directory")?;
    let expected = Owner {
        version: 1,
        workspace_root: root.to_path_buf(),
        build_directory: build.to_path_buf(),
        lease_key: lease_key(root),
    };
    ensure!(
        ordinary_build_path(cache, build),
        "invalid managed build path"
    );
    let directory = match record_directory(cache, touch) {
        Ok(directory) => directory,
        Err(e) if !touch && missing(&e) => return Ok(()),
        Err(e) => return Err(e),
    };
    let path = directory.join(format!("{key}.json"));
    match read_record(&path) {
        Ok((file, existing)) => {
            ensure!(
                existing == expected,
                "managed Cargo build directory has a different owner"
            );
            if touch {
                file.set_modified(SystemTime::now())?;
            }
            return Ok(());
        }
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
        Err(e) => return Err(e),
    }
    // A read-only metadata query or clean of an absent directory must
    // not create a new build tree or an owner record.
    if !touch {
        return Ok(());
    }
    let mut temporary = tempfile::NamedTempFile::new_in(&directory)?;
    serde_json::to_writer(temporary.as_file_mut(), &expected)?;
    temporary.as_file_mut().write_all(b"\n")?;
    match temporary.persist_noclobber(&path) {
        Ok(_) => Ok(()),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
            let (file, existing) = read_record(&path)?;
            ensure!(
                existing == expected,
                "managed Cargo build directory has a different owner"
            );
            file.set_modified(SystemTime::now())?;
            Ok(())
        }
        Err(e) => Err(e.error.into()),
    }
}

fn active(cache: &Path, key: &str) -> Option<bool> {
    if ordinary_directory(&cache.join(".leases"), false).is_err() {
        return None;
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(cache.join(".leases").join(format!("{key}.lock")))
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    // SAFETY: fd belongs to a live File. This probe does not create,
    // modify or remove the lease; dropping it releases a successful lock.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Some(false)
    } else if io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
        Some(true)
    } else {
        None
    }
}

fn allocated_bytes(path: &Path) -> Result<u64> {
    let device = path.symlink_metadata()?.dev();
    let mut pending = vec![path.to_path_buf()];
    let mut seen = HashSet::new();
    let mut bytes = 0u64;
    while let Some(path) = pending.pop() {
        let meta = path.symlink_metadata()?;
        ensure!(meta.dev() == device, "cache crosses filesystem boundary");
        if !seen.insert((meta.dev(), meta.ino())) {
            continue;
        }
        bytes = bytes.saturating_add(meta.blocks().saturating_mul(512));
        if meta.file_type().is_dir() {
            for entry in fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        }
    }
    Ok(bytes)
}

pub fn inventory(cache: &Path, projects: &Path) -> Result<serde_json::Value> {
    let root = cache.join("builds/cargo");
    let mut entries = Vec::new();
    // Reject symlinked parent directories rather than following them.
    for directory in [cache.join("builds"), root.clone()] {
        match ordinary_directory(&directory, false) {
            Ok(()) => {}
            Err(e) if missing(&e) => return Ok(serde_json::json!({"entries": entries})),
            Err(e) => return Err(e),
        }
    }
    let owners = match record_directory(cache, false) {
        Ok(directory) => Some(directory),
        Err(e) if missing(&e) => None,
        Err(e) => return Err(e),
    };
    for prefix in fs::read_dir(root)? {
        let prefix = prefix?;
        if !prefix.file_type()?.is_dir() {
            continue;
        }
        for item in fs::read_dir(prefix.path())? {
            let item = item?;
            let build = item.path();
            let Some(key) = build_key(cache, &build) else {
                continue;
            };
            if !item.file_type()?.is_dir() {
                continue;
            }
            let mut entry = serde_json::json!({
                "build_directory": build,
                "allocated_bytes": allocated_bytes(&build).ok(),
                "owner_state": "unregistered",
                "active_lease": null,
            });
            if let Some(directory) = &owners {
                let record = directory.join(format!("{key}.json"));
                match read_record(&record) {
                    Ok((file, owner)) => {
                        let valid = owner.version == 1
                            && owner.build_directory == build
                            && owner.workspace_root.starts_with(projects)
                            && owner.workspace_root != projects
                            && owner.lease_key == lease_key(&owner.workspace_root);
                        if !valid {
                            entry["owner_state"] = "invalid".into();
                        } else {
                            let state = match owner.workspace_root.symlink_metadata() {
                                Ok(meta)
                                    if meta.is_dir()
                                        && owner.workspace_root.canonicalize().ok().as_ref()
                                            == Some(&owner.workspace_root) =>
                                {
                                    "present"
                                }
                                Ok(_) => "unknown",
                                Err(e) if e.kind() == io::ErrorKind::NotFound => "missing",
                                Err(_) => "unknown",
                            };
                            entry["owner_state"] = state.into();
                            entry["workspace_root"] = serde_json::to_value(&owner.workspace_root)?;
                            entry["active_lease"] =
                                serde_json::to_value(active(cache, &owner.lease_key))?;
                            entry["last_used_unix_seconds"] = serde_json::to_value(
                                file.metadata()
                                    .ok()
                                    .and_then(|m| m.modified().ok())
                                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                                    .map(|t| t.as_secs()),
                            )?;
                        }
                    }
                    Err(e)
                        if e.downcast_ref::<io::Error>()
                            .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => {}
                    Err(_) => entry["owner_state"] = "invalid".into(),
                }
            }
            entries.push(entry);
        }
    }
    entries.sort_by(|a, b| {
        a["build_directory"]
            .as_str()
            .cmp(&b["build_directory"].as_str())
    });
    Ok(serde_json::json!({
        "entries": entries,
        "note": "Read-only point-in-time inventory; per-root allocated bytes may overlap through hardlinks. Missing owner is not deletion authority."
    }))
}
