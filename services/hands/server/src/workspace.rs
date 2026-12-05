//! V1 shared-mount path rules and bounded file operations.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cap_std::{
    ambient_authority,
    fs::{Dir, File, Metadata, MetadataExt, OpenOptions, OpenOptionsExt},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::os::fd::AsRawFd;
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FileError {
    #[error("{0}")]
    Invalid(String),
    #[error("workspace filesystem operation failed: {0}")]
    Io(io::ErrorKind),
}
impl From<io::Error> for FileError {
    fn from(error: io::Error) -> Self {
        match error.raw_os_error() {
            Some(libc::EXDEV | libc::ELOOP) => {
                Self::Invalid("path escapes server mount or contains a changed symlink".into())
            }
            _ => Self::Io(error.kind()),
        }
    }
}
pub type Result<T> = std::result::Result<T, FileError>;
fn invalid(message: impl Into<String>) -> FileError {
    FileError::Invalid(message.into())
}

#[derive(Clone, Debug)]
pub struct Workspace {
    root: PathBuf,
    directory: Arc<Dir>,
    writes: Arc<Mutex<()>>,
}
impl Workspace {
    pub fn new(root: &Path) -> Result<Self> {
        if !root.is_absolute() {
            return Err(invalid("SERVER_MOUNT_PATH must be absolute"));
        }
        fs::create_dir_all(root)?;
        let root = root.canonicalize()?;
        if root == Path::new("/") || !root.is_dir() {
            return Err(invalid("invalid server mount root"));
        }
        let directory = Arc::new(Dir::open_ambient_dir(&root, ambient_authority())?);
        Ok(Self {
            root,
            directory,
            writes: Arc::new(Mutex::new(())),
        })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    fn write_guard(&self) -> Result<MutexGuard<'_, ()>> {
        self.writes
            .lock()
            .map_err(|_| invalid("workspace write lock unavailable"))
    }
    pub fn resolve(&self, value: &str, allow_root: bool) -> Result<PathBuf> {
        let path = resolve_under(&self.root, value, allow_root)?;
        self.relative_path(&path)?;
        Ok(path)
    }
    pub fn project_path(&self, id: &str) -> Result<PathBuf> {
        let id = project_identifier(id)?;
        let projects = self.resolve("projects", false)?;
        resolve_under(&projects, id, false)
    }
    pub fn relative(&self, path: &Path) -> Result<String> {
        let relative = path
            .strip_prefix(&self.root)
            .map_err(|_| invalid("path escapes workspace root"))?;
        if relative.as_os_str().is_empty() {
            return Ok(".".into());
        }
        relative
            .to_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid("invalid UTF-8 path"))
    }
    fn relative_path<'a>(&self, target: &'a Path) -> Result<&'a Path> {
        let path = target
            .strip_prefix(&self.root)
            .map_err(|_| invalid("path escapes workspace root"))?;
        if protected_path(path) {
            return Err(invalid("private Server storage is not a Files API path"));
        }
        Ok(if path.as_os_str().is_empty() {
            Path::new(".")
        } else {
            path
        })
    }
    fn metadata(&self, target: &Path) -> Result<Metadata> {
        Ok(self.directory.metadata(self.relative_path(target)?)?)
    }
    fn exists(&self, target: &Path) -> Result<bool> {
        match self.directory.symlink_metadata(self.relative_path(target)?) {
            Ok(_) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
    fn open_regular(&self, target: &Path, options: &mut OpenOptions) -> Result<File> {
        // Nonblocking prevents a concurrent FIFO replacement from hanging
        // a worker; no final symlink is followed after path resolution.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        let file = self
            .directory
            .open_with(self.relative_path(target)?, options)?;
        if !file.metadata()?.is_file() {
            return Err(invalid("not a regular file"));
        }
        Ok(file)
    }
    fn entry(&self, target: &Path) -> Result<Value> {
        let stat = self.metadata(target)?;
        let dir = stat.is_dir();
        let name = target
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| invalid("invalid UTF-8 filename"))?;
        let modified = i128::from(stat.mtime()) * 1_000_000_000 + i128::from(stat.mtime_nsec());
        let modified = i64::try_from(modified).map_err(|_| invalid("invalid modification time"))?;
        let mut result = json!({
            "path": self.relative(target)?,
            "name": name, "type": if dir {"directory"} else {"file"},
            "size_bytes": if dir {0} else {stat.len()}, "modified_at_ns": modified
        });
        if !dir {
            result["mime_type"] = json!(mime_guess::from_path(target).first_raw().unwrap_or(""));
        }
        Ok(result)
    }
    pub fn status(&self) -> Result<Value> {
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: valid open root descriptor and writable result storage.
        if unsafe { libc::fstatvfs(self.directory.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error().into());
        }
        // SAFETY: successful statvfs initializes the output.
        let stat = unsafe { stat.assume_init() };
        Ok(json!({
            "root": self.root, "free_bytes": stat.f_bavail * stat.f_frsize,
            "used_bytes": (stat.f_blocks - stat.f_bfree) * stat.f_frsize,
            "total_bytes": stat.f_blocks * stat.f_frsize
        }))
    }
    pub fn list(&self, path: &str, offset: usize, limit: usize) -> Result<Value> {
        if !(1..=1000).contains(&limit) {
            return Err(invalid("limit must be between 1 and 1000"));
        }
        let directory = self.resolve(path, true)?;
        if !self.metadata(&directory)?.is_dir() {
            return Err(invalid("directory not found"));
        }
        let mut entries = Vec::new();
        for item in self.directory.read_dir(self.relative_path(&directory)?)? {
            let item = item?;
            let kind = item.file_type()?;
            let target = directory.join(item.file_name());
            if !kind.is_symlink() && self.relative_path(&target).is_ok() {
                entries.push((
                    !kind.is_dir(),
                    item.file_name().to_string_lossy().to_lowercase(),
                    target,
                ));
            }
        }
        entries.sort();
        let total = entries.len();
        let selected = entries
            .iter()
            .skip(offset)
            .take(limit)
            .map(|(_, _, path)| self.entry(path))
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({
            "path": self.relative(&directory)?, "entries": selected,
            "count": selected.len(), "total": total, "offset": offset, "limit": limit,
            "truncated": offset.saturating_add(selected.len()) < total
        }))
    }
    pub fn info(&self, path: &str) -> Result<Value> {
        self.entry(&self.resolve(path, false)?)
    }
    fn existing_file(&self, path: &str) -> Result<PathBuf> {
        let target = self.resolve(path, false)?;
        if !self.metadata(&target)?.is_file() {
            return Err(invalid("file not found"));
        }
        Ok(target)
    }
    pub fn read(&self, path: &str, offset: u64, length: usize) -> Result<Value> {
        if !(1..=16 * 1024 * 1024).contains(&length) {
            return Err(invalid("length must be between 1 and 16777216"));
        }
        let target = self.existing_file(path)?;
        let mut file = self.open_regular(&target, OpenOptions::new().read(true))?;
        let size = file.metadata()?.len();
        if offset > size {
            return Err(invalid("offset exceeds file size"));
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut data = Vec::new();
        file.take(length as u64).read_to_end(&mut data)?;
        let next = offset + data.len() as u64;
        Ok(json!({
            "path": self.relative(&target)?, "offset": offset, "bytes_read": data.len(),
            "next_offset": next, "size_bytes": size, "eof": next >= size,
            "data_base64": STANDARD.encode(data)
        }))
    }
    pub fn hash(&self, path: &str) -> Result<Value> {
        let target = self.existing_file(path)?;
        let mut file = self.open_regular(&target, OpenOptions::new().read(true))?;
        let mut digest = Sha256::new();
        io::copy(&mut file, &mut digest)?;
        Ok(json!({"path": self.relative(&target)?, "sha256": format!("{:x}", digest.finalize())}))
    }
    fn prepare_parent(&self, target: &Path, create: bool) -> Result<Dir> {
        let parent = target.parent().ok_or_else(|| invalid("invalid parent"))?;
        let relative = self.relative_path(parent)?;
        if create {
            self.directory.create_dir_all(relative)?;
        }
        Ok(self.directory.open_dir(relative)?)
    }
    pub fn write_text(
        &self,
        path: &str,
        content: &str,
        overwrite: bool,
        create_parents: bool,
    ) -> Result<Value> {
        let _guard = self.write_guard()?;
        let target = self.resolve(path, false)?;
        self.prepare_parent(&target, create_parents)?;
        let mut file = self.open_regular(
            &target,
            OpenOptions::new()
                .write(true)
                .create(overwrite)
                .create_new(!overwrite),
        )?;
        file.set_len(0)?;
        file.write_all(content.as_bytes())?;
        self.entry(&target)
    }
    pub fn write_chunk(
        &self,
        path: &str,
        data_base64: &str,
        offset: u64,
        truncate: bool,
        create_parents: bool,
        max_bytes: u64,
    ) -> Result<Value> {
        let data = STANDARD
            .decode(data_base64)
            .map_err(|_| invalid("data_base64 is not valid base64"))?;
        let _guard = self.write_guard()?;
        let target = self.resolve(path, false)?;
        self.prepare_parent(&target, create_parents)?;
        if truncate && offset != 0 {
            return Err(invalid("truncate=true requires offset=0"));
        }
        let current = match self.metadata(&target) {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => return Err(invalid("destination is not a regular file")),
            Err(FileError::Io(io::ErrorKind::NotFound)) => 0,
            Err(e) => return Err(e),
        };
        let expected = if truncate { 0 } else { current };
        if offset != expected {
            return Err(invalid(format!(
                "offset mismatch: expected {expected}, received {offset}"
            )));
        }
        let next = expected
            .checked_add(data.len() as u64)
            .filter(|n| *n <= max_bytes)
            .ok_or_else(|| invalid("file exceeds configured size limit"))?;
        let mut file = self.open_regular(
            &target,
            OpenOptions::new()
                .write(true)
                .create(true)
                .append(!truncate),
        )?;
        if file.metadata()?.len() != current {
            return Err(invalid("destination size changed"));
        }
        if truncate {
            file.set_len(0)?;
        }
        file.write_all(&data)?;
        file.sync_all()?;
        Ok(
            json!({"path": self.relative(&target)?, "bytes_written": data.len(), "next_offset": next, "size_bytes": next}),
        )
    }
    pub(crate) fn stage_attachment(
        &self,
        destination: &str,
        overwrite: bool,
    ) -> Result<(PathBuf, StagedFile)> {
        let _guard = self.write_guard()?;
        let target = self.resolve(destination, false)?;
        if self.exists(&target)? && !overwrite {
            return Err(invalid("destination already exists"));
        }
        let parent = self.prepare_parent(&target, true)?;
        let name = format!(".attachment-{}.part", uuid::Uuid::new_v4().simple());
        let file = parent.open_with(
            &name,
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW),
        )?;
        Ok((target, StagedFile { parent, name, file }))
    }
    pub(crate) fn publish_attachment(
        &self,
        destination: &str,
        target: &Path,
        temporary: StagedFile,
        overwrite: bool,
    ) -> Result<Value> {
        let _guard = self.write_guard()?;
        if self.resolve(destination, false)? != target {
            return Err(invalid("attachment destination changed"));
        }
        let parent = self.prepare_parent(target, false)?;
        if !same_inode(&parent.dir_metadata()?, &temporary.parent.dir_metadata()?)
            || !same_inode(
                &temporary.file.metadata()?,
                &temporary.parent.symlink_metadata(&temporary.name)?,
            )
        {
            return Err(invalid("attachment staging location changed"));
        }
        temporary.file.sync_all()?;
        let name = target
            .file_name()
            .ok_or_else(|| invalid("invalid destination"))?;
        rename_entry(
            &temporary.parent,
            Path::new(&temporary.name),
            &parent,
            Path::new(name),
            if overwrite { 0 } else { libc::RENAME_NOREPLACE },
        )?;
        self.entry(target)
    }
    pub fn mkdir(&self, path: &str, parents: bool) -> Result<Value> {
        let _guard = self.write_guard()?;
        let target = self.resolve(path, false)?;
        let relative = self.relative_path(&target)?;
        if parents {
            self.directory.create_dir_all(relative)?;
        } else if !self.exists(&target)? {
            self.directory.create_dir(relative)?;
        }
        if !self.metadata(&target)?.is_dir() {
            return Err(invalid("destination is not a directory"));
        }
        self.entry(&target)
    }
    fn remove(&self, target: &Path, recursive: bool) -> Result<bool> {
        let relative = self.relative_path(target)?;
        reject_protected_ancestor(relative)?;
        remove_entry(&self.directory, relative, recursive)
    }
    pub fn delete(&self, path: &str, recursive: bool) -> Result<Value> {
        let _guard = self.write_guard()?;
        let target = self.resolve(path, false)?;
        let relative = self.relative(&target)?;
        if self.remove(&target, recursive)? {
            Ok(json!({"path":relative,"deleted":true}))
        } else {
            Ok(json!({"path":relative,"already_absent":true}))
        }
    }
    fn copy_tree(
        source_dir: &Dir,
        source: &Path,
        destination_dir: &Dir,
        destination: &Path,
    ) -> Result<()> {
        let meta = source_dir.symlink_metadata(source)?;
        if meta.is_symlink() {
            return Err(invalid("recursive copy does not follow symbolic links"));
        }
        if meta.is_dir() {
            destination_dir.create_dir(destination)?;
            let source_dir = source_dir.open_dir(source)?;
            let destination_dir = destination_dir.open_dir(destination)?;
            for item in source_dir.entries()? {
                let name = item?.file_name();
                Self::copy_tree(
                    &source_dir,
                    Path::new(&name),
                    &destination_dir,
                    Path::new(&name),
                )?;
            }
            destination_dir.set_permissions(".", meta.permissions())?;
            preserve_times(&destination_dir.open(".")?.into_std(), &meta)?;
        } else if meta.is_file() {
            let mut input = source_dir.open_with(
                source,
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK),
            )?;
            let actual = input.metadata()?;
            if !actual.is_file() || !same_inode(&meta, &actual) {
                return Err(invalid("copy source changed"));
            }
            let mut output = destination_dir.open_with(
                destination,
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .custom_flags(libc::O_NOFOLLOW),
            )?;
            io::copy(&mut input, &mut output)?;
            output.set_permissions(meta.permissions())?;
            preserve_times(&output.into_std(), &meta)?;
        } else {
            return Err(invalid("unsupported file type"));
        }
        Ok(())
    }
    pub fn transfer(
        &self,
        source: &str,
        destination: &str,
        overwrite: bool,
        move_file: bool,
    ) -> Result<Value> {
        let _guard = self.write_guard()?;
        let source = self.resolve(source, false)?;
        let target = self.resolve(destination, false)?;
        reject_protected_ancestor(self.relative_path(&source)?)?;
        reject_protected_ancestor(self.relative_path(&target)?)?;
        if !self.exists(&source)? {
            return Err(invalid("source not found"));
        }
        if source == target || target.starts_with(&source) || source.starts_with(&target) {
            return Err(invalid("source and destination overlap"));
        }
        if self.exists(&target)? && !overwrite {
            return Err(invalid("destination already exists"));
        }
        let parent = self.prepare_parent(&target, true)?;
        let source_parent = self.prepare_parent(&source, false)?;
        let source_name = Path::new(
            source
                .file_name()
                .ok_or_else(|| invalid("invalid source"))?,
        );
        let target_name = Path::new(
            target
                .file_name()
                .ok_or_else(|| invalid("invalid destination"))?,
        );
        if move_file && !self.exists(&target)? {
            match rename_entry(
                &source_parent,
                source_name,
                &parent,
                target_name,
                libc::RENAME_NOREPLACE,
            ) {
                Ok(()) => return self.entry(&target),
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let staging = StagedDirectory::new(parent.try_clone()?)?;
        let stage_dir = staging.parent.open_dir(&staging.name)?;
        Self::copy_tree(&source_parent, source_name, &stage_dir, Path::new("entry"))?;
        let current_parent = self.prepare_parent(&target, false)?;
        if self.resolve(&self.relative(&target)?, false)? != target
            || !same_inode(&current_parent.dir_metadata()?, &parent.dir_metadata()?)
        {
            return Err(invalid("destination changed"));
        }
        // No-clobber publication is atomic; on overwrite exchange leaves the
        // previous destination inside the owned staging directory for cleanup.
        match rename_entry(
            &stage_dir,
            Path::new("entry"),
            &parent,
            target_name,
            libc::RENAME_NOREPLACE,
        ) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && overwrite => {
                rename_entry(
                    &stage_dir,
                    Path::new("entry"),
                    &parent,
                    target_name,
                    libc::RENAME_EXCHANGE,
                )?;
            }
            Err(e) => return Err(e.into()),
        }
        if move_file {
            remove_entry(&source_parent, source_name, true)?;
        }
        self.entry(&target)
    }
}

// These operations accept single-component names and pinned parent
// descriptors; the kernel performs no path traversal outside those handles.
fn rename_entry(
    from: &Dir,
    source: &Path,
    to: &Dir,
    destination: &Path,
    flags: u32,
) -> io::Result<()> {
    if source.components().count() != 1 || destination.components().count() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid rename entry",
        ));
    }
    let source = std::ffi::CString::new(source.as_os_str().as_bytes())?;
    let destination = std::ffi::CString::new(destination.as_os_str().as_bytes())?;
    // SAFETY: NUL-terminated names and live directory file descriptors.
    if unsafe {
        libc::renameat2(
            from.as_raw_fd(),
            source.as_ptr(),
            to.as_raw_fd(),
            destination.as_ptr(),
            flags,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn same_inode(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}
fn preserve_times(file: &std::fs::File, meta: &Metadata) -> io::Result<()> {
    let times = [
        libc::timespec {
            tv_sec: meta.atime(),
            tv_nsec: meta.atime_nsec(),
        },
        libc::timespec {
            tv_sec: meta.mtime(),
            tv_nsec: meta.mtime_nsec(),
        },
    ];
    // SAFETY: live descriptor and initialized two-element timespec array.
    if unsafe { libc::futimens(file.as_raw_fd(), times.as_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn remove_entry(dir: &Dir, path: &Path, recursive: bool) -> Result<bool> {
    match dir.symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
        Ok(meta) => {
            if meta.is_dir() {
                if recursive {
                    dir.remove_dir_all(path)?;
                } else {
                    dir.remove_dir(path)?;
                }
            } else {
                dir.remove_file(path)?;
            }
            Ok(true)
        }
    }
}
pub(crate) struct StagedFile {
    parent: Dir,
    name: String,
    file: File,
}
impl Write for StagedFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = self.parent.remove_file(&self.name);
    }
}
struct StagedDirectory {
    parent: Dir,
    name: String,
}
impl StagedDirectory {
    fn new(parent: Dir) -> Result<Self> {
        let name = format!(".transfer-{}", uuid::Uuid::new_v4().simple());
        parent.create_dir(&name)?;
        Ok(Self { parent, name })
    }
}
impl Drop for StagedDirectory {
    fn drop(&mut self) {
        let _ = self.parent.remove_dir_all(&self.name);
    }
}

pub fn project_identifier(id: &str) -> Result<&str> {
    let id = id.trim();
    if id.is_empty()
        || id.len() > 128
        || !id.as_bytes()[0].is_ascii_alphanumeric()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(invalid(
            "workspace_id must start with an alphanumeric character and contain only letters, digits, dot, underscore or hyphen",
        ));
    }
    Ok(id)
}

// Server's terminal has a supplementary cache traversal group; ordinary
// Files requests must not accidentally enumerate or transfer private state.
// This is an API path rule, not a sandbox for authorized shell commands.
fn protected_path(relative: &Path) -> bool {
    relative.starts_with(".state") || relative.starts_with("caches/server")
}

fn reject_protected_ancestor(relative: &Path) -> Result<()> {
    if relative == Path::new("caches") {
        return Err(invalid("operation includes private Server storage"));
    }
    Ok(())
}

fn resolve_under(root: &Path, value: &str, allow_root: bool) -> Result<PathBuf> {
    let raw = value.trim().replace('\\', "/");
    if (raw.is_empty() && !allow_root) || raw.contains('\0') {
        return Err(invalid("path is required"));
    }
    let path = Path::new(&raw);
    let relative = path
        .strip_prefix(root)
        .unwrap_or_else(|_| Path::new(raw.trim_start_matches('/')));
    let prefix = root
        .strip_prefix("/")
        .map_err(|_| invalid("invalid server mount"))?;
    if relative.starts_with(prefix) {
        return Err(invalid(
            "repeated server mount prefix; use a mount-relative path",
        ));
    }
    let mut current = root.to_path_buf();
    for component in relative.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => {
                current.push(name);
                match fs::symlink_metadata(&current) {
                    Ok(_) => current = current.canonicalize()?,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Component::ParentDir if current != root => {
                current.pop();
            }
            _ => return Err(invalid("path escapes server mount")),
        }
        if !current.starts_with(root) {
            return Err(invalid("path escapes server mount"));
        }
    }
    if current.starts_with(root.join(prefix)) {
        return Err(invalid(
            "repeated server mount prefix; use a mount-relative path",
        ));
    }
    if current == root && !allow_root {
        return Err(invalid("operation on server mount root is not allowed"));
    }
    Ok(current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn fixture() -> (tempfile::TempDir, Workspace) {
        let temp = tempfile::tempdir().unwrap();
        let workspace = Workspace::new(&temp.path().join("workspace")).unwrap();
        (temp, workspace)
    }
    #[test]
    fn pinned_attachment_rejects_replaced_parent_and_preserves_outside() {
        let (temp, w) = fixture();
        w.mkdir("folder", true).unwrap();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), b"outside").unwrap();
        let (target, mut stage) = w.stage_attachment("folder/file", true).unwrap();
        stage.write_all(b"replacement").unwrap();
        fs::rename(w.root().join("folder"), w.root().join("original")).unwrap();
        symlink(&outside, w.root().join("folder")).unwrap();
        assert!(
            w.publish_attachment("folder/file", &target, stage, true)
                .is_err()
        );
        assert_eq!(fs::read(outside.join("file")).unwrap(), b"outside");
        assert_eq!(fs::read_dir(w.root().join("original")).unwrap().count(), 0);
    }
    #[test]
    fn concurrent_symlink_swap_never_reads_or_overwrites_outside() {
        let (temp, w) = fixture();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("data"), b"secret").unwrap();
        w.write_text("folder/data", "inside", true, true).unwrap();
        let root = w.root().to_path_buf();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let running = stop.clone();
        let worker = std::thread::spawn(move || {
            while !running.load(std::sync::atomic::Ordering::Relaxed) {
                if fs::rename(root.join("folder"), root.join("parked")).is_ok() {
                    if symlink(&outside, root.join("folder")).is_ok() {
                        std::thread::yield_now();
                        let _ = fs::remove_file(root.join("folder"));
                    }
                    let _ = fs::rename(root.join("parked"), root.join("folder"));
                }
            }
        });
        let mut leaked = false;
        for _ in 0..400 {
            if let Ok(value) = w.read("folder/data", 0, 100)
                && value["data_base64"] == STANDARD.encode(b"secret")
            {
                leaked = true;
                break;
            }
            let _ = w.write_text("folder/data", "inside", true, false);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        worker.join().unwrap();
        assert!(!leaked);
        assert_eq!(
            fs::read(temp.path().join("outside/data")).unwrap(),
            b"secret"
        );
    }
    #[test]
    fn overwrite_copy_preserves_mode_and_mtime() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp, w) = fixture();
        w.write_text("source", "new", true, true).unwrap();
        w.write_text("destination", "old", true, true).unwrap();
        fs::set_permissions(w.root().join("source"), fs::Permissions::from_mode(0o751)).unwrap();
        let before = w.info("source").unwrap();
        let after = w.transfer("source", "destination", true, false).unwrap();
        assert_eq!(after["modified_at_ns"], before["modified_at_ns"]);
        assert_eq!(
            fs::metadata(w.root().join("destination"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o751
        );
        assert_eq!(fs::read(w.root().join("destination")).unwrap(), b"new");
        assert_eq!(fs::read_dir(w.root()).unwrap().count(), 2);
    }
    #[test]
    fn mount_forms_and_paths() {
        let (temp, workspace) = fixture();
        let path = "projects/example/file.txt";
        let absolute = workspace.root().join(path);
        workspace
            .write_text(absolute.to_str().unwrap(), "abc", false, true)
            .unwrap();
        for value in [
            path.to_string(),
            format!("/{path}"),
            format!("./{path}"),
            absolute.display().to_string(),
        ] {
            assert_eq!(workspace.resolve(&value, false).unwrap(), absolute);
            assert_eq!(workspace.info(&value).unwrap()["path"], path);
        }
        assert_eq!(
            workspace
                .list(workspace.root().to_str().unwrap(), 0, 200)
                .unwrap()["path"],
            "."
        );
        let prefix = workspace.root().strip_prefix("/").unwrap();
        for value in [prefix.join(path), workspace.root().join(prefix).join(path)] {
            assert!(workspace.mkdir(value.to_str().unwrap(), true).is_err());
        }
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, workspace.root().join("escape")).unwrap();
        assert!(
            workspace
                .write_text("escape/file", "no", true, true)
                .is_err()
        );
        assert!(
            workspace
                .write_text("../outside/file", "no", true, true)
                .is_err()
        );
        assert!(!outside.join("file").exists());
        for id in ["../escape", ".", "..", "nested/name", "/absolute"] {
            assert!(workspace.project_path(id).is_err());
        }
        assert_eq!(
            workspace.project_path("example").unwrap(),
            workspace.root().join("projects/example")
        );
        assert!(workspace.delete("/", true).is_err());
    }
    #[test]
    fn chunk_boundaries_and_digest() {
        let (_temp, w) = fixture();
        assert_eq!(
            w.write_chunk("data.bin", "YWJj", 0, false, true, 6)
                .unwrap()["next_offset"],
            3
        );
        assert!(
            w.write_chunk("data.bin", "ZA==", 1, false, true, 6)
                .is_err()
        );
        assert!(
            w.write_chunk("data.bin", "ZGVmZw==", 3, false, true, 6)
                .is_err()
        );
        assert!(
            w.write_chunk("data.bin", "not base64", 3, false, true, 6)
                .is_err()
        );
        assert_eq!(
            w.write_chunk("data.bin", "ZGVm", 3, false, true, 6)
                .unwrap()["size_bytes"],
            6
        );
        assert_eq!(
            w.read("data.bin", 2, 3).unwrap(),
            json!({
                "path":"data.bin", "offset":2, "bytes_read":3, "next_offset":5,
                "size_bytes":6, "eof":false, "data_base64":"Y2Rl"
            })
        );
        assert!(w.read("data.bin", 7, 1).is_err());
        assert!(w.read("data.bin", 0, 0).is_err());
        assert_eq!(
            w.hash("data.bin").unwrap()["sha256"],
            format!("{:x}", Sha256::digest(b"abcdef"))
        );
        assert!(w.write_chunk("data.bin", "YQ==", 1, true, true, 6).is_err());
        assert_eq!(
            w.write_chunk("data.bin", "eA==", 0, true, true, 6).unwrap()["size_bytes"],
            1
        );
        assert_eq!(fs::read(w.root().join("data.bin")).unwrap(), b"x");
    }
    #[test]
    fn list_copy_move_delete_and_failed_copy() {
        let (temp, w) = fixture();
        w.mkdir("folder", true).unwrap();
        w.write_text("folder/a.txt", "a", false, false).unwrap();
        w.write_text("b.txt", "b", false, true).unwrap();
        let list = w.list("", 0, 1).unwrap();
        assert_eq!(list["entries"][0]["name"], "folder");
        assert_eq!(list["total"], 2);
        assert_eq!(list["truncated"], true);
        assert!(w.write_text("b.txt", "overwrite", false, true).is_err());
        w.transfer("folder", "copy", false, false).unwrap();
        assert_eq!(fs::read(w.root().join("copy/a.txt")).unwrap(), b"a");
        w.transfer("copy", "moved", false, true).unwrap();
        assert!(!w.root().join("copy").exists());
        assert!(w.transfer("folder", "folder/child", true, false).is_err());
        assert!(w.delete("folder", false).is_err());
        symlink(temp.path(), w.root().join("folder/escape")).unwrap();
        assert!(w.transfer("folder", "moved", true, false).is_err());
        assert_eq!(fs::read(w.root().join("moved/a.txt")).unwrap(), b"a");
        assert_eq!(w.delete("folder", true).unwrap()["deleted"], true);
        assert_eq!(w.delete("folder", true).unwrap()["already_absent"], true);
        assert!(temp.path().exists());
    }
    #[test]
    fn concurrent_chunk_admission_is_atomic() {
        let (_temp, w) = fixture();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let w = w.clone();
                std::thread::spawn(move || {
                    w.write_chunk("data.bin", "YQ==", 0, false, true, 1024)
                        .is_ok()
                })
            })
            .collect();
        let count = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|v| *v)
            .count();
        assert_eq!(count, 1);
        assert_eq!(fs::read(w.root().join("data.bin")).unwrap(), b"a");
    }
}
