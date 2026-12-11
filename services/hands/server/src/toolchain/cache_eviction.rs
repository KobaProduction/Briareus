//! Operator-authorized lifecycle for registered, reproducible Cargo intermediates.
//! Never traverse mounts/symlinks, clean another workspace or prune package stores.
use super::{Owner, build_key, decode_record, lease_key};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    collections::HashSet,
    env,
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawFd, FromRawFd},
    },
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

const MAX_TREE_ENTRIES: usize = 250_000;
const MAX_DEPTH: usize = 64;
const MAX_INSPECTED_ROOTS: usize = 64;
const MAX_OWNER_RECORDS: usize = 100_000;
const TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
type Inode = (u64, u64);

#[derive(Clone, Copy, Debug)]
pub struct RetentionPolicy {
    pub hours: u64,
    pub batch: usize,
    pub soft_free_gib: u64,
}
impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            hours: 24,
            batch: 8,
            soft_free_gib: 40,
        }
    }
}
impl RetentionPolicy {
    pub fn from_env() -> Result<Self> {
        fn number(key: &str, default: u64) -> Result<u64> {
            env::var(key)
                .unwrap_or_else(|_| default.to_string())
                .parse()
                .with_context(|| format!("invalid {key}"))
        }
        let policy = Self {
            hours: number("TERMINAL_BUILD_CACHE_RETENTION_HOURS", 24)?,
            batch: usize::try_from(number("TERMINAL_BUILD_CACHE_CLEANUP_BATCH_SIZE", 8)?)?,
            soft_free_gib: number("TERMINAL_BUILD_CACHE_SOFT_FREE_GIB", 40)?,
        };
        policy.validate()?;
        Ok(policy)
    }
    fn validate(self) -> Result<()> {
        ensure!(
            (24..=87600).contains(&self.hours),
            "cache retention must be at least 24 hours"
        );
        ensure!(
            (1..=64).contains(&self.batch),
            "invalid cache cleanup batch"
        );
        ensure!(
            self.soft_free_gib <= 16384,
            "invalid soft free-space budget"
        );
        Ok(())
    }
    pub fn below_budget(self, available: u64) -> bool {
        available < self.soft_free_gib * 1024 * 1024 * 1024
    }
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub dry_run: bool,
    pub retention_hours: u64,
    pub scanned: usize,
    pub eligible: usize,
    pub removed: usize,
    pub allocated_bytes: u64,
    pub available_bytes_before: u64,
    pub available_bytes_after: u64,
    pub below_soft_budget: bool,
    pub skipped: usize,
    pub errors: usize,
    pub recovery_directories: Vec<PathBuf>,
    pub entries: Vec<Entry>,
}
#[derive(Debug, Serialize)]
pub struct Entry {
    build_directory: PathBuf,
    status: &'static str,
    allocated_bytes: u64,
    quarantine: Option<PathBuf>,
    reason: Option<String>,
}

fn free_bytes(dir: &File) -> Result<u64> {
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: the live fd and writable statvfs buffer are valid; only read
    // the initialized result on success.
    if unsafe { libc::fstatvfs(dir.as_raw_fd(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    let info = unsafe { info.assume_init() };
    Ok(u64::try_from(u128::from(info.f_bavail) * u128::from(info.f_frsize)).unwrap_or(u64::MAX))
}

pub fn available_bytes(cache: &Path) -> Result<u64> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(cache)?;
    free_bytes(&dir)
}

fn identity(meta: &fs::Metadata) -> Inode {
    (meta.dev(), meta.ino())
}
fn old(time: SystemTime, now: SystemTime, retention: Duration) -> bool {
    now.duration_since(time).is_ok_and(|age| age >= retention)
}

fn c_path(path: &OsStr) -> Result<CString> {
    Ok(CString::new(path.as_bytes())?)
}

// Linux openat2 is deliberately fail-closed on older kernels. All child
// opens remain relative to a pinned directory and cannot cross a bind mount
// (even on the same filesystem) or follow a symlink.
fn open_child(parent: &File, path: &Path, flags: i32) -> Result<File> {
    open_child_guarded(parent, path, flags, true)
}
#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

fn open_how(flags: i32, forbid_mounts: bool) -> OpenHow {
    // All opens use NO_MAGICLINKS | NO_SYMLINKS | BENEATH.
    // NO_XDEV applies below the one validated Server SSD mount.
    OpenHow {
        flags: (flags | libc::O_CLOEXEC | libc::O_NOFOLLOW) as u64,
        mode: 0,
        resolve: 0x02 | 0x04 | 0x08 | if forbid_mounts { 0x01 } else { 0 },
    }
}

fn pinned_open(parent: &File, path: &CString, how: &OpenHow) -> Result<File> {
    // SAFETY: live directory fd, NUL-terminated name and initialized kernel ABI.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            path.as_ptr(),
            how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: successful openat2 returns a new owned fd.
    Ok(unsafe { File::from_raw_fd(fd as i32) })
}

fn open_child_guarded(parent: &File, path: &Path, flags: i32, forbid_mounts: bool) -> Result<File> {
    ensure!(
        !path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "invalid cache child path"
    );
    let path = c_path(path.as_os_str())?;
    pinned_open(parent, &path, &open_how(flags, forbid_mounts))
}
fn dir_entries(dir: &File) -> Result<fs::ReadDir> {
    Ok(fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))?)
}
fn lock(file: &File) -> Result<()> {
    ensure!(file.metadata()?.is_file(), "not a regular lock file");
    // SAFETY: fd belongs to a live File and the nonblocking exclusive lock
    // stays held until the File is dropped.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
fn canonical_existing_directory(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|meta| meta.is_dir() && path.canonicalize().ok().as_deref() == Some(path))
}

fn missing_relative_owner(projects: &Path, relative: &Path) -> bool {
    let mut path = projects.to_path_buf();
    for component in relative.components() {
        path.push(component);
        match path.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
            Ok(_) if canonical_existing_directory(&path) => {}
            _ => return false,
        }
    }
    false
}

fn missing_owner(projects: &Path, owner: &Path) -> bool {
    let Ok(relative) = owner.strip_prefix(projects) else {
        return false;
    };
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return false;
    }
    // A missing ancestor only proves an orphan if prior ancestors were canonical.
    missing_relative_owner(projects, relative)
}

struct Tree {
    inodes: HashSet<Inode>,
    locks: Vec<File>,
    bytes: u64,
    now: SystemTime,
    retention: Duration,
    entries: usize,
}
impl Tree {
    fn observe_metadata(&mut self, meta: &fs::Metadata) -> Result<()> {
        ensure!(
            old(meta.modified()?, self.now, self.retention),
            "recent cache activity"
        );
        ensure!(
            meta.is_dir() || meta.is_file(),
            "unexpected cache entry type"
        );
        if self.inodes.insert(identity(meta)) {
            self.bytes = self.bytes.saturating_add(meta.blocks().saturating_mul(512));
        }
        Ok(())
    }

    fn inspect_entry(&mut self, dir: &File, name: &Path, depth: usize) -> Result<()> {
        self.entries += 1;
        ensure!(self.entries <= MAX_TREE_ENTRIES, "cache tree too large");
        let meta = open_child(dir, name, libc::O_PATH)?.metadata()?;
        self.observe_metadata(&meta)?;
        if meta.is_dir() {
            self.visit_directory(dir, name, depth, &meta)?;
        } else if name == Path::new(".cargo-lock") {
            self.acquire_native_lock(dir, name, &meta)?;
        }
        Ok(())
    }

    fn visit_directory(
        &mut self,
        parent: &File,
        name: &Path,
        depth: usize,
        meta: &fs::Metadata,
    ) -> Result<()> {
        let child = open_child(parent, name, libc::O_RDONLY | libc::O_DIRECTORY)?;
        ensure!(
            identity(&child.metadata()?) == identity(meta),
            "cache entry changed"
        );
        self.visit(&child, depth + 1)
    }

    fn acquire_native_lock(
        &mut self,
        parent: &File,
        name: &Path,
        meta: &fs::Metadata,
    ) -> Result<()> {
        let native = open_child(parent, name, libc::O_RDWR | libc::O_NONBLOCK)?;
        ensure!(
            identity(&native.metadata()?) == identity(meta),
            "native lock changed"
        );
        lock(&native)?;
        self.locks.push(native);
        Ok(())
    }

    fn visit(&mut self, dir: &File, depth: usize) -> Result<()> {
        ensure!(depth <= MAX_DEPTH, "cache tree too deep");
        for entry in dir_entries(dir)? {
            let name = PathBuf::from(entry?.file_name());
            self.inspect_entry(dir, &name, depth)?;
        }
        Ok(())
    }
}

fn references(meta: io::Result<fs::Metadata>, inodes: &HashSet<Inode>) -> Result<bool> {
    match meta {
        Ok(meta) => Ok(inodes.contains(&identity(&meta))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn mapped_inode(line: &str) -> Result<Option<Inode>> {
    let mut fields = line.split_whitespace();
    let Some(device) = fields.nth(3) else {
        return Ok(None);
    };
    let Some(inode) = fields.next().and_then(|value| value.parse::<u64>().ok()) else {
        return Ok(None);
    };
    if inode == 0 {
        return Ok(None);
    }
    let Some((major, minor)) = device.split_once(':') else {
        return Ok(None);
    };
    let dev = libc::makedev(
        u32::from_str_radix(major, 16)?,
        u32::from_str_radix(minor, 16)?,
    );
    Ok(Some((dev, inode)))
}

fn maps_reference(path: &Path, inodes: &HashSet<Inode>) -> Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    for line in BufReader::new(file).lines() {
        if mapped_inode(&line?)?.is_some_and(|inode| inodes.contains(&inode)) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn referenced_process_paths(process: &Path, pid: u32, inodes: &HashSet<Inode>) -> Result<bool> {
    for name in ["cwd", "exe", "root"] {
        if references(fs::metadata(process.join(name)), inodes)
            .with_context(|| format!("inspect process {pid} {name}"))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn allowed_own_descriptor(fd: &fs::DirEntry, pid: u32, allowed_fds: &HashSet<i32>) -> bool {
    pid == std::process::id()
        && fd
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<i32>().ok())
            .is_some_and(|descriptor| allowed_fds.contains(&descriptor))
}

fn referenced_process_descriptors(
    process: &Path,
    pid: u32,
    inodes: &HashSet<Inode>,
    allowed_fds: &HashSet<i32>,
) -> Result<bool> {
    for fd in fs::read_dir(process.join("fd"))
        .with_context(|| format!("inspect process {pid} descriptors"))?
    {
        let fd = fd?;
        if allowed_own_descriptor(&fd, pid, allowed_fds) {
            continue;
        }
        if references(fs::metadata(fd.path()), inodes)
            .with_context(|| format!("inspect process {pid} descriptor"))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn scan_process(
    process: &Path,
    pid: u32,
    inodes: &HashSet<Inode>,
    allowed_fds: &HashSet<i32>,
) -> Result<bool> {
    if referenced_process_paths(process, pid, inodes)? {
        return Ok(true);
    }
    if referenced_process_descriptors(process, pid, inodes, allowed_fds)? {
        return Ok(true);
    }
    maps_reference(&process.join("maps"), inodes)
        .with_context(|| format!("inspect process {pid} mappings"))
}

fn inspected_process_pid(entry: &fs::DirEntry) -> Option<u32> {
    entry
        .file_name()
        .to_str()
        .and_then(|value| value.parse::<u32>().ok())
}

fn active_owned_process(status: &str, uid: u32) -> Result<bool> {
    let owned = status
        .lines()
        .find(|line| line.starts_with("Uid:"))
        .context("missing process UID")?
        .split_whitespace()
        .skip(1)
        .any(|value| value.parse::<u32>().ok() == Some(uid));
    let zombie = status
        .lines()
        .any(|line| line.starts_with("State:") && line.split_whitespace().nth(1) == Some("Z"));
    Ok(owned && !zombie)
}

fn inspect_visible_process(
    process: &Path,
    pid: u32,
    uid: u32,
    inodes: &HashSet<Inode>,
    allowed_fds: &HashSet<i32>,
) -> Result<bool> {
    let status = match fs::read_to_string(process.join("status")) {
        Ok(status) => status,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !active_owned_process(&status, uid)? {
        return Ok(false);
    }
    match scan_process(process, pid, inodes, allowed_fds) {
        Ok(result) => Ok(result),
        Err(_) if !process.exists() => Ok(false),
        Err(error) => Err(error),
    }
}

fn scan_processes(inodes: &HashSet<Inode>, allowed_fds: &HashSet<i32>) -> Result<bool> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = inspected_process_pid(&entry) else {
            continue;
        };
        if inspect_visible_process(&entry.path(), pid, uid, inodes, allowed_fds)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn transient_permission(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|io| io.kind() == io::ErrorKind::PermissionDenied)
    })
}

fn in_use(inodes: &HashSet<Inode>, allowed_fds: &HashSet<i32>) -> Result<bool> {
    // Retries only transient permission failures; inaccessible processes remain fail-closed.
    for attempt in 0..3 {
        match scan_processes(inodes, allowed_fds) {
            Err(error) if attempt < 2 && transient_permission(&error) => {
                std::thread::sleep(Duration::from_millis(50))
            }
            result => return result,
        }
    }
    unreachable!()
}

type ReferenceCheck = fn(&HashSet<Inode>, &HashSet<i32>) -> Result<bool>;

fn unlink(parent: &File, name: &OsStr, directory: bool) -> Result<()> {
    let name = c_path(name)?;
    // SAFETY: live directory descriptor and a NUL-terminated entry name.
    if unsafe {
        libc::unlinkat(
            parent.as_raw_fd(),
            name.as_ptr(),
            if directory { libc::AT_REMOVEDIR } else { 0 },
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn inspected_entry_meta(dir: &File, path: &Path, tree: &Tree) -> Result<fs::Metadata> {
    let meta = open_child(dir, path, libc::O_PATH)?.metadata()?;
    ensure!(meta.is_file() || meta.is_dir(), "unexpected cache entry");
    ensure!(
        tree.inodes.contains(&identity(&meta)),
        "cache entry appeared after inspection"
    );
    if meta.is_file() {
        ensure!(
            old(meta.modified()?, tree.now, tree.retention),
            "cache file changed after inspection"
        );
    }
    Ok(meta)
}

fn delete_inspected_entry(dir: &File, name: &OsStr, depth: usize, tree: &Tree) -> Result<()> {
    let path = Path::new(name);
    let meta = inspected_entry_meta(dir, path, tree)?;
    if meta.is_dir() {
        let child = open_child(dir, path, libc::O_RDONLY | libc::O_DIRECTORY)?;
        ensure!(
            identity(&child.metadata()?) == identity(&meta),
            "cache entry changed"
        );
        remove_tree(&child, depth + 1, tree)?;
    }
    // Guard the inode again immediately before unlink; no symlink/mount traversal.
    ensure!(
        identity(&open_child(dir, path, libc::O_PATH)?.metadata()?) == identity(&meta),
        "cache entry changed"
    );
    unlink(dir, name, meta.is_dir())
}

fn remove_tree(dir: &File, depth: usize, tree: &Tree) -> Result<()> {
    ensure!(depth <= MAX_DEPTH, "cache tree too deep");
    for entry in dir_entries(dir)? {
        delete_inspected_entry(dir, &entry?.file_name(), depth, tree)?;
    }
    Ok(())
}

fn rename_noreplace(parent: &File, source: &OsStr, target: &OsStr) -> Result<()> {
    let source = c_path(source)?;
    let target = c_path(target)?;
    // SAFETY: same live parent descriptor; RENAME_NOREPLACE prevents
    // replacing any pre-existing directory.
    if unsafe {
        libc::renameat2(
            parent.as_raw_fd(),
            source.as_ptr(),
            parent.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

struct VerifiedBuild {
    parent: File,
    name: std::ffi::OsString,
    dir: File,
    tag: File,
    metadata: fs::Metadata,
}

impl VerifiedBuild {
    fn allowed_descriptors(&self, tree: &Tree) -> HashSet<i32> {
        tree.locks
            .iter()
            .chain([&self.dir, &self.tag])
            .map(AsRawFd::as_raw_fd)
            .collect()
    }

    fn intact(&self) -> Result<bool> {
        let meta = open_child(&self.parent, Path::new(&self.name), libc::O_PATH)?.metadata()?;
        Ok(identity(&meta) == identity(&self.metadata))
    }

    fn quarantined_intact(&self, quarantine: &str) -> bool {
        open_child(&self.parent, Path::new(quarantine), libc::O_PATH)
            .and_then(|file| Ok(identity(&file.metadata()?)))
            .ok()
            == Some(identity(&self.metadata))
    }
}

struct Pass<'a> {
    root: &'a File,
    owners: &'a File,
    cache: &'a Path,
    projects: &'a Path,
    now: SystemTime,
    retention: Duration,
    apply: bool,
    references: ReferenceCheck,
}
struct EvictionPlan<'a> {
    owner: &'a Owner,
    key: &'a str,
    build: &'a VerifiedBuild,
    tree: &'a Tree,
}

impl Entry {
    fn skipped(owner: &Owner) -> Self {
        Self {
            build_directory: owner.build_directory.clone(),
            status: "skipped",
            allocated_bytes: 0,
            quarantine: None,
            reason: None,
        }
    }
}

impl<'a> Pass<'a> {
    fn leased_owner(&self, owner_file: &Path, owner: &Owner) -> Result<File> {
        let path = PathBuf::from(format!(".leases/{}.lock", owner.lease_key));
        let lease = open_child(self.root, &path, libc::O_RDWR | libc::O_NONBLOCK)?;
        lock(&lease)?;
        // Re-read the owner under the exclusive lease, including its age.
        let (record, current) = decode_record(open_child(
            self.owners,
            owner_file,
            libc::O_RDONLY | libc::O_NONBLOCK,
        )?)?;
        ensure!(
            current == *owner && old(record.metadata()?.modified()?, self.now, self.retention),
            "owner changed or recent"
        );
        ensure!(
            missing_owner(self.projects, &owner.workspace_root),
            "workspace exists or is ambiguous"
        );
        Ok(lease)
    }

    fn build_parent(&self, owner: &Owner) -> Result<(File, std::ffi::OsString)> {
        let relative = owner.build_directory.strip_prefix(self.cache)?;
        let parent = open_child(
            self.root,
            relative.parent().context("missing build parent")?,
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?;
        let name = relative
            .file_name()
            .context("missing build name")?
            .to_owned();
        Ok((parent, name))
    }

    fn open_build_directory(
        &self,
        owner: &Owner,
    ) -> Result<(File, std::ffi::OsString, File, fs::Metadata)> {
        let (parent, name) = self.build_parent(owner)?;
        let dir = open_child(
            &parent,
            Path::new(&name),
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?;
        let metadata = dir.metadata()?;
        ensure!(
            old(metadata.modified()?, self.now, self.retention),
            "recent cache directory"
        );
        Ok((parent, name, dir, metadata))
    }

    fn verified_marker(&self, dir: &File) -> Result<File> {
        let tag = open_child(
            dir,
            Path::new("CACHEDIR.TAG"),
            libc::O_RDONLY | libc::O_NONBLOCK,
        )?;
        ensure!(tag.metadata()?.is_file(), "missing Cargo cache marker");
        let mut marker = Vec::new();
        (&tag).take(1024).read_to_end(&mut marker)?;
        ensure!(marker.starts_with(TAG), "invalid Cargo cache marker");
        Ok(tag)
    }

    fn open_verified_build(&self, owner: &Owner) -> Result<VerifiedBuild> {
        let (parent, name, dir, metadata) = self.open_build_directory(owner)?;
        let tag = self.verified_marker(&dir)?;
        Ok(VerifiedBuild {
            parent,
            name,
            dir,
            tag,
            metadata,
        })
    }

    fn inspect_build_tree(&self, build: &VerifiedBuild) -> Result<Tree> {
        let meta = &build.metadata;
        let mut tree = Tree {
            inodes: HashSet::from([identity(meta)]),
            locks: Vec::new(),
            bytes: meta.blocks().saturating_mul(512),
            now: self.now,
            retention: self.retention,
            entries: 0,
        };
        tree.visit(&build.dir, 0)?;
        ensure!(!tree.locks.is_empty(), "native Cargo lock not found");
        let allowed = build.allowed_descriptors(&tree);
        ensure!(!(self.references)(&tree.inodes, &allowed)?, "cache in use");
        Ok(tree)
    }

    fn unchanged_before_action(&self, owner: &Owner, build: &VerifiedBuild) -> Result<()> {
        ensure!(
            missing_owner(self.projects, &owner.workspace_root),
            "workspace restored"
        );
        ensure!(build.intact()?, "build root changed");
        Ok(())
    }

    fn recheck_quarantine(&self, plan: &EvictionPlan<'_>, quarantine: &str) -> Result<()> {
        ensure!(
            plan.build.quarantined_intact(quarantine),
            "quarantine identity changed"
        );
        ensure!(
            missing_owner(self.projects, &plan.owner.workspace_root),
            "workspace restored after quarantine"
        );
        let allowed = plan.build.allowed_descriptors(plan.tree);
        ensure!(
            !(self.references)(&plan.tree.inodes, &allowed)?,
            "cache in use after quarantine"
        );
        Ok(())
    }

    fn restore_on_failed_recheck(
        &self,
        build: &VerifiedBuild,
        quarantine: &str,
        entry: &mut Entry,
    ) {
        // Never replace a new build root and never restore a different inode.
        if build.quarantined_intact(quarantine)
            && rename_noreplace(&build.parent, OsStr::new(quarantine), &build.name).is_ok()
        {
            entry.quarantine = None;
            entry.status = "skipped";
        }
    }

    fn quarantine_and_delete(&self, plan: EvictionPlan<'_>, entry: &mut Entry) -> Result<()> {
        let quarantine = format!(".evicting-{}-{}", plan.key, uuid::Uuid::new_v4().simple());
        rename_noreplace(
            &plan.build.parent,
            &plan.build.name,
            OsStr::new(&quarantine),
        )?;
        entry.quarantine = Some(plan.owner.build_directory.with_file_name(&quarantine));
        entry.status = "quarantined";
        if let Err(error) = self.recheck_quarantine(&plan, &quarantine) {
            self.restore_on_failed_recheck(plan.build, &quarantine, entry);
            return Err(error);
        }
        remove_tree(&plan.build.dir, 0, plan.tree)?;
        unlink(&plan.build.parent, OsStr::new(&quarantine), true)?;
        entry.quarantine = None;
        entry.status = "removed";
        Ok(())
    }

    fn new(
        root: &'a File,
        owners: &'a File,
        cache: &'a Path,
        projects: &'a Path,
        options: PruneOptions,
    ) -> Pass<'a> {
        Pass {
            root,
            owners,
            cache,
            projects,
            now: options.now,
            retention: Duration::from_secs(options.policy.hours * 3600),
            apply: options.apply,
            references: options.references,
        }
    }

    fn candidate(&self, name: &OsStr, report: &mut Report) -> Result<Option<Candidate>> {
        let Some(key) = name.to_str().and_then(|value| value.strip_suffix(".json")) else {
            return Ok(None);
        };
        if key.len() != 16 || !key.bytes().all(|value| value.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let candidate = candidate_owner(self, name, key)?;
        if candidate.is_none() {
            report.skipped += 1;
        }
        Ok(candidate.filter(|item| item.owner.build_directory.exists()))
    }

    fn candidates(&self, report: &mut Report) -> Result<Vec<Candidate>> {
        let mut candidates = Vec::new();
        for entry in dir_entries(self.owners)? {
            let entry = entry?;
            report.scanned += 1;
            ensure!(
                report.scanned <= MAX_OWNER_RECORDS,
                "too many owner records for one safe pass"
            );
            if let Some(candidate) = self.candidate(&entry.file_name(), report)? {
                candidates.push(candidate);
            }
        }
        Ok(candidates)
    }

    fn inspect_candidates(&self, candidates: Vec<Candidate>, report: &mut Report, limit: usize) {
        for candidate in candidates.into_iter().take(MAX_INSPECTED_ROOTS) {
            if report.eligible >= limit {
                break;
            }
            let mut entry = Entry::skipped(&candidate.owner);
            let result = self.inspect(
                &candidate.path,
                &candidate.key,
                &candidate.owner,
                &mut entry,
            );
            report.observe(result, entry);
        }
    }

    fn inspect(
        &self,
        owner_file: &Path,
        key: &str,
        owner: &Owner,
        entry: &mut Entry,
    ) -> Result<()> {
        let _lease = self.leased_owner(owner_file, owner)?;
        let build = self.open_verified_build(owner)?;
        let tree = self.inspect_build_tree(&build)?;
        entry.allocated_bytes = tree.bytes;
        self.unchanged_before_action(owner, &build)?;
        if !self.apply {
            entry.status = "eligible";
            return Ok(());
        }
        self.quarantine_and_delete(
            EvictionPlan {
                owner,
                key,
                build: &build,
                tree: &tree,
            },
            entry,
        )
    }
}

#[derive(Clone, Copy)]
struct PruneOptions {
    policy: RetentionPolicy,
    apply: bool,
    now: SystemTime,
    references: ReferenceCheck,
}

struct Candidate {
    modified: SystemTime,
    path: PathBuf,
    key: String,
    owner: Owner,
}

impl Report {
    fn new(options: PruneOptions, available: u64) -> Self {
        Self {
            dry_run: !options.apply,
            retention_hours: options.policy.hours,
            scanned: 0,
            eligible: 0,
            removed: 0,
            allocated_bytes: 0,
            available_bytes_before: available,
            available_bytes_after: available,
            below_soft_budget: options.policy.below_budget(available),
            skipped: 0,
            errors: 0,
            recovery_directories: Vec::new(),
            entries: Vec::new(),
        }
    }

    fn observe(&mut self, inspected: Result<()>, mut entry: Entry) {
        match inspected {
            Ok(()) => {
                self.eligible += 1;
                self.removed += usize::from(entry.status == "removed");
                self.allocated_bytes = self.allocated_bytes.saturating_add(entry.allocated_bytes);
            }
            Err(error) => {
                entry.reason = Some(format!("{error:#}"));
                if entry.quarantine.is_some() {
                    self.errors += 1;
                    self.eligible += 1;
                } else {
                    self.skipped += 1;
                }
            }
        }
        self.entries.push(entry);
    }

    fn finish(&mut self, root: &File, policy: RetentionPolicy) -> Result<()> {
        self.available_bytes_after = free_bytes(root)?;
        self.below_soft_budget = policy.below_budget(self.available_bytes_after);
        Ok(())
    }
}

pub fn prune(
    cache: &Path,
    projects: &Path,
    policy: RetentionPolicy,
    apply: bool,
) -> Result<Report> {
    prune_at(
        cache,
        projects,
        PruneOptions {
            policy,
            apply,
            now: SystemTime::now(),
            references: in_use,
        },
    )
}

fn validate_cache_paths<'a>(cache: &Path, projects: &'a Path) -> Result<&'a Path> {
    ensure!(
        cache.canonicalize()? == cache && projects.canonicalize()? == projects,
        "cache and projects must be canonical"
    );
    let workspace = projects.parent().context("missing workspace parent")?;
    ensure!(
        projects == workspace.join("projects") && cache == workspace.join("caches/server/data"),
        "cleanup restricted to canonical Server cache"
    );
    Ok(workspace)
}

fn validated_cache_root(cache: &Path, projects: &Path) -> Result<File> {
    let workspace = validate_cache_paths(cache, projects)?;
    let workspace_dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(workspace)?;
    let root = open_child_guarded(
        &workspace_dir,
        Path::new("caches/server/data"),
        libc::O_RDONLY | libc::O_DIRECTORY,
        false,
    )?;
    ensure!(
        identity(&root.metadata()?) == identity(&cache.symlink_metadata()?),
        "cache root changed"
    );
    Ok(root)
}

fn cargo_owners(root: &File) -> Result<Option<File>> {
    match open_child(
        root,
        Path::new(".owners/cargo"),
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) {
        Ok(owners) => Ok(Some(owners)),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|io| io.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn rotated_candidates(candidates: &mut [Candidate], now: SystemTime) {
    candidates.sort_by_key(|candidate| candidate.modified);
    if candidates.len() <= MAX_INSPECTED_ROOTS {
        return;
    }
    let hour = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 3600;
    let windows = candidates.len().div_ceil(MAX_INSPECTED_ROOTS);
    candidates.rotate_left((hour as usize % windows) * MAX_INSPECTED_ROOTS);
}

fn eligible_owner_record(pass: &Pass<'_>, owner: &Owner, key: &str, modified: SystemTime) -> bool {
    owner.version == 1
        && owner.lease_key == lease_key(&owner.workspace_root)
        && build_key(pass.cache, &owner.build_directory).as_deref() == Some(key)
        && old(modified, pass.now, pass.retention)
        && missing_owner(pass.projects, &owner.workspace_root)
}

fn candidate_owner(pass: &Pass<'_>, name: &OsStr, key: &str) -> Result<Option<Candidate>> {
    let path = PathBuf::from(name);
    let Ok((file, owner)) =
        open_child(pass.owners, &path, libc::O_RDONLY | libc::O_NONBLOCK).and_then(decode_record)
    else {
        return Ok(None);
    };
    let modified = file.metadata()?.modified()?;
    if !eligible_owner_record(pass, &owner, key, modified) {
        return Ok(None);
    }
    Ok(Some(Candidate {
        modified,
        path,
        key: key.to_owned(),
        owner,
    }))
}

fn report_quarantine_prefix(
    builds: &File,
    cache: &Path,
    name: &OsStr,
    recovered: &mut Vec<PathBuf>,
) -> Result<()> {
    if name.as_bytes().len() != 2 || !name.as_bytes().iter().all(u8::is_ascii_hexdigit) {
        return Ok(());
    }
    let Ok(dir) = open_child(builds, Path::new(name), libc::O_RDONLY | libc::O_DIRECTORY) else {
        return Ok(());
    };
    for entry in dir_entries(&dir)? {
        let entry = entry?;
        if entry.file_name().as_bytes().starts_with(b".evicting-") {
            recovered.push(
                cache
                    .join("builds/cargo")
                    .join(name)
                    .join(entry.file_name()),
            );
        }
    }
    Ok(())
}

fn recovery_directories(root: &File, cache: &Path) -> Result<Vec<PathBuf>> {
    let mut recovered = Vec::new();
    if let Ok(builds) = open_child(
        root,
        Path::new("builds/cargo"),
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) {
        for prefix in dir_entries(&builds)? {
            report_quarantine_prefix(&builds, cache, &prefix?.file_name(), &mut recovered)?;
        }
    }
    Ok(recovered)
}

fn prune_at(cache: &Path, projects: &Path, options: PruneOptions) -> Result<Report> {
    options.policy.validate()?;
    let root = validated_cache_root(cache, projects)?;
    let mut report = Report::new(options, free_bytes(&root)?);
    let Some(owners) = cargo_owners(&root)? else {
        return Ok(report);
    };
    let pass = Pass::new(&root, &owners, cache, projects, options);
    let mut candidates = pass.candidates(&mut report)?;
    rotated_candidates(&mut candidates, options.now);
    pass.inspect_candidates(candidates, &mut report, options.policy.batch);
    report.recovery_directories = recovery_directories(&root, cache)?;
    report.finish(&root, options.policy)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache_ownership::record;
    use std::os::unix::fs::symlink;

    // Deterministic unit tests still exercise the real /proc metadata/mapping
    // inspection, but do not depend on unrelated CI jobs being inspectable.
    fn self_references(inodes: &HashSet<Inode>, allowed_fds: &HashSet<i32>) -> Result<bool> {
        scan_process(
            Path::new("/proc/self"),
            std::process::id(),
            inodes,
            allowed_fds,
        )
    }

    struct Fixture {
        _root: tempfile::TempDir,
        projects: PathBuf,
        cache: PathBuf,
        project: PathBuf,
        build: PathBuf,
        lease: PathBuf,
    }
    impl Fixture {
        fn prepare_tree(project: &Path, cache: &Path, build: &Path) -> PathBuf {
            fs::create_dir_all(project).unwrap();
            fs::create_dir_all(build.join("debug/deps")).unwrap();
            fs::create_dir_all(cache.join(".leases")).unwrap();
            let lease = cache
                .join(".leases")
                .join(format!("{}.lock", lease_key(project)));
            fs::write(&lease, b"").unwrap();
            fs::write(build.join("CACHEDIR.TAG"), TAG).unwrap();
            fs::write(build.join("debug/.cargo-lock"), b"").unwrap();
            fs::write(build.join("debug/deps/fixture.o"), b"reproducible artifact").unwrap();
            record(cache, project, build, true).unwrap();
            lease
        }

        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let workspace = root.path().canonicalize().unwrap();
            let projects = workspace.join("projects");
            let project = projects.join("example");
            let cache = workspace.join("caches/server/data");
            let build = cache.join("builds/cargo/ab/0123456789abcd");
            let lease = Self::prepare_tree(&project, &cache, &build);
            Self {
                _root: root,
                projects,
                cache,
                project,
                build,
                lease,
            }
        }
        fn orphan(&self) {
            fs::remove_dir(&self.project).unwrap();
        }
        fn age(&self, apply: bool) -> Report {
            // Advance the observation clock, not the host clock or file times.
            prune_at(
                &self.cache,
                &self.projects,
                PruneOptions {
                    policy: RetentionPolicy::default(),
                    apply,
                    now: SystemTime::now() + Duration::from_secs(86401),
                    references: self_references,
                },
            )
            .unwrap()
        }
        fn assert_preserved(&self) {
            assert!(self.build.join("debug/deps/fixture.o").is_file());
        }
    }

    #[test]
    fn cache_root_mount_boundary_is_allowed_but_child_guard_remains_strict() {
        let root = OpenOptions::new().read(true).open("/").unwrap();
        let mounted = open_child_guarded(
            &root,
            Path::new("proc"),
            libc::O_RDONLY | libc::O_DIRECTORY,
            false,
        )
        .unwrap();
        assert!(mounted.metadata().unwrap().is_dir());
        assert!(open_child(&root, Path::new("proc"), libc::O_RDONLY | libc::O_DIRECTORY).is_err());
    }

    fn assert_recent_orphan_not_deleted(fixture: &Fixture) {
        fixture.orphan();
        assert_eq!(
            prune(
                &fixture.cache,
                &fixture.projects,
                RetentionPolicy::default(),
                true,
            )
            .unwrap()
            .removed,
            0
        );
    }

    fn assert_orphan_preview(fixture: &Fixture) {
        assert_eq!(fixture.age(true).removed, 0);
        fixture.assert_preserved();
        assert_recent_orphan_not_deleted(fixture);
        let preview = fixture.age(false);
        assert_eq!(preview.eligible, 1, "{preview:?}");
        assert_eq!(preview.removed, 0);
        assert!(preview.allocated_bytes > 0);
        fixture.assert_preserved();
    }

    fn assert_only_registered_removed(fixture: &Fixture) {
        let legacy = fixture.cache.join("builds/cargo/ff/1234567890abcd");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("CACHEDIR.TAG"), TAG).unwrap();
        fs::write(legacy.join("old.o"), b"unclassified").unwrap();
        let removed = fixture.age(true);
        assert_eq!(removed.removed, 1, "{removed:?}");
        assert!(!fixture.build.exists());
        assert!(legacy.join("old.o").is_file());
        assert!(fixture.lease.is_file(), "do not unlink shared lock inode");
        assert_eq!(fixture.age(true).removed, 0);
    }

    #[test]
    fn only_old_registered_orphan_is_removed_after_preview() {
        let fixture = Fixture::new();
        assert_orphan_preview(&fixture);
        assert_only_registered_removed(&fixture);
    }

    fn assert_native_lock_blocks(fixture: &Fixture) {
        for path in [&fixture.lease, &fixture.build.join("debug/.cargo-lock")] {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            lock(&file).unwrap();
            let report = fixture.age(true);
            assert_eq!(report.removed, 0, "{report:?}");
            fixture.assert_preserved();
            drop(file);
        }
    }

    fn assert_open_artifact_blocks(fixture: &Fixture) {
        let reader = File::open(fixture.build.join("debug/deps/fixture.o")).unwrap();
        let report = fixture.age(true);
        assert_eq!(report.removed, 0, "{report:?}");
        assert!(
            report
                .entries
                .iter()
                .any(|entry| entry.reason.as_deref() == Some("cache in use")),
            "{report:?}"
        );
        fixture.assert_preserved();
        drop(reader);
        assert_eq!(fixture.age(true).removed, 1);
    }

    #[test]
    fn lease_native_lock_and_open_artifact_each_block_eviction() {
        let fixture = Fixture::new();
        fixture.orphan();
        assert_native_lock_blocks(&fixture);
        assert_open_artifact_blocks(&fixture);
    }

    fn assert_symlinks_block_eviction(fixture: &Fixture, outside: &Path) {
        symlink(outside, &fixture.project).unwrap();
        assert_eq!(fixture.age(true).removed, 0);
        fs::remove_file(&fixture.project).unwrap();
        symlink(outside, fixture.build.join("debug/escape")).unwrap();
        assert_eq!(fixture.age(true).removed, 0);
        fixture.assert_preserved();
        fs::remove_file(fixture.build.join("debug/escape")).unwrap();
    }

    fn assert_invalid_marker_and_lock_block(fixture: &Fixture) {
        fs::write(fixture.build.join("CACHEDIR.TAG"), b"not a cache").unwrap();
        assert_eq!(fixture.age(true).removed, 0);
        fs::write(fixture.build.join("CACHEDIR.TAG"), TAG).unwrap();
        fs::remove_file(fixture.build.join("debug/.cargo-lock")).unwrap();
        assert_eq!(fixture.age(true).removed, 0);
        fixture.assert_preserved();
    }

    #[test]
    fn symlink_ambiguous_owner_invalid_marker_and_missing_lock_fail_closed() {
        let fixture = Fixture::new();
        fixture.orphan();
        let outside = fixture._root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"unique").unwrap();
        assert_symlinks_block_eviction(&fixture, &outside);
        assert_invalid_marker_and_lock_block(&fixture);
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"unique");
    }

    fn corrupt_ownership_lease(fixture: &Fixture) {
        let path = fixture.cache.join(".owners/cargo/ab0123456789abcd.json");
        let mut owner: Owner = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        owner.lease_key = "wrong".into();
        fs::write(&path, serde_json::to_vec(&owner).unwrap()).unwrap();
        assert_eq!(fixture.age(true).removed, 0);
        fixture.assert_preserved();
    }

    fn assert_invalid_retention_and_root(fixture: &Fixture) {
        assert!(
            prune(
                &fixture.cache,
                &fixture.projects,
                RetentionPolicy {
                    hours: 23,
                    batch: 1,
                    ..RetentionPolicy::default()
                },
                true
            )
            .is_err()
        );
        let alias = fixture._root.path().join("alias");
        symlink(&fixture.cache, &alias).unwrap();
        assert!(prune(&alias, &fixture.projects, RetentionPolicy::default(), true).is_err());
    }

    #[test]
    fn records_and_root_boundaries_are_checked_before_delete() {
        let fixture = Fixture::new();
        fixture.orphan();
        corrupt_ownership_lease(&fixture);
        assert_invalid_retention_and_root(&fixture);
    }

    #[test]
    fn interrupted_quarantine_is_reported_but_not_automatically_deleted() {
        let f = Fixture::new();
        f.orphan();
        let quarantine = f.build.with_file_name(".evicting-0123456789abcdef-fixture");
        fs::rename(&f.build, &quarantine).unwrap();
        let report = f.age(true);
        assert_eq!(report.removed, 0);
        assert_eq!(report.recovery_directories, vec![quarantine.clone()]);
        assert!(quarantine.join("debug/deps/fixture.o").is_file());
    }
}

#[cfg(test)]
mod recheck_tests {
    use super::*;
    use crate::cache_ownership::record;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RECHECKS: AtomicUsize = AtomicUsize::new(0);

    fn unstable_process_references(_: &HashSet<Inode>, _: &HashSet<i32>) -> Result<bool> {
        if RECHECKS.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(false)
        } else {
            anyhow::bail!("fixture process observation became unavailable")
        }
    }

    fn prepare_recheck_artifacts(cache: &Path, project: &Path, build: &Path) {
        fs::create_dir_all(build.join("debug")).unwrap();
        fs::create_dir_all(cache.join(".leases")).unwrap();
        fs::write(
            cache
                .join(".leases")
                .join(format!("{}.lock", lease_key(project))),
            b"",
        )
        .unwrap();
        fs::write(build.join("CACHEDIR.TAG"), TAG).unwrap();
        fs::write(build.join("debug/.cargo-lock"), b"").unwrap();
        fs::write(build.join("debug/fixture.o"), b"keep").unwrap();
        record(cache, project, build, true).unwrap();
    }

    fn create_recheck_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let projects = workspace.join("projects");
        let project = projects.join("removed");
        let cache = workspace.join("caches/server/data");
        let build = cache.join("builds/cargo/ab/0123456789abcd");
        fs::create_dir_all(&projects).unwrap();
        prepare_recheck_artifacts(&cache, &project, &build);
        (temp, projects, cache, build)
    }

    fn recheck_report(cache: &Path, projects: &Path) -> Report {
        RECHECKS.store(0, Ordering::SeqCst);
        prune_at(
            cache,
            projects,
            PruneOptions {
                policy: RetentionPolicy::default(),
                apply: true,
                now: SystemTime::now() + Duration::from_secs(86401),
                references: unstable_process_references,
            },
        )
        .unwrap()
    }

    fn assert_recheck_preserves_original(projects: &Path, cache: &Path, build: &Path) {
        let before = identity(&build.metadata().unwrap());
        let report = recheck_report(cache, projects);
        assert_eq!(report.removed, 0, "{report:?}");
        assert_eq!(report.errors, 0, "{report:?}");
        assert!(report.recovery_directories.is_empty());
        assert_eq!(identity(&build.metadata().unwrap()), before);
        assert_eq!(fs::read(build.join("debug/fixture.o")).unwrap(), b"keep");
        assert_eq!(RECHECKS.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn predelete_failure_restores_exact_original_root() {
        let (_temp, projects, cache, build) = create_recheck_fixture();
        assert_recheck_preserves_original(&projects, &cache, &build);
    }
}
