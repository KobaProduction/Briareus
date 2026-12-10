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

#[cfg(unix)]
fn open_script_file(dir: &Dir, name: &str) -> Result<std::fs::File, EngineError> {
    use rustix::fs::{Mode, OFlags, openat};
    let fd = openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| unavailable())?;
    Ok(std::fs::File::from(fd))
}

#[cfg(not(unix))]
fn open_script_file(_: &Dir, _: &str) -> Result<std::fs::File, EngineError> {
    Err(EngineError::Configuration)
}

fn source_bytes(file: std::fs::File) -> Result<Vec<u8>, EngineError> {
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
    Ok(bytes)
}

fn read_source(dir: &Dir, name: &str) -> Result<ScriptSource, EngineError> {
    validate_name(name)?;
    let bytes = source_bytes(open_script_file(dir, name)?)?;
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

enum ListedScript {
    Found(Value),
    Filtered,
    Skipped,
}

fn listed_script(dir: &Dir, name: &str, filter: &str) -> ListedScript {
    if validate_name(name).is_err() {
        return ListedScript::Skipped;
    }
    if !name.to_lowercase().contains(filter) {
        return ListedScript::Filtered;
    }
    match read_source(dir, name) {
        Ok(source) => ListedScript::Found(json!({
            "script_name":source.identity.script_name,
            "source_sha256":source.identity.source_sha256,
            "size_bytes":source.code.len()
        })),
        Err(_) => ListedScript::Skipped,
    }
}

fn inventory_scripts(dir: &Dir, filter: &str) -> Result<(Vec<Value>, usize), EngineError> {
    let mut entries = Vec::new();
    let mut skipped = 0;
    for (index, entry) in dir.entries().map_err(|_| unavailable())?.enumerate() {
        if index >= MAX_ENTRIES {
            return Err(EngineError::CallerRejected(
                "Project script inventory exceeds 256 directory entries".into(),
            ));
        }
        let entry = entry.map_err(|_| unavailable())?;
        let name = entry.file_name();
        match name.to_str().map(|name| listed_script(dir, name, filter)) {
            Some(ListedScript::Found(value)) => entries.push(value),
            Some(ListedScript::Filtered) => {}
            _ => skipped += 1,
        }
    }
    Ok((entries, skipped))
}

pub(crate) fn list(root: &Dir, id: &str, filter: &str) -> Result<Value, EngineError> {
    if filter.len() > 256 {
        return Err(invalid());
    }
    let (mut entries, skipped) = match project_dir(root, id)? {
        Some(dir) => inventory_scripts(&dir, &filter.to_lowercase())?,
        None => (Vec::new(), 0),
    };
    entries.sort_by(|a, b| a["script_name"].as_str().cmp(&b["script_name"].as_str()));
    Ok(json!({
        "project_id":id,"workspace_directory":format!("analysis-scripts/{id}"),
        "count":entries.len(),"scripts":entries,"skipped_entries":skipped
    }))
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

fn reviewed_source(
    root: &Dir,
    id: &str,
    name: &str,
    expected: &str,
) -> Result<ScriptSource, EngineError> {
    let imports = child(root, "analysis-script-imports")?.ok_or_else(unavailable)?;
    let staging = child(&imports, id)?.ok_or_else(unavailable)?;
    let source = read_source(&staging, name)?;
    if source.identity.source_sha256 != expected {
        return Err(EngineError::CallerRejected(
            "Reviewed source SHA-256 mismatch".into(),
        ));
    }
    Ok(source)
}

fn script_temp_file(dir: &Dir, name: &str) -> Result<cap_std::fs::File, EngineError> {
    let mut options = cap_std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    dir.open_with(name, &options).map_err(|_| unavailable())
}

fn publish_script_bytes(
    destination: &Dir,
    temp: &str,
    file: &mut cap_std::fs::File,
    source: &ScriptSource,
    id: &str,
) -> Result<Value, EngineError> {
    file.write_all(source.code.as_bytes())
        .map_err(|_| unavailable())?;
    file.sync_all().map_err(|_| unavailable())?;
    // Directory-relative hard-link publication is atomic, even under
    // concurrent attempts to install this exact reviewed source.
    let identity = &source.identity;
    let changed = match destination.hard_link(temp, destination, &identity.script_name) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(_) => return Err(unavailable()),
    };
    installed(
        destination,
        id,
        &identity.script_name,
        &identity.source_sha256,
        changed,
    )
}

fn publish_script(
    destination: &Dir,
    id: &str,
    source: &ScriptSource,
) -> Result<Value, EngineError> {
    let temp = format!(".install-{}.part", uuid::Uuid::new_v4());
    let mut file = script_temp_file(destination, &temp)?;
    let result = publish_script_bytes(destination, &temp, &mut file, source, id);
    drop(file);
    destination.remove_file(&temp).map_err(|_| unavailable())?;
    result
}

pub(crate) fn install(
    root: &Dir,
    id: &str,
    name: &str,
    expected: &str,
) -> Result<Value, EngineError> {
    validate_project(id)?;
    validate_name(name)?;
    let source = reviewed_source(root, id, name, expected)?;
    let scripts = ensure_child(root, "analysis-scripts")?;
    let destination = ensure_child(&scripts, id)?;
    match destination.symlink_metadata(name) {
        Ok(_) => return installed(&destination, id, name, expected, false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return Err(unavailable()),
    }
    publish_script(&destination, id, &source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviewed_script_name_rejects_escape_and_non_java_sources() {
        for name in [
            "",
            "../start.java",
            ".java",
            "1run.java",
            "bad-name.java",
            "run.py",
        ] {
            assert!(validate_name(name).is_err(), "{name}");
        }
        assert!(validate_name("Read_Program.java").is_ok());
    }

    #[test]
    fn inventory_distinguishes_filtered_from_invalid_entries() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open_ambient_dir(temp.path(), cap_std::ambient_authority()).unwrap();
        std::fs::write(temp.path().join("Read.java"), "public class Read {}").unwrap();
        std::fs::write(temp.path().join("invalid!.java"), "invalid").unwrap();
        std::fs::write(temp.path().join("Write.java"), "public class Write {}").unwrap();
        let (listed, skipped) = inventory_scripts(&dir, "read").unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["script_name"], "Read.java");
        assert_eq!(skipped, 1);
    }
}
