//! Shared Server workspace file contract for screenshots and browser transfers.
//! Native download bytes are only published after a completed Chromium event.
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FileError {
    #[error("path escapes Server workspace or is invalid")]
    Path,
    #[error("workspace file does not exist")]
    Missing,
    #[error("destination already exists")]
    Exists,
    #[error("destination is not a regular file")]
    NotFile,
    #[error("browser workspace file operation failed")]
    Io,
    #[error("browser transfer exceeds configured limit")]
    Limit,
}
type Result<T> = std::result::Result<T, FileError>;

#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
}
fn canonical_component(current: &mut PathBuf, component: Component<'_>) -> Result<()> {
    match component {
        Component::CurDir => {}
        Component::Normal(name) => {
            current.push(name);
            match fs::symlink_metadata(&current) {
                Ok(_) => *current = current.canonicalize().map_err(|_| FileError::Path)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => return Err(FileError::Io),
            }
        }
        Component::ParentDir if current.pop() => {}
        _ => return Err(FileError::Path),
    }
    Ok(())
}

impl Workspace {
    pub fn new(root: &Path) -> Result<Self> {
        if !root.is_absolute() {
            return Err(FileError::Path);
        }
        let root = root.canonicalize().map_err(|_| FileError::Io)?;
        if !root.is_dir() || root == Path::new("/") {
            return Err(FileError::Path);
        }
        Ok(Self { root })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    fn resolve_relative(&self, relative: &Path) -> Result<PathBuf> {
        let prefix = self.root.strip_prefix("/").map_err(|_| FileError::Path)?;
        if relative.starts_with(prefix) {
            return Err(FileError::Path);
        }
        let mut current = self.root.clone();
        for part in relative.components() {
            canonical_component(&mut current, part)?;
            if !current.starts_with(&self.root) {
                return Err(FileError::Path);
            }
        }
        if current == self.root || current.starts_with(self.root.join(prefix)) {
            return Err(FileError::Path);
        }
        Ok(current)
    }

    /// Normalize existing symlinks and reject traversal outside the mount.
    /// A missing suffix is interpreted through its nearest existing ancestor.
    pub fn resolve(&self, value: &str) -> Result<PathBuf> {
        let raw = value.trim().replace('\\', "/");
        if raw.is_empty() || raw.contains('\0') {
            return Err(FileError::Path);
        }
        let path = Path::new(&raw);
        let relative = path
            .strip_prefix(&self.root)
            .unwrap_or_else(|_| Path::new(raw.trim_start_matches('/')));
        self.resolve_relative(relative)
    }
    pub fn existing_file(&self, value: &str) -> Result<PathBuf> {
        let path = self.resolve(value)?;
        let metadata = fs::metadata(&path).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                FileError::Missing
            } else {
                FileError::Io
            }
        })?;
        if !metadata.is_file() {
            return Err(FileError::NotFile);
        }
        Ok(path)
    }
    pub fn destination(&self, value: &str, overwrite: bool) -> Result<PathBuf> {
        let path = self.resolve(value)?;
        match fs::symlink_metadata(&path) {
            Ok(m) if !m.is_file() => Err(FileError::NotFile),
            Ok(_) if !overwrite => Err(FileError::Exists),
            Ok(_) => Ok(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(path),
            Err(_) => Err(FileError::Io),
        }
    }
    pub fn relative(&self, path: &Path) -> Result<String> {
        path.strip_prefix(&self.root)
            .ok()
            .and_then(Path::to_str)
            .map(str::to_owned)
            .ok_or(FileError::Path)
    }
    pub fn info(&self, path: &Path) -> Result<Value> {
        let path = self.resolve(&self.relative(path)?)?;
        let meta = fs::metadata(&path).map_err(|_| FileError::Io)?;
        if !meta.is_file() {
            return Err(FileError::NotFile);
        }
        let modified = meta
            .modified()
            .map_err(|_| FileError::Io)?
            .duration_since(UNIX_EPOCH)
            .map_err(|_| FileError::Io)?
            .as_nanos();
        let modified = u64::try_from(modified).map_err(|_| FileError::Io)?;
        Ok(json!({
            "path":self.relative(&path)?,
            "name":path.file_name().and_then(|n|n.to_str()).ok_or(FileError::Path)?,
            "type":"file","size_bytes":meta.len(),"modified_at_ns":modified,
            "mime_type":mime_guess::from_path(&path).first_raw().unwrap_or("")
        }))
    }
    fn publication_parent(target: &Path) -> Result<&Path> {
        let parent = target.parent().ok_or(FileError::Path)?;
        fs::create_dir_all(parent).map_err(|_| FileError::Io)?;
        if parent.canonicalize().map_err(|_| FileError::Io)? != parent {
            return Err(FileError::Path);
        }
        Ok(parent)
    }

    fn stage_publication(
        parent: &Path,
        source: impl Read,
        limit: u64,
    ) -> Result<tempfile::NamedTempFile> {
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| FileError::Io)?;
        let copied = io::copy(&mut source.take(limit.saturating_add(1)), &mut temp)
            .map_err(|_| FileError::Io)?;
        if copied > limit {
            return Err(FileError::Limit);
        }
        temp.flush().map_err(|_| FileError::Io)?;
        temp.as_file().sync_all().map_err(|_| FileError::Io)?;
        Ok(temp)
    }

    fn persist_publication(
        temp: tempfile::NamedTempFile,
        target: &Path,
        overwrite: bool,
    ) -> Result<()> {
        if overwrite {
            temp.persist(target).map_err(|_| FileError::Io)?;
        } else {
            temp.persist_noclobber(target).map_err(|error| {
                if error.error.kind() == io::ErrorKind::AlreadyExists {
                    FileError::Exists
                } else {
                    FileError::Io
                }
            })?;
        }
        Ok(())
    }

    pub fn publish(
        &self,
        value: &str,
        source: impl Read,
        overwrite: bool,
        limit: u64,
    ) -> Result<Value> {
        let target = self.destination(value, overwrite)?;
        let parent = Self::publication_parent(&target)?;
        let temp = Self::stage_publication(parent, source, limit)?;
        // Recheck resolved target after creating the temporary file.
        if self.destination(value, overwrite)? != target {
            return Err(FileError::Path);
        }
        Self::persist_publication(temp, &target, overwrite)?;
        self.info(&target)
    }
    pub fn copy_completed(&self, source: &Path, value: &str, overwrite: bool) -> Result<Value> {
        let meta = fs::symlink_metadata(source).map_err(|_| FileError::Missing)?;
        if !meta.is_file() {
            return Err(FileError::NotFile);
        }
        let file = File::open(source).map_err(|_| FileError::Io)?;
        self.publish(value, file, overwrite, meta.len())
    }
    pub fn move_completed(
        &self,
        source: &str,
        destination: &str,
        overwrite: bool,
    ) -> Result<Value> {
        let src = self.existing_file(source)?;
        let dst = self.destination(destination, overwrite)?;
        if src == dst {
            return self.info(&src);
        }
        let result = self.copy_completed(&src, destination, overwrite)?;
        fs::remove_file(src).map_err(|_| FileError::Io)?;
        Ok(result)
    }
}
fn cleaned_download_name(value: &str) -> String {
    let name = value.rsplit(['/', '\\']).next().unwrap_or("");
    name.chars()
        .map(|ch| {
            if ch.is_control() || "<>:\"/\\|?*".contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .collect()
}

fn limited_download_name(value: &str) -> String {
    let value = value.trim_matches([' ', '.']);
    let mut end = value.len().min(200);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    if end == 0 {
        "download".into()
    } else {
        value[..end].into()
    }
}

pub fn download_filename(value: &str) -> String {
    limited_download_name(&cleaned_download_name(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temporary_workspace() -> (tempfile::TempDir, Workspace, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace");
        fs::create_dir(&root).unwrap();
        let store = Workspace::new(&root).unwrap();
        (dir, store, root)
    }

    #[test]
    fn paths_and_atomic_publication() {
        let (dir, store, root) = temporary_workspace();
        let outside = dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
        assert!(store.resolve("escape/x").is_err());
        assert!(store.resolve("../outside/x").is_err());
        assert!(store.resolve("/").is_err());
        assert_eq!(
            store.resolve("/projects/x").unwrap(),
            root.join("projects/x")
        );
        let target = root.join("projects/x");
        assert_eq!(store.resolve(target.to_str().unwrap()).unwrap(), target);
    }

    #[test]
    fn atomic_publication_preserves_contents_on_collision_and_size_limit() {
        let (_dir, store, root) = temporary_workspace();
        let target = root.join("projects/x");
        let info = store.publish("projects/x", &b"one"[..], false, 20).unwrap();
        assert_eq!(info["size_bytes"], 3);
        assert!(matches!(
            store.publish("projects/x", &b"two"[..], false, 20),
            Err(FileError::Exists)
        ));
        assert_eq!(fs::read(&target).unwrap(), b"one");
        assert!(matches!(
            store.publish("projects/x", &b"two"[..], true, 2),
            Err(FileError::Limit)
        ));
        assert_eq!(fs::read(&target).unwrap(), b"one");
        store.publish("projects/x", &b"two"[..], true, 20).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"two");
    }
    #[test]
    fn filenames() {
        assert_eq!(download_filename("../../bad:name?.txt"), "bad_name_.txt");
        assert_eq!(download_filename(" ... "), "download");
        assert!(download_filename(&"ю".repeat(150)).len() <= 200);
    }
}
