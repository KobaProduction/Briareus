//! Workspace capabilities. Paths are always interpreted within an opened root.
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    io,
    path::{Component, Path, PathBuf},
    sync::Arc,
};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum FileError {
    #[error("invalid workspace path")]
    Path,
    #[error("workspace path not found")]
    NotFound,
    #[error("destination already exists")]
    Exists,
    #[error("file operation failed")]
    Io,
    #[error("upload size limit exceeded")]
    Limit,
}
fn io_error(e: io::Error) -> FileError {
    match e.kind() {
        io::ErrorKind::NotFound => FileError::NotFound,
        io::ErrorKind::AlreadyExists => FileError::Exists,
        _ => FileError::Io,
    }
}
#[derive(Clone)]
pub struct Files {
    dir: Arc<Dir>,
    root: PathBuf,
    pub max_upload: u64,
}
#[derive(Serialize)]
pub struct Entry {
    pub path: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub size_bytes: u64,
    pub modified_at_ns: u128,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mime_type: String,
}
#[derive(Default)]
struct WorkspaceUsage {
    files: u64,
    size_bytes: u64,
}

fn inaccessible_descendant(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
    )
}

impl WorkspaceUsage {
    fn visit(&mut self, entry: &cap_std::fs::DirEntry) -> io::Result<()> {
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            return Ok(());
        }
        if kind.is_dir() {
            return self.walk(&entry.open_dir()?);
        }
        if kind.is_file() {
            let metadata = entry.metadata()?;
            self.files = self.files.saturating_add(1);
            self.size_bytes = self.size_bytes.saturating_add(metadata.len());
        }
        Ok(())
    }

    fn walk(&mut self, dir: &Dir) -> io::Result<()> {
        for entry in dir.entries()? {
            let result = entry.and_then(|entry| self.visit(&entry));
            if let Err(error) = result
                && !inaccessible_descendant(&error)
            {
                return Err(error);
            }
        }
        Ok(())
    }
}

impl Files {
    pub fn new(root: PathBuf, max_upload: u64) -> Result<Self, FileError> {
        if !root.is_absolute() {
            return Err(FileError::Path);
        }
        std::fs::create_dir_all(&root).map_err(io_error)?;
        let root = root.canonicalize().map_err(io_error)?;
        let dir = Arc::new(Dir::open_ambient_dir(&root, ambient_authority()).map_err(io_error)?);
        Ok(Self {
            dir,
            root,
            max_upload,
        })
    }
    fn requested_relative_path(&self, raw: &str) -> Result<PathBuf, FileError> {
        let raw = raw.trim().replace('\\', "/");
        if raw.contains('\0') {
            return Err(FileError::Path);
        }
        let input = Path::new(&raw);
        if !input.is_absolute() {
            return Ok(input.to_path_buf());
        }
        Ok(input
            .strip_prefix(&self.root)
            .unwrap_or_else(|_| Path::new(raw.trim_start_matches('/')))
            .to_path_buf())
    }

    fn clean_relative_path(path: &Path) -> Result<PathBuf, FileError> {
        if path
            .components()
            .any(|component| !matches!(component, Component::Normal(_) | Component::CurDir))
        {
            return Err(FileError::Path);
        }
        let mut clean = PathBuf::new();
        for component in path.components() {
            if let Component::Normal(name) = component {
                clean.push(name);
            }
        }
        Ok(clean)
    }

    fn repeats_workspace_root(&self, clean: &Path) -> bool {
        self.root
            .strip_prefix("/")
            .is_ok_and(|prefix| !prefix.as_os_str().is_empty() && clean.starts_with(prefix))
    }

    pub fn relative(&self, raw: &str, root_allowed: bool) -> Result<PathBuf, FileError> {
        let requested = self.requested_relative_path(raw)?;
        let mut clean = Self::clean_relative_path(&requested)?;
        if self.repeats_workspace_root(&clean) {
            return Err(FileError::Path);
        }
        if clean.as_os_str().is_empty() {
            if !root_allowed {
                return Err(FileError::Path);
            }
            clean.push(".");
        }
        Ok(clean)
    }

    fn check(&self, p: &Path, missing: bool) -> Result<(), FileError> {
        let mut walked = PathBuf::new();
        for c in p.components() {
            walked.push(c.as_os_str());
            match self.dir.symlink_metadata(&walked) {
                Ok(m) if m.is_symlink() => return Err(FileError::Path),
                Ok(_) => {}
                Err(e) if missing && e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(io_error(e)),
            }
        }
        Ok(())
    }
    fn entry_kind(metadata: &cap_std::fs::Metadata) -> Result<&'static str, FileError> {
        if metadata.is_dir() {
            return Ok("directory");
        }
        if metadata.is_file() {
            return Ok("file");
        }
        Err(FileError::Path)
    }

    fn entry_modified_ns(metadata: &cap_std::fs::Metadata) -> u128 {
        use cap_std::fs::MetadataExt;
        (i128::from(metadata.mtime()) * 1_000_000_000 + i128::from(metadata.mtime_nsec())).max(0)
            as u128
    }

    fn entry_mime(path: &Path, metadata: &cap_std::fs::Metadata) -> String {
        if !metadata.is_file() {
            return String::new();
        }
        mime_guess::from_path(path).first_raw().unwrap_or("").into()
    }

    fn entry_size(metadata: &cap_std::fs::Metadata) -> u64 {
        if metadata.is_file() {
            metadata.len()
        } else {
            0
        }
    }

    fn entry(&self, path: &Path) -> Result<Entry, FileError> {
        self.check(path, false)?;
        let metadata = self.dir.metadata(path).map_err(io_error)?;
        let kind = Self::entry_kind(&metadata)?;
        Ok(Entry {
            path: display_path(path),
            name: path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into(),
            kind,
            size_bytes: Self::entry_size(&metadata),
            modified_at_ns: Self::entry_modified_ns(&metadata),
            mime_type: Self::entry_mime(path, &metadata),
        })
    }

    pub fn list(&self, raw: &str, offset: usize, limit: usize) -> Result<Value, FileError> {
        let p = self.relative(raw, true)?;
        self.check(&p, false)?;
        let mut entries = Vec::new();
        for e in self.dir.read_dir(&p).map_err(io_error)? {
            let e = e.map_err(io_error)?;
            let t = e.file_type().map_err(io_error)?;
            if !t.is_file() && !t.is_dir() {
                continue;
            }
            let path = p.join(e.file_name());
            entries.push(self.entry(&path)?);
        }
        entries.sort_by_key(|e| (e.kind != "directory", e.name.to_lowercase()));
        let total = entries.len();
        let selected: Vec<_> = entries.into_iter().skip(offset).take(limit).collect();
        Ok(
            json!({"path":display_path(&p),"entries":selected,"count":selected.len(),"total":total,"offset":offset,"limit":limit,"truncated":offset.saturating_add(selected.len())<total}),
        )
    }
    pub fn mkdir(&self, raw: &str) -> Result<Entry, FileError> {
        let p = self.relative(raw, false)?;
        self.check(&p, true)?;
        self.dir.create_dir_all(&p).map_err(io_error)?;
        self.entry(&p)
    }
    pub fn delete(&self, raw: &str, recursive: bool) -> Result<Value, FileError> {
        let p = self.relative(raw, false)?;
        self.check(&p, true)?;
        match self.dir.symlink_metadata(&p) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(json!({"path":display_path(&p),"already_absent":true}));
            }
            Err(e) => return Err(io_error(e)),
            Ok(m) if m.is_symlink() => return Err(FileError::Path),
            Ok(m) if m.is_dir() => if recursive {
                self.dir.remove_dir_all(&p)
            } else {
                self.dir.remove_dir(&p)
            }
            .map_err(io_error)?,
            Ok(m) if m.is_file() => self.dir.remove_file(&p).map_err(io_error)?,
            _ => return Err(FileError::Path),
        }
        Ok(json!({"path":display_path(&p),"deleted":true}))
    }
    pub fn download(&self, raw: &str) -> Result<(Entry, std::fs::File), FileError> {
        let p = self.relative(raw, false)?;
        let entry = self.entry(&p)?;
        if entry.kind != "file" {
            return Err(FileError::Path);
        }
        let f = self.dir.open(&p).map_err(io_error)?;
        if !f.metadata().map_err(io_error)?.is_file() {
            return Err(FileError::Path);
        }
        Ok((entry, f.into_std()))
    }
    pub fn stage(&self) -> Result<StagedFile, FileError> {
        let name = PathBuf::from(format!(".panel-upload-{}.part", Uuid::new_v4().simple()));
        let file = self
            .dir
            .open_with(&name, OpenOptions::new().write(true).create_new(true))
            .map_err(io_error)?
            .into_std();
        Ok(StagedFile {
            dir: self.dir.clone(),
            name,
            file: Some(file),
        })
    }
    pub fn publish(
        &self,
        staged: &StagedFile,
        raw: &str,
        overwrite: bool,
    ) -> Result<Entry, FileError> {
        let p = self.relative(raw, false)?;
        self.check(&p, true)?;
        if let Some(parent) = p.parent().filter(|v| !v.as_os_str().is_empty()) {
            self.dir.create_dir_all(parent).map_err(io_error)?;
        }
        if overwrite {
            self.dir
                .rename(&staged.name, &self.dir, &p)
                .map_err(io_error)?;
        } else {
            self.dir
                .hard_link(&staged.name, &self.dir, &p)
                .map_err(io_error)?;
        }
        self.entry(&p)
    }
    pub fn stats(&self) -> Result<Value, FileError> {
        let filesystem = rustix::fs::fstatvfs(&*self.dir).map_err(|_| FileError::Io)?;
        let total = filesystem.f_blocks.saturating_mul(filesystem.f_frsize);
        let free = filesystem.f_bavail.saturating_mul(filesystem.f_frsize);
        let used = total.saturating_sub(filesystem.f_bfree.saturating_mul(filesystem.f_frsize));
        // A service-private or concurrently removed descendant does not
        // invalidate filesystem capacity. Count only readable workspace entries.
        let mut usage = WorkspaceUsage::default();
        usage.walk(&self.dir).map_err(io_error)?;
        Ok(json!({
            "root": self.root, "free_bytes":free,"used_bytes":used,"total_bytes":total,
            "free_display":size_display(free),"used_display":size_display(used),
            "total_display":size_display(total),"files":usage.files,
            "size_bytes":usage.size_bytes,"size_display":size_display(usage.size_bytes)
        }))
    }
}
pub struct StagedFile {
    dir: Arc<Dir>,
    name: PathBuf,
    pub file: Option<std::fs::File>,
}
impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = self.dir.remove_file(&self.name);
    }
}
fn display_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    if s == "." {
        "/".into()
    } else {
        s.trim_start_matches("./").to_owned()
    }
}
fn size_display(n: u64) -> String {
    let mut v = n as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if v < 1024.0 || unit == "TiB" {
            return if unit == "B" {
                format!("{n} B")
            } else {
                format!("{v:.1} {unit}")
            };
        }
        v /= 1024.0;
    }
    unreachable!()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn stats_keeps_accessible_files_when_subdirectory_is_private() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("visible.txt"), b"visible").unwrap();
        let private = root.path().join("private");
        std::fs::create_dir(&private).unwrap();
        std::fs::write(private.join("hidden.txt"), b"hidden").unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o000)).unwrap();
        let inaccessible = std::fs::read_dir(&private).is_err();
        let files = Files::new(root.path().to_path_buf(), 1024).unwrap();
        let stats = files.stats();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
        let stats = stats.unwrap();
        assert_eq!(stats["files"], if inaccessible { 1 } else { 2 });
        assert_eq!(stats["size_bytes"], if inaccessible { 7 } else { 13 });
        assert!(stats["total_bytes"].as_u64().unwrap() > 0);
    }
}
