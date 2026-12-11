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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FileWriteMode {
    Replace,
    CreateNew,
}

#[derive(Clone, Copy)]
pub struct FileWriteOptions {
    pub mode: FileWriteMode,
    pub create_parents: bool,
}

impl FileWriteOptions {
    pub const fn replace(create_parents: bool) -> Self {
        Self {
            mode: FileWriteMode::Replace,
            create_parents,
        }
    }

    pub const fn create_new(create_parents: bool) -> Self {
        Self {
            mode: FileWriteMode::CreateNew,
            create_parents,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ChunkDisposition {
    Append,
    Truncate,
}

impl From<bool> for ChunkDisposition {
    fn from(truncate: bool) -> Self {
        if truncate {
            Self::Truncate
        } else {
            Self::Append
        }
    }
}

#[derive(Clone, Copy)]
pub struct ChunkWrite<'a> {
    pub path: &'a str,
    pub data_base64: &'a str,
    pub offset: u64,
    pub disposition: ChunkDisposition,
    pub create_parents: bool,
    pub max_bytes: u64,
}

impl<'a> ChunkWrite<'a> {
    pub const fn append(
        path: &'a str,
        data_base64: &'a str,
        offset: u64,
        create_parents: bool,
        max_bytes: u64,
    ) -> Self {
        Self {
            path,
            data_base64,
            offset,
            disposition: ChunkDisposition::Append,
            create_parents,
            max_bytes,
        }
    }

    pub const fn truncate(
        path: &'a str,
        data_base64: &'a str,
        offset: u64,
        create_parents: bool,
        max_bytes: u64,
    ) -> Self {
        Self {
            path,
            data_base64,
            offset,
            disposition: ChunkDisposition::Truncate,
            create_parents,
            max_bytes,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    Copy,
    Move,
}

#[derive(Clone, Copy)]
pub struct TransferOptions {
    pub overwrite: bool,
    pub kind: TransferKind,
}

impl TransferOptions {
    pub const fn copy(overwrite: bool) -> Self {
        Self {
            overwrite,
            kind: TransferKind::Copy,
        }
    }

    pub const fn relocate(overwrite: bool) -> Self {
        Self {
            overwrite,
            kind: TransferKind::Move,
        }
    }
}

struct TransferPlan {
    target: PathBuf,
    source_parent: Dir,
    destination_parent: Dir,
    source_name: PathBuf,
    destination_name: PathBuf,
    options: TransferOptions,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct ListedEntry {
    file_rank: bool,
    normalized_name: String,
    path: PathBuf,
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
    fn sorted_entries(&self, directory: &Path) -> Result<Vec<ListedEntry>> {
        let mut entries = Vec::new();
        for item in self.directory.read_dir(self.relative_path(directory)?)? {
            let item = item?;
            let kind = item.file_type()?;
            let target = directory.join(item.file_name());
            if !kind.is_symlink() && self.relative_path(&target).is_ok() {
                entries.push(ListedEntry {
                    file_rank: !kind.is_dir(),
                    normalized_name: item.file_name().to_string_lossy().to_lowercase(),
                    path: target,
                });
            }
        }
        entries.sort();
        Ok(entries)
    }

    fn list_page(
        &self,
        directory: &Path,
        entries: &[ListedEntry],
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        let total = entries.len();
        let selected = entries
            .iter()
            .skip(offset)
            .take(limit)
            .map(|entry| self.entry(&entry.path))
            .collect::<Result<Vec<_>>>()?;
        Ok(json!({
            "path":self.relative(directory)?,"entries":selected,
            "count":selected.len(),"total":total,"offset":offset,"limit":limit,
            "truncated":offset.saturating_add(selected.len()) < total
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
        let entries = self.sorted_entries(&directory)?;
        self.list_page(&directory, &entries, offset, limit)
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
        options: FileWriteOptions,
    ) -> Result<Value> {
        let _guard = self.write_guard()?;
        let target = self.resolve(path, false)?;
        self.prepare_parent(&target, options.create_parents)?;
        let overwrite = options.mode == FileWriteMode::Replace;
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
    fn existing_chunk_size(&self, target: &Path) -> Result<u64> {
        match self.metadata(target) {
            Ok(meta) if meta.is_file() => Ok(meta.len()),
            Ok(_) => Err(invalid("destination is not a regular file")),
            Err(FileError::Io(io::ErrorKind::NotFound)) => Ok(0),
            Err(error) => Err(error),
        }
    }

    fn checked_chunk_end(request: &ChunkWrite<'_>, current: u64, length: usize) -> Result<u64> {
        let expected = if request.disposition == ChunkDisposition::Truncate {
            0
        } else {
            current
        };
        if request.offset != expected {
            return Err(invalid(format!(
                "offset mismatch: expected {expected}, received {}",
                request.offset
            )));
        }
        expected
            .checked_add(length as u64)
            .filter(|size| *size <= request.max_bytes)
            .ok_or_else(|| invalid("file exceeds configured size limit"))
    }

    fn chunk_bounds(
        &self,
        target: &Path,
        request: &ChunkWrite<'_>,
        data_len: usize,
    ) -> Result<(u64, u64)> {
        if request.disposition == ChunkDisposition::Truncate && request.offset != 0 {
            return Err(invalid("truncate=true requires offset=0"));
        }
        let current = self.existing_chunk_size(target)?;
        let next = Self::checked_chunk_end(request, current, data_len)?;
        Ok((current, next))
    }

    fn append_chunk(
        &self,
        target: &Path,
        request: &ChunkWrite<'_>,
        data: &[u8],
        current: u64,
    ) -> Result<()> {
        let truncate = request.disposition == ChunkDisposition::Truncate;
        let mut file = self.open_regular(
            target,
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
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    }

    pub fn write_chunk(&self, request: ChunkWrite<'_>) -> Result<Value> {
        let data = STANDARD
            .decode(request.data_base64)
            .map_err(|_| invalid("data_base64 is not valid base64"))?;
        let _guard = self.write_guard()?;
        let target = self.resolve(request.path, false)?;
        self.prepare_parent(&target, request.create_parents)?;
        let (current, next) = self.chunk_bounds(&target, &request, data.len())?;
        self.append_chunk(&target, &request, &data, current)?;
        Ok(json!({
            "path":self.relative(&target)?,"bytes_written":data.len(),
            "next_offset":next,"size_bytes":next
        }))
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
    fn verified_attachment_parent(&self, target: &Path, temporary: &StagedFile) -> Result<Dir> {
        let parent = self.prepare_parent(target, false)?;
        let same_parent = same_inode(&parent.dir_metadata()?, &temporary.parent.dir_metadata()?);
        let same_file = same_inode(
            &temporary.file.metadata()?,
            &temporary.parent.symlink_metadata(&temporary.name)?,
        );
        if !same_parent || !same_file {
            return Err(invalid("attachment staging location changed"));
        }
        Ok(parent)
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
        let parent = self.verified_attachment_parent(target, &temporary)?;
        temporary.file.sync_all()?;
        let name = target
            .file_name()
            .ok_or_else(|| invalid("invalid destination"))?;
        let flags = if overwrite { 0 } else { libc::RENAME_NOREPLACE };
        rename_entry(
            &temporary.parent,
            Path::new(&temporary.name),
            &parent,
            Path::new(name),
            flags,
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
    fn copy_directory(
        source_dir: &Dir,
        source: &Path,
        destination_dir: &Dir,
        destination: &Path,
        meta: &Metadata,
    ) -> Result<()> {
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
        preserve_times(&destination_dir.open(".")?.into_std(), meta)?;
        Ok(())
    }

    fn verified_source_file(source_dir: &Dir, source: &Path, meta: &Metadata) -> Result<File> {
        let input = source_dir.open_with(
            source,
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK),
        )?;
        let actual = input.metadata()?;
        if !actual.is_file() || !same_inode(meta, &actual) {
            return Err(invalid("copy source changed"));
        }
        Ok(input)
    }

    fn copy_regular_file(
        source_dir: &Dir,
        source: &Path,
        destination_dir: &Dir,
        destination: &Path,
        meta: &Metadata,
    ) -> Result<()> {
        let mut input = Self::verified_source_file(source_dir, source, meta)?;
        let mut output = destination_dir.open_with(
            destination,
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(libc::O_NOFOLLOW),
        )?;
        io::copy(&mut input, &mut output)?;
        output.set_permissions(meta.permissions())?;
        preserve_times(&output.into_std(), meta)?;
        Ok(())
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
            Self::copy_directory(source_dir, source, destination_dir, destination, &meta)
        } else if meta.is_file() {
            Self::copy_regular_file(source_dir, source, destination_dir, destination, &meta)
        } else {
            Err(invalid("unsupported file type"))
        }
    }
    fn validated_transfer_paths(
        &self,
        source: &str,
        destination: &str,
        overwrite: bool,
    ) -> Result<(PathBuf, PathBuf)> {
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
        Ok((source, target))
    }

    fn transfer_name(path: &Path, message: &'static str) -> Result<PathBuf> {
        path.file_name()
            .map(PathBuf::from)
            .ok_or_else(|| invalid(message))
    }

    fn transfer_plan(
        &self,
        source: &str,
        destination: &str,
        options: TransferOptions,
    ) -> Result<TransferPlan> {
        let (source, target) =
            self.validated_transfer_paths(source, destination, options.overwrite)?;
        let source_parent = self.prepare_parent(&source, false)?;
        let destination_parent = self.prepare_parent(&target, true)?;
        let source_name = Self::transfer_name(&source, "invalid source")?;
        let destination_name = Self::transfer_name(&target, "invalid destination")?;
        Ok(TransferPlan {
            target,
            source_parent,
            destination_parent,
            source_name,
            destination_name,
            options,
        })
    }

    fn try_direct_move(&self, plan: &TransferPlan) -> Result<bool> {
        if plan.options.kind != TransferKind::Move || self.exists(&plan.target)? {
            return Ok(false);
        }
        match rename_entry(
            &plan.source_parent,
            &plan.source_name,
            &plan.destination_parent,
            &plan.destination_name,
            libc::RENAME_NOREPLACE,
        ) {
            Ok(()) => Ok(true),
            Err(error) if error.raw_os_error() == Some(libc::EXDEV) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn stage_transfer(&self, plan: &TransferPlan) -> Result<StagedDirectory> {
        let staging = StagedDirectory::new(plan.destination_parent.try_clone()?)?;
        let stage_dir = staging.parent.open_dir(&staging.name)?;
        Self::copy_tree(
            &plan.source_parent,
            &plan.source_name,
            &stage_dir,
            Path::new("entry"),
        )?;
        Ok(staging)
    }

    fn validate_transfer_parent(&self, plan: &TransferPlan) -> Result<Dir> {
        let current_parent = self.prepare_parent(&plan.target, false)?;
        if self.resolve(&self.relative(&plan.target)?, false)? != plan.target
            || !same_inode(
                &current_parent.dir_metadata()?,
                &plan.destination_parent.dir_metadata()?,
            )
        {
            return Err(invalid("destination changed"));
        }
        Ok(current_parent)
    }

    fn exchange_existing(plan: &TransferPlan, stage_dir: &Dir, parent: &Dir) -> Result<()> {
        rename_entry(
            stage_dir,
            Path::new("entry"),
            parent,
            &plan.destination_name,
            libc::RENAME_EXCHANGE,
        )
        .map_err(Into::into)
    }

    fn atomic_transfer_publish(plan: &TransferPlan, stage_dir: &Dir, parent: &Dir) -> Result<()> {
        // Atomic no-clobber; existing destination exchanged into private staging.
        match rename_entry(
            stage_dir,
            Path::new("entry"),
            parent,
            &plan.destination_name,
            libc::RENAME_NOREPLACE,
        ) {
            Ok(()) => Ok(()),
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists && plan.options.overwrite =>
            {
                Self::exchange_existing(plan, stage_dir, parent)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn publish_transfer(&self, plan: &TransferPlan, staging: &StagedDirectory) -> Result<()> {
        let parent = self.validate_transfer_parent(plan)?;
        let stage_dir = staging.parent.open_dir(&staging.name)?;
        Self::atomic_transfer_publish(plan, &stage_dir, &parent)
    }

    fn staged_transfer(&self, plan: &TransferPlan) -> Result<()> {
        let staging = self.stage_transfer(plan)?;
        self.publish_transfer(plan, &staging)?;
        if plan.options.kind == TransferKind::Move {
            remove_entry(&plan.source_parent, &plan.source_name, true)?;
        }
        Ok(())
    }

    pub fn transfer(
        &self,
        source: &str,
        destination: &str,
        options: TransferOptions,
    ) -> Result<Value> {
        let _guard = self.write_guard()?;
        let plan = self.transfer_plan(source, destination, options)?;
        if self.try_direct_move(&plan)? {
            return self.entry(&plan.target);
        }
        self.staged_transfer(&plan)?;
        self.entry(&plan.target)
    }
}

fn entry_name(path: &Path) -> io::Result<std::ffi::CString> {
    if path.components().count() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid rename entry",
        ));
    }
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

fn rename_entry(
    from: &Dir,
    source: &Path,
    to: &Dir,
    destination: &Path,
    flags: u32,
) -> io::Result<()> {
    let source = entry_name(source)?;
    let destination = entry_name(destination)?;
    // SAFETY: NUL-terminated single-component names and pinned parent descriptors.
    let result = unsafe {
        libc::renameat2(
            from.as_raw_fd(),
            source.as_ptr(),
            to.as_raw_fd(),
            destination.as_ptr(),
            flags,
        )
    };
    if result != 0 {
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

fn mount_relative(root: &Path, raw: &str) -> Result<PathBuf> {
    let path = Path::new(raw);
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
    Ok(relative.to_path_buf())
}

fn canonicalize_existing_component(current: &mut PathBuf, name: &std::ffi::OsStr) -> Result<()> {
    current.push(name);
    match fs::symlink_metadata(&*current) {
        Ok(_) => *current = current.canonicalize()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn advance_under(root: &Path, current: &mut PathBuf, component: Component<'_>) -> Result<()> {
    match component {
        Component::CurDir => {}
        Component::Normal(name) => canonicalize_existing_component(current, name)?,
        Component::ParentDir if current.as_path() != root => {
            current.pop();
        }
        _ => return Err(invalid("path escapes server mount")),
    }
    if !current.starts_with(root) {
        return Err(invalid("path escapes server mount"));
    }
    Ok(())
}

fn walk_under(root: &Path, relative: &Path) -> Result<PathBuf> {
    let mut current = root.to_path_buf();
    for component in relative.components() {
        advance_under(root, &mut current, component)?;
    }
    Ok(current)
}

fn resolve_under(root: &Path, value: &str, allow_root: bool) -> Result<PathBuf> {
    let raw = value.trim().replace('\\', "/");
    if (raw.is_empty() && !allow_root) || raw.contains('\0') {
        return Err(invalid("path is required"));
    }
    let relative = mount_relative(root, &raw)?;
    let current = walk_under(root, &relative)?;
    let prefix = root
        .strip_prefix("/")
        .map_err(|_| invalid("invalid server mount"))?;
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
    fn racing_symlink_swaps(
        root: PathBuf,
        outside: PathBuf,
        stop: Arc<std::sync::atomic::AtomicBool>,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if fs::rename(root.join("folder"), root.join("parked")).is_ok() {
                    if symlink(&outside, root.join("folder")).is_ok() {
                        std::thread::yield_now();
                        let _ = fs::remove_file(root.join("folder"));
                    }
                    let _ = fs::rename(root.join("parked"), root.join("folder"));
                }
            }
        })
    }

    fn assert_race_private(workspace: &Workspace) {
        let secret = STANDARD.encode(b"secret");
        for _ in 0..400 {
            if let Ok(value) = workspace.read("folder/data", 0, 100) {
                assert_ne!(value["data_base64"], secret, "outside file exposed");
            }
            let _ = workspace.write_text("folder/data", "inside", FileWriteOptions::replace(false));
        }
    }

    #[test]
    fn concurrent_symlink_swap_never_reads_or_overwrites_outside() {
        let (temp, workspace) = fixture();
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("data"), b"secret").unwrap();
        workspace
            .write_text("folder/data", "inside", FileWriteOptions::replace(true))
            .unwrap();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker = racing_symlink_swaps(
            workspace.root().to_path_buf(),
            outside.clone(),
            stop.clone(),
        );
        assert_race_private(&workspace);
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        worker.join().unwrap();
        assert_eq!(fs::read(outside.join("data")).unwrap(), b"secret");
    }
    fn assert_copied_mode_and_metadata(workspace: &Workspace, before: &Value, after: &Value) {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(after["modified_at_ns"], before["modified_at_ns"]);
        let mode = fs::metadata(workspace.root().join("destination"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o751);
        assert_eq!(
            fs::read(workspace.root().join("destination")).unwrap(),
            b"new"
        );
        assert_eq!(fs::read_dir(workspace.root()).unwrap().count(), 2);
    }

    #[test]
    fn overwrite_copy_preserves_mode_and_mtime() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp, workspace) = fixture();
        workspace
            .write_text("source", "new", FileWriteOptions::replace(true))
            .unwrap();
        workspace
            .write_text("destination", "old", FileWriteOptions::replace(true))
            .unwrap();
        fs::set_permissions(
            workspace.root().join("source"),
            fs::Permissions::from_mode(0o751),
        )
        .unwrap();
        let before = workspace.info("source").unwrap();
        let after = workspace
            .transfer("source", "destination", TransferOptions::copy(true))
            .unwrap();
        assert_copied_mode_and_metadata(&workspace, &before, &after);
    }
    fn assert_mount_aliases(workspace: &Workspace, path: &str, absolute: &Path) {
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
    }

    fn assert_mount_prefix_rejected(workspace: &Workspace, path: &str) {
        let prefix = workspace.root().strip_prefix("/").unwrap();
        for value in [prefix.join(path), workspace.root().join(prefix).join(path)] {
            assert!(workspace.mkdir(value.to_str().unwrap(), true).is_err());
        }
    }

    fn assert_mount_escape_rejected(temp: &tempfile::TempDir, workspace: &Workspace) {
        let outside = temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, workspace.root().join("escape")).unwrap();
        for path in ["escape/file", "../outside/file"] {
            assert!(
                workspace
                    .write_text(path, "no", FileWriteOptions::replace(true))
                    .is_err()
            );
        }
        assert!(!outside.join("file").exists());
    }

    fn assert_invalid_workspace_identifiers(workspace: &Workspace) {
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
    fn mount_forms_and_paths() {
        let (temp, workspace) = fixture();
        let path = "projects/example/file.txt";
        let absolute = workspace.root().join(path);
        workspace
            .write_text(
                absolute.to_str().unwrap(),
                "abc",
                FileWriteOptions::create_new(true),
            )
            .unwrap();
        assert_mount_aliases(&workspace, path, &absolute);
        assert_mount_prefix_rejected(&workspace, path);
        assert_mount_escape_rejected(&temp, &workspace);
        assert_invalid_workspace_identifiers(&workspace);
    }
    fn assert_rejected_appends(workspace: &Workspace) {
        for (encoded, offset) in [("ZA==", 1), ("ZGVmZw==", 3), ("not base64", 3)] {
            assert!(
                workspace
                    .write_chunk(ChunkWrite::append("data.bin", encoded, offset, true, 6))
                    .is_err()
            );
        }
    }

    fn assert_chunk_append_bounds(workspace: &Workspace) {
        assert_eq!(
            workspace
                .write_chunk(ChunkWrite::append("data.bin", "YWJj", 0, true, 6))
                .unwrap()["next_offset"],
            3
        );
        assert_rejected_appends(workspace);
        assert_eq!(
            workspace
                .write_chunk(ChunkWrite::append("data.bin", "ZGVm", 3, true, 6))
                .unwrap()["size_bytes"],
            6
        );
    }

    fn assert_chunk_read_and_hash(workspace: &Workspace) {
        assert_eq!(
            workspace.read("data.bin", 2, 3).unwrap(),
            json!({
                "path":"data.bin","offset":2,"bytes_read":3,"next_offset":5,
                "size_bytes":6,"eof":false,"data_base64":"Y2Rl"
            })
        );
        assert!(workspace.read("data.bin", 7, 1).is_err());
        assert!(workspace.read("data.bin", 0, 0).is_err());
        assert_eq!(
            workspace.hash("data.bin").unwrap()["sha256"],
            format!("{:x}", Sha256::digest(b"abcdef"))
        );
    }

    fn assert_chunk_truncate(workspace: &Workspace) {
        assert!(
            workspace
                .write_chunk(ChunkWrite::truncate("data.bin", "YQ==", 1, true, 6))
                .is_err()
        );
        assert_eq!(
            workspace
                .write_chunk(ChunkWrite::truncate("data.bin", "eA==", 0, true, 6))
                .unwrap()["size_bytes"],
            1
        );
        assert_eq!(fs::read(workspace.root().join("data.bin")).unwrap(), b"x");
    }

    #[test]
    fn chunk_boundaries_and_digest() {
        let (_temp, workspace) = fixture();
        assert_chunk_append_bounds(&workspace);
        assert_chunk_read_and_hash(&workspace);
        assert_chunk_truncate(&workspace);
    }
    fn prepare_listing(workspace: &Workspace) {
        workspace.mkdir("folder", true).unwrap();
        workspace
            .write_text("folder/a.txt", "a", FileWriteOptions::create_new(false))
            .unwrap();
        workspace
            .write_text("b.txt", "b", FileWriteOptions::create_new(true))
            .unwrap();
        let list = workspace.list("", 0, 1).unwrap();
        assert_eq!(list["entries"][0]["name"], "folder");
        assert_eq!(list["total"], 2);
        assert_eq!(list["truncated"], true);
        assert!(
            workspace
                .write_text("b.txt", "overwrite", FileWriteOptions::create_new(true))
                .is_err()
        );
    }

    fn assert_copy_and_move(workspace: &Workspace) {
        workspace
            .transfer("folder", "copy", TransferOptions::copy(false))
            .unwrap();
        assert_eq!(fs::read(workspace.root().join("copy/a.txt")).unwrap(), b"a");
        workspace
            .transfer("copy", "moved", TransferOptions::relocate(false))
            .unwrap();
        assert!(!workspace.root().join("copy").exists());
        assert!(
            workspace
                .transfer("folder", "folder/child", TransferOptions::copy(true))
                .is_err()
        );
        assert!(workspace.delete("folder", false).is_err());
    }

    fn assert_symlink_copy_denied(temp: &tempfile::TempDir, workspace: &Workspace) {
        symlink(temp.path(), workspace.root().join("folder/escape")).unwrap();
        assert!(
            workspace
                .transfer("folder", "moved", TransferOptions::copy(true))
                .is_err()
        );
        assert_eq!(
            fs::read(workspace.root().join("moved/a.txt")).unwrap(),
            b"a"
        );
        assert_eq!(workspace.delete("folder", true).unwrap()["deleted"], true);
        assert_eq!(
            workspace.delete("folder", true).unwrap()["already_absent"],
            true
        );
        assert!(temp.path().exists());
    }

    #[test]
    fn list_copy_move_delete_and_failed_copy() {
        let (temp, workspace) = fixture();
        prepare_listing(&workspace);
        assert_copy_and_move(&workspace);
        assert_symlink_copy_denied(&temp, &workspace);
    }
    #[test]
    fn concurrent_chunk_admission_is_atomic() {
        let (_temp, w) = fixture();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let w = w.clone();
                std::thread::spawn(move || {
                    w.write_chunk(ChunkWrite::append("data.bin", "YQ==", 0, true, 1024))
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
