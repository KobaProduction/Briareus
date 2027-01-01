//! Read-only checks of native project storage. The Java engine is the sole
//! writer: its create endpoint deletes old storage and its delete endpoint
//! does not report individual filesystem failures.
use crate::{engine::EngineError, projects::Project};
use cap_std::{ambient_authority, fs::Dir};
use serde_json::Value;
use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Clone)]
pub struct ProjectStorage {
    root: PathBuf,
    dir: Arc<Dir>,
}

fn invalid() -> EngineError {
    EngineError::Invalid("invalid project storage path")
}
pub(crate) fn check_parent(path: &Path) -> Result<(), EngineError> {
    if path.components().any(|part| {
        part.as_os_str()
            .to_string_lossy()
            .to_ascii_lowercase()
            .ends_with(".rep")
    }) {
        return Err(invalid());
    }
    Ok(())
}
fn io_error(_: std::io::Error) -> EngineError {
    EngineError::Rejected("Project storage verification failed".into())
}

fn valid_project_name(name: &str) -> Result<(), EngineError> {
    if name.is_empty()
        || name.len() > 200
        || name.starts_with('.')
        || name.contains(".gpr")
        || name.contains(".rep")
        || name
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':'))
        || name.trim() != name
    {
        return Err(invalid());
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ProjectEntry {
    Marker,
    Repository,
}

impl ProjectEntry {
    fn accepts(self, metadata: &cap_std::fs::Metadata) -> bool {
        match self {
            Self::Marker => metadata.is_file(),
            Self::Repository => metadata.is_dir(),
        }
    }
}

impl ProjectStorage {
    pub fn new(root: &Path) -> Result<Self, EngineError> {
        if !root.is_absolute() || root == Path::new("/") {
            return Err(EngineError::Configuration);
        }
        let canonical = root.canonicalize().map_err(io_error)?;
        if canonical != root {
            return Err(EngineError::Configuration);
        }
        Ok(Self {
            root: canonical,
            dir: Arc::new(Dir::open_ambient_dir(root, ambient_authority()).map_err(io_error)?),
        })
    }

    /// Match the headless provider's depth limit without walking .rep storage,
    /// links or files outside the verified project root.
    pub(crate) fn catalog(&self) -> Result<(Vec<Project>, bool), EngineError> {
        let mut projects = Vec::new();
        let mut complete = true;
        let mut pending = vec![PathBuf::new()];
        while let Some(parent) = pending.pop() {
            let entries = match self.catalog_entries(&parent) {
                Ok(entries) => entries,
                Err(err) if parent.as_os_str().is_empty() => return Err(err),
                Err(_) => {
                    complete = false;
                    continue;
                }
            };
            for entry in entries {
                complete &= self.catalog_entry(entry, &parent, &mut pending, &mut projects)?;
            }
        }
        Ok((projects, complete))
    }

    fn catalog_entries(&self, parent: &Path) -> Result<cap_std::fs::ReadDir, EngineError> {
        if parent.as_os_str().is_empty() {
            return self.dir.entries().map_err(io_error);
        }
        self.verify_existing_parents(parent)?;
        self.dir.read_dir(parent).map_err(io_error)
    }

    fn catalog_entry(
        &self,
        entry: std::io::Result<cap_std::fs::DirEntry>,
        parent: &Path,
        pending: &mut Vec<PathBuf>,
        projects: &mut Vec<Project>,
    ) -> Result<bool, EngineError> {
        let Ok((kind, entry)) = entry.and_then(|e| Ok((e.file_type()?, e))) else {
            return Ok(false);
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return Ok(false);
        };
        if kind.is_dir()
            && parent.components().count() < 3
            && !name.to_ascii_lowercase().ends_with(".rep")
        {
            pending.push(parent.join(name));
        } else if kind.is_file()
            && let Some(base) = name.strip_suffix(".gpr")
        {
            return self.catalog_marker(parent, name, base, projects);
        }
        Ok(true)
    }

    fn catalog_marker(
        &self,
        parent: &Path,
        name: &str,
        base: &str,
        projects: &mut Vec<Project>,
    ) -> Result<bool, EngineError> {
        let path = self.root.join(parent).join(name);
        let project = Project {
            name: base.into(),
            path: path.to_str().ok_or_else(invalid)?.into(),
        };
        match self.presence(&project) {
            Ok((true, true)) => projects.push(project),
            Ok(_) => {}
            Err(_) => return Ok(false),
        }
        Ok(true)
    }

    pub(crate) fn matches_engine(&self, info: &Value) -> Result<(), EngineError> {
        if info["project_root"]["path"].as_str() != self.root.to_str()
            || info["project_root"]["exists"] != Value::Bool(true)
        {
            return Err(EngineError::Configuration);
        }
        Ok(())
    }

    pub(crate) fn destination(&self, name: &str, parent: &str) -> Result<Project, EngineError> {
        valid_project_name(name)?;
        let parent = self.parent_path(parent);
        let relative = parent.strip_prefix(&self.root).map_err(|_| invalid())?;
        check_parent(relative)?;
        if relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(invalid());
        }
        self.verify_existing_parents(relative)?;
        let path = parent.join(format!("{name}.gpr"));
        Ok(Project {
            name: name.into(),
            path: path.to_str().ok_or_else(invalid)?.into(),
        })
    }

    fn parent_path(&self, parent: &str) -> PathBuf {
        if parent.is_empty() {
            return self.root.clone();
        }
        let path = Path::new(parent);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        }
    }

    fn verify_existing_parents(&self, relative: &Path) -> Result<(), EngineError> {
        // The native API may create a missing parent. Inspect every existing
        // component without following symlinks before the Java mutation.
        let mut current = PathBuf::new();
        for part in relative.components() {
            current.push(part.as_os_str());
            match self.dir.symlink_metadata(&current) {
                Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
                Ok(_) => return Err(invalid()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(io_error(error)),
            }
        }
        Ok(())
    }

    /// Check both marker and repository, including orphaned project storage.
    pub(crate) fn presence(&self, project: &Project) -> Result<(bool, bool), EngineError> {
        let path = Path::new(&project.path);
        let parent = path.parent().ok_or_else(invalid)?;
        let canonical = self.destination(&project.name, parent.to_str().ok_or_else(invalid)?)?;
        if canonical.path != project.path {
            return Err(invalid());
        }
        let marker = path.strip_prefix(&self.root).map_err(|_| invalid())?;
        let storage = marker.with_extension("rep");
        Ok((
            self.exists_expected(marker, ProjectEntry::Marker)?,
            self.exists_expected(&storage, ProjectEntry::Repository)?,
        ))
    }

    // Headless Ghidra rewrites project.prp when opening a project. Inventory
    // must not open a project or read its contents just to order the list.
    pub(crate) fn last_open_ms(&self, project: &Project) -> Option<i64> {
        if self.presence(project).ok()? != (true, true) {
            return None;
        }
        let marker = Path::new(&project.path).strip_prefix(&self.root).ok()?;
        let path = marker.with_extension("rep").join("project.prp");
        let meta = self.dir.symlink_metadata(path).ok()?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return None;
        }
        let modified = meta.modified().ok()?.into_std();
        let elapsed = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
        i64::try_from(elapsed.as_millis()).ok()
    }

    /// Project IDs are path hashes. A repository directory survives a Ghidra rename,
    /// but a new project at the same path must not inherit its copy receipts.
    pub(crate) fn repository_identity(&self, project: &Project) -> Option<String> {
        use sha2::{Digest, Sha256};
        if self.presence(project).ok()? != (true, true) {
            return None;
        }
        let relative = Path::new(&project.path).strip_prefix(&self.root).ok()?;
        let directory = self.dir.open_dir(relative.with_extension("rep")).ok()?;
        let metadata = directory.dir_metadata().ok()?;
        let mut digest = Sha256::new();
        digest.update(created_nanos(&metadata)?.to_le_bytes());
        #[cfg(unix)]
        {
            use cap_std::fs::MetadataExt;
            digest.update(metadata.dev().to_le_bytes());
            digest.update(metadata.ino().to_le_bytes());
        }
        #[cfg(windows)]
        digest.update(created_nanos(&self.dir.symlink_metadata(relative).ok()?)?.to_le_bytes());
        Some(format!("{:x}", digest.finalize()))
    }

    fn exists_expected(&self, path: &Path, kind: ProjectEntry) -> Result<bool, EngineError> {
        match self.dir.symlink_metadata(path) {
            Ok(meta) if !meta.file_type().is_symlink() && kind.accepts(&meta) => Ok(true),
            Ok(_) => Err(invalid()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(io_error(error)),
        }
    }

    pub(crate) fn require_absent(&self, project: &Project) -> Result<(), EngineError> {
        if self.presence(project)? != (false, false) {
            return Err(EngineError::CallerRejected(
                "Project destination already exists; refusing native create".into(),
            ));
        }
        Ok(())
    }
}

fn created_nanos(metadata: &cap_std::fs::Metadata) -> Option<u128> {
    metadata
        .created()
        .ok()?
        .into_std()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|time| time.as_nanos())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_storage(root: &Path) {
        std::fs::create_dir(root.join("original.rep")).unwrap();
        std::fs::write(root.join("original.gpr"), b"").unwrap();
    }

    fn rename_storage(root: &Path) {
        for ext in ["gpr", "rep"] {
            std::fs::rename(
                root.join(format!("original.{ext}")),
                root.join(format!("renamed.{ext}")),
            )
            .unwrap();
        }
    }

    #[test]
    fn repository_identity_survives_rename_and_distinguishes_reused_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let storage = ProjectStorage::new(&root).unwrap();
        let original = storage.destination("original", "").unwrap();
        let renamed = storage.destination("renamed", "").unwrap();
        assert!(storage.repository_identity(&original).is_none());
        create_storage(&root);
        let identity = storage.repository_identity(&original).unwrap();
        rename_storage(&root);
        assert_eq!(
            storage.repository_identity(&renamed),
            Some(identity.clone())
        );
        assert!(storage.repository_identity(&original).is_none());
        create_storage(&root);
        assert_ne!(storage.repository_identity(&original).unwrap(), identity);
    }

    #[test]
    fn project_name_rejects_native_storage_extensions_and_path_escape() {
        for name in [
            "", ".hidden", "run.gpr", "run.rep", "../run", "run\\dir", "run:dir", " run",
        ] {
            assert!(valid_project_name(name).is_err(), "{name}");
        }
        assert!(valid_project_name("EFI_Firmware_001").is_ok());
    }
}
