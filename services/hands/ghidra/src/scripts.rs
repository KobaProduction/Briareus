//! Read reviewed Java sources from the existing Server workspace, scoped by
//! stable project identity. Never install or execute an arbitrary native path.
use crate::engine::EngineError;
use cap_std::fs::Dir;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

pub(crate) const MAX_SOURCE: usize = 256 * 1024;
const MAX_ENTRIES: usize = 256;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScriptIdentity {
    pub script_name: String,
    pub source_sha256: String,
}
pub struct ScriptSource {
    pub identity: ScriptIdentity,
    pub code: String,
}
fn invalid() -> EngineError {
    EngineError::Invalid("invalid project-scoped Java script path")
}
fn unavailable() -> EngineError {
    EngineError::Rejected("Project script source unavailable".into())
}
fn validate_project(id: &str) -> Result<(), EngineError> {
    if id.strip_prefix("ghp_").is_some_and(|s| {
        s.len() == 24
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        Ok(())
    } else {
        Err(invalid())
    }
}
fn validate_name(name: &str) -> Result<(), EngineError> {
    let Some(stem) = name.strip_suffix(".java") else {
        return Err(invalid());
    };
    if stem.is_empty()
        || stem.len() > 200
        || !stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || stem.as_bytes()[0].is_ascii_digit()
    {
        return Err(invalid());
    }
    Ok(())
}
#[cfg(unix)]
fn child(dir: &Dir, name: &str) -> Result<Option<Dir>, EngineError> {
    use rustix::fs::{Mode, OFlags, openat};
    match openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Ok(Some(Dir::from_std_file(std::fs::File::from(fd)))),
        Err(rustix::io::Errno::NOENT) => Ok(None),
        Err(_) => Err(unavailable()),
    }
}
#[cfg(not(unix))]
fn child(_: &Dir, _: &str) -> Result<Option<Dir>, EngineError> {
    Err(EngineError::Configuration)
}

fn project_dir(root: &Dir, id: &str) -> Result<Option<Dir>, EngineError> {
    validate_project(id)?;
    let Some(scripts) = child(root, "analysis-scripts")? else {
        return Ok(None);
    };
    child(&scripts, id)
}

fn read_source(dir: &Dir, name: &str) -> Result<ScriptSource, EngineError> {
    validate_name(name)?;
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags, openat};
        let fd = openat(
            dir,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| unavailable())?;
        std::fs::File::from(fd)
    };
    #[cfg(not(unix))]
    return Err(EngineError::Configuration);
    let meta = file.metadata().map_err(|_| unavailable())?;
    if !meta.is_file() || meta.len() > MAX_SOURCE as u64 {
        return Err(invalid());
    }
    let mut bytes = Vec::new();
    file.take(MAX_SOURCE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable())?;
    if bytes.is_empty() || bytes.len() > MAX_SOURCE {
        return Err(invalid());
    }
    let hash = format!("{:x}", Sha256::digest(&bytes));
    let code = String::from_utf8(bytes).map_err(|_| invalid())?;
    if code.trim().is_empty() {
        return Err(invalid());
    }
    Ok(ScriptSource {
        identity: ScriptIdentity {
            script_name: name.into(),
            source_sha256: hash,
        },
        code,
    })
}

pub(crate) fn read(root: &Dir, id: &str, name: &str) -> Result<ScriptSource, EngineError> {
    let dir = project_dir(root, id)?.ok_or_else(unavailable)?;
    read_source(&dir, name)
}

pub(crate) fn list(root: &Dir, id: &str, filter: &str) -> Result<Value, EngineError> {
    if filter.len() > 256 {
        return Err(invalid());
    }
    let mut entries = Vec::new();
    let mut skipped = 0usize;
    if let Some(dir) = project_dir(root, id)? {
        for (index, entry) in dir.entries().map_err(|_| unavailable())?.enumerate() {
            if index >= MAX_ENTRIES {
                return Err(EngineError::CallerRejected(
                    "Project script inventory exceeds 256 directory entries".into(),
                ));
            }
            let entry = entry.map_err(|_| unavailable())?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                skipped += 1;
                continue;
            };
            if validate_name(name).is_err() {
                skipped += 1;
                continue;
            }
            if !name.to_lowercase().contains(&filter.to_lowercase()) {
                continue;
            }
            match read_source(&dir,name){
                Ok(source)=>entries.push(json!({"script_name":source.identity.script_name,"source_sha256":source.identity.source_sha256,"size_bytes":source.code.len()})),
                Err(_)=>skipped+=1,
            }
        }
    }
    entries.sort_by(|a, b| a["script_name"].as_str().cmp(&b["script_name"].as_str()));
    Ok(
        json!({"project_id":id,"workspace_directory":format!("analysis-scripts/{id}"),"scripts":entries,"count":entries.len(),"skipped_entries":skipped}),
    )
}

// Copy a reviewed source snapshot only. This is not script execution and
// cannot read a different project's installed or staged script directory.
fn ensure_child(dir: &Dir, name: &str) -> Result<Dir, EngineError> {
    match dir.create_dir(name) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(unavailable()),
    }
    child(dir, name)?.ok_or_else(unavailable)
}

fn installed(
    dir: &Dir,
    id: &str,
    name: &str,
    expected: &str,
    changed: bool,
) -> Result<Value, EngineError> {
    let source = read_source(dir, name)?;
    if source.identity.source_sha256 != expected {
        return Err(EngineError::CallerRejected(
            "Existing project script differs; no overwrite".into(),
        ));
    }
    Ok(json!({
        "project_id": id,
        "script_name": name,
        "source_sha256": expected,
        "size_bytes": source.code.len(),
        "workspace_path": format!("analysis-scripts/{id}/{name}"),
        "changed": changed,
        "executed": false
    }))
}

pub(crate) fn install(
    root: &Dir,
    id: &str,
    name: &str,
    expected: &str,
) -> Result<Value, EngineError> {
    validate_project(id)?;
    validate_name(name)?;
    let imports = child(root, "analysis-script-imports")?.ok_or_else(unavailable)?;
    let staging = child(&imports, id)?.ok_or_else(unavailable)?;
    let source = read_source(&staging, name)?;
    if source.identity.source_sha256 != expected {
        return Err(EngineError::CallerRejected(
            "Reviewed source SHA-256 mismatch".into(),
        ));
    }
    let scripts = ensure_child(root, "analysis-scripts")?;
    let destination = ensure_child(&scripts, id)?;
    match destination.symlink_metadata(name) {
        Ok(_) => return installed(&destination, id, name, expected, false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(unavailable()),
    }
    let temp = format!(".install-{}.part", uuid::Uuid::new_v4());
    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = destination
        .open_with(&temp, &options)
        .map_err(|_| unavailable())?;
    let result = (|| {
        file.write_all(source.code.as_bytes())
            .map_err(|_| unavailable())?;
        file.sync_all().map_err(|_| unavailable())?;
        // Directory-relative hard-link publication is atomic and never
        // replaces an existing script, including a concurrent publication.
        let changed = match destination.hard_link(&temp, &destination, name) {
            Ok(()) => true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
            Err(_) => return Err(unavailable()),
        };
        installed(&destination, id, name, expected, changed)
    })();
    drop(file);
    destination.remove_file(&temp).map_err(|_| unavailable())?;
    result
}
