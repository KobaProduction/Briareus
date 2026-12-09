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
fn open_child_guarded(parent: &File, path: &Path, flags: i32, forbid_mounts: bool) -> Result<File> {
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    ensure!(
        !path.is_absolute() && path.components().all(|c| matches!(c, Component::Normal(_))),
        "invalid cache child path"
    );
    let path = c_path(path.as_os_str())?;
    let how = OpenHow {
        flags: (flags | libc::O_CLOEXEC | libc::O_NOFOLLOW) as u64,
        mode: 0,
        // Allow the one validated Server SSD mount at the canonical cache root;
        // never allow mount crossings inside its cleanup tree.
        // RESOLVE_NO_MAGICLINKS | RESOLVE_NO_SYMLINKS | RESOLVE_BENEATH
        resolve: 0x02 | 0x04 | 0x08 | if forbid_mounts { 0x01 } else { 0 },
    };
    // SAFETY: the live directory fd, NUL-terminated name and initialized
    // kernel ABI structure remain valid during this syscall.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            path.as_ptr(),
            &how,
            std::mem::size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: openat2 returned a new owned fd.
    Ok(unsafe { File::from_raw_fd(fd as i32) })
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
fn missing_owner(projects: &Path, owner: &Path) -> bool {
    let Ok(relative) = owner.strip_prefix(projects) else {
        return false;
    };
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return false;
    }
    // Check every existing ancestor; do not treat a broken symlink,
    // permission failure or non-directory component as a deleted workspace.
    let mut path = projects.to_path_buf();
    for component in relative.components() {
        path.push(component);
        match path.symlink_metadata() {
            Ok(meta) if meta.is_dir() => {
                if path.canonicalize().ok().as_ref() != Some(&path) {
                    return false;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return true,
            _ => return false,
        }
    }
    false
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
    fn visit(&mut self, dir: &File, depth: usize) -> Result<()> {
        ensure!(depth <= MAX_DEPTH, "cache tree too deep");
        for entry in dir_entries(dir)? {
            let entry = entry?;
            self.entries += 1;
            ensure!(self.entries <= MAX_TREE_ENTRIES, "cache tree too large");
            let name = PathBuf::from(entry.file_name());
            let file = open_child(dir, &name, libc::O_PATH)?;
            let meta = file.metadata()?;
            ensure!(
                old(meta.modified()?, self.now, self.retention),
                "recent cache activity"
            );
            ensure!(
                meta.is_dir() || meta.is_file(),
                "unexpected cache entry type"
            );
            if self.inodes.insert(identity(&meta)) {
                self.bytes = self.bytes.saturating_add(meta.blocks().saturating_mul(512));
            }
            if meta.is_dir() {
                let child = open_child(dir, &name, libc::O_RDONLY | libc::O_DIRECTORY)?;
                ensure!(
                    identity(&child.metadata()?) == identity(&meta),
                    "cache entry changed"
                );
                self.visit(&child, depth + 1)?;
            } else if name == Path::new(".cargo-lock") {
                let native = open_child(dir, &name, libc::O_RDWR | libc::O_NONBLOCK)?;
                ensure!(
                    identity(&native.metadata()?) == identity(&meta),
                    "native lock changed"
                );
                lock(&native)?;
                self.locks.push(native);
            }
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

fn maps_reference(path: &Path, inodes: &HashSet<Inode>) -> Result<bool> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    for line in BufReader::new(file).lines() {
        let line = line?;
        let mut fields = line.split_whitespace();
        let Some(device) = fields.nth(3) else {
            continue;
        };
        let Some(inode) = fields.next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        if inode == 0 {
            continue;
        }
        let Some((major, minor)) = device.split_once(':') else {
            continue;
        };
        let dev = libc::makedev(
            u32::from_str_radix(major, 16)?,
            u32::from_str_radix(minor, 16)?,
        );
        if inodes.contains(&(dev, inode)) {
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
    let own = std::process::id();
    for name in ["cwd", "exe", "root"] {
        if references(fs::metadata(process.join(name)), inodes)
            .with_context(|| format!("inspect process {pid} {name}"))?
        {
            return Ok(true);
        }
    }
    for fd in fs::read_dir(process.join("fd"))
        .with_context(|| format!("inspect process {pid} descriptors"))?
    {
        let fd = fd?;
        if pid == own
            && fd
                .file_name()
                .to_str()
                .and_then(|v| v.parse::<i32>().ok())
                .is_some_and(|v| allowed_fds.contains(&v))
        {
            continue;
        }
        if references(fs::metadata(fd.path()), inodes)
            .with_context(|| format!("inspect process {pid} descriptor"))?
        {
            return Ok(true);
        }
    }
    maps_reference(&process.join("maps"), inodes)
        .with_context(|| format!("inspect process {pid} mappings"))
}

// Private cache access is restricted to Server's UID/group. Inspect visible
// same-UID processes including mappings, not only path strings: bind aliases
// and deleted-but-open files share the same inode. Privileged host processes
// outside the Server namespace are not covered by this advisory protocol.
fn scan_processes(inodes: &HashSet<Inode>, allowed_fds: &HashSet<i32>) -> Result<bool> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    for entry in fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|v| v.parse::<u32>().ok())
        else {
            continue;
        };
        let process = entry.path();
        let status = match fs::read_to_string(process.join("status")) {
            Ok(status) => status,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        let owned = status
            .lines()
            .find(|line| line.starts_with("Uid:"))
            .context("missing process UID")?
            .split_whitespace()
            .skip(1)
            .any(|value| value.parse::<u32>().ok() == Some(uid));
        if !owned
            || status.lines().any(|line| {
                line.starts_with("State:") && line.split_whitespace().nth(1) == Some("Z")
            })
        {
            continue;
        }
        match scan_process(&process, pid, inodes, allowed_fds) {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            Err(_) if !process.exists() => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

fn in_use(inodes: &HashSet<Inode>, allowed_fds: &HashSet<i32>) -> Result<bool> {
    // A just-starting/exiting process can be transiently nondumpable. Retry
    // the whole observation a bounded number of times, never ignore a
    // still-inaccessible process or turn an incomplete scan into permission.
    for attempt in 0..3 {
        match scan_processes(inodes, allowed_fds) {
            Err(error)
                if attempt < 2
                    && error.chain().any(|cause| {
                        cause
                            .downcast_ref::<io::Error>()
                            .is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
                    }) =>
            {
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

fn remove_tree(dir: &File, depth: usize, tree: &Tree) -> Result<()> {
    ensure!(depth <= MAX_DEPTH, "cache tree too deep");
    for entry in dir_entries(dir)? {
        let name = entry?.file_name();
        let path = Path::new(&name);
        let file = open_child(dir, path, libc::O_PATH)?;
        let meta = file.metadata()?;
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
        if meta.is_dir() {
            let child = open_child(dir, path, libc::O_RDONLY | libc::O_DIRECTORY)?;
            ensure!(
                identity(&child.metadata()?) == identity(&meta),
                "cache entry changed"
            );
            remove_tree(&child, depth + 1, tree)?;
        }
        // Recheck identity before unlinking, including mount/symlink guard.
        ensure!(
            identity(&open_child(dir, path, libc::O_PATH)?.metadata()?) == identity(&meta),
            "cache entry changed"
        );
        unlink(dir, &name, meta.is_dir())?;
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
impl Pass<'_> {
    fn inspect(
        &self,
        owner_file: &Path,
        key: &str,
        owner: &Owner,
        entry: &mut Entry,
    ) -> Result<()> {
        let lease = open_child(
            self.root,
            &PathBuf::from(format!(".leases/{}.lock", owner.lease_key)),
            libc::O_RDWR | libc::O_NONBLOCK,
        )?;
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
        let relative = owner.build_directory.strip_prefix(self.cache)?;
        let parent = open_child(
            self.root,
            relative.parent().context("missing build parent")?,
            libc::O_RDONLY | libc::O_DIRECTORY,
        )?;
        let name = relative.file_name().context("missing build name")?;
        let dir = open_child(&parent, Path::new(name), libc::O_RDONLY | libc::O_DIRECTORY)?;
        let meta = dir.metadata()?;
        ensure!(
            old(meta.modified()?, self.now, self.retention),
            "recent cache directory"
        );
        let tag = open_child(
            &dir,
            Path::new("CACHEDIR.TAG"),
            libc::O_RDONLY | libc::O_NONBLOCK,
        )?;
        ensure!(tag.metadata()?.is_file(), "missing Cargo cache marker");
        let mut marker = Vec::new();
        (&tag).take(1024).read_to_end(&mut marker)?;
        ensure!(marker.starts_with(TAG), "invalid Cargo cache marker");
        let mut tree = Tree {
            inodes: HashSet::from([identity(&meta)]),
            locks: Vec::new(),
            bytes: meta.blocks().saturating_mul(512),
            now: self.now,
            retention: self.retention,
            entries: 0,
        };
        tree.visit(&dir, 0)?;
        ensure!(!tree.locks.is_empty(), "native Cargo lock not found");
        let allowed_fds = tree
            .locks
            .iter()
            .chain([&dir, &tag])
            .map(AsRawFd::as_raw_fd)
            .collect();
        ensure!(
            !(self.references)(&tree.inodes, &allowed_fds)?,
            "cache in use"
        );
        entry.allocated_bytes = tree.bytes;
        ensure!(
            missing_owner(self.projects, &owner.workspace_root),
            "workspace restored"
        );
        ensure!(
            identity(&open_child(&parent, Path::new(name), libc::O_PATH)?.metadata()?)
                == identity(&meta),
            "build root changed"
        );
        if !self.apply {
            entry.status = "eligible";
            return Ok(());
        }
        let quarantined = format!(".evicting-{key}-{}", uuid::Uuid::new_v4().simple());
        rename_noreplace(&parent, name, OsStr::new(&quarantined))?;
        entry.quarantine = Some(owner.build_directory.with_file_name(&quarantined));
        entry.status = "quarantined";
        let recheck = || -> Result<()> {
            ensure!(
                identity(&open_child(&parent, Path::new(&quarantined), libc::O_PATH)?.metadata()?)
                    == identity(&meta),
                "quarantine identity changed"
            );
            ensure!(
                missing_owner(self.projects, &owner.workspace_root),
                "workspace restored after quarantine"
            );
            ensure!(
                !(self.references)(&tree.inodes, &allowed_fds)?,
                "cache in use after quarantine"
            );
            Ok(())
        };
        if let Err(error) = recheck() {
            // Nothing has been deleted yet. Restore only our own original
            // inode and never replace a newly created workspace build root.
            if open_child(&parent, Path::new(&quarantined), libc::O_PATH)
                .and_then(|f| Ok(identity(&f.metadata()?)))
                .ok()
                == Some(identity(&meta))
                && rename_noreplace(&parent, OsStr::new(&quarantined), name).is_ok()
            {
                entry.quarantine = None;
                entry.status = "skipped";
            }
            return Err(error);
        }
        remove_tree(&dir, 0, &tree)?;
        unlink(&parent, OsStr::new(&quarantined), true)?;
        entry.quarantine = None;
        entry.status = "removed";
        // Keep the tiny ownership and lease records. Reusing the same
        // workspace can recreate its build directory without a lock ABA race.
        Ok(())
    }
}

pub fn prune(
    cache: &Path,
    projects: &Path,
    policy: RetentionPolicy,
    apply: bool,
) -> Result<Report> {
    prune_at(cache, projects, policy, apply, SystemTime::now(), in_use)
}

fn prune_at(
    cache: &Path,
    projects: &Path,
    policy: RetentionPolicy,
    apply: bool,
    now: SystemTime,
    references: ReferenceCheck,
) -> Result<Report> {
    policy.validate()?;
    ensure!(
        cache.canonicalize()? == cache && projects.canonicalize()? == projects,
        "cache and projects must be canonical"
    );
    let workspace = projects.parent().context("missing workspace parent")?;
    ensure!(
        projects == workspace.join("projects") && cache == workspace.join("caches/server/data"),
        "cleanup restricted to canonical Server cache"
    );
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
    let available = free_bytes(&root)?;
    let mut report = Report {
        dry_run: !apply,
        retention_hours: policy.hours,
        scanned: 0,
        eligible: 0,
        removed: 0,
        allocated_bytes: 0,
        available_bytes_before: available,
        available_bytes_after: available,
        below_soft_budget: policy.below_budget(available),
        skipped: 0,
        errors: 0,
        recovery_directories: Vec::new(),
        entries: Vec::new(),
    };
    let owners = match open_child(
        &root,
        Path::new(".owners/cargo"),
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) {
        Ok(owners) => owners,
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(report);
        }
        Err(e) => return Err(e),
    };
    let retention = Duration::from_secs(policy.hours * 3600);
    let pass = Pass {
        root: &root,
        owners: &owners,
        cache,
        projects,
        now,
        retention,
        apply,
        references,
    };
    // Existing owner records are small; do not inventory every active build tree.
    let mut candidates = Vec::new();
    for item in dir_entries(&owners)? {
        let item = item?;
        report.scanned += 1;
        ensure!(
            report.scanned <= MAX_OWNER_RECORDS,
            "too many owner records for one safe pass"
        );
        let name = item.file_name();
        let Some(key) = name.to_str().and_then(|v| v.strip_suffix(".json")) else {
            continue;
        };
        if key.len() != 16 || !key.bytes().all(|v| v.is_ascii_hexdigit()) {
            continue;
        }
        let path = PathBuf::from(&name);
        let Ok((file, owner)) =
            open_child(&owners, &path, libc::O_RDONLY | libc::O_NONBLOCK).and_then(decode_record)
        else {
            report.skipped += 1;
            continue;
        };
        let modified = file.metadata()?.modified()?;
        if owner.version != 1
            || owner.lease_key != lease_key(&owner.workspace_root)
            || build_key(cache, &owner.build_directory).as_deref() != Some(key)
            || !old(modified, now, retention)
            || !missing_owner(projects, &owner.workspace_root)
        {
            report.skipped += 1;
            continue;
        }
        if !owner.build_directory.exists() {
            continue;
        }
        candidates.push((modified, path, key.to_owned(), owner));
    }
    candidates.sort_by_key(|(modified, _, _, _)| *modified);
    // Inspect beyond the deletion limit so a busy oldest root does
    // not block the rest. Rotate very large candidate inventories.
    if candidates.len() > MAX_INSPECTED_ROOTS {
        let hour = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            / 3600;
        let windows = candidates.len().div_ceil(MAX_INSPECTED_ROOTS);
        let shift = (hour as usize % windows) * MAX_INSPECTED_ROOTS;
        candidates.rotate_left(shift);
    }
    for (_, path, key, owner) in candidates.into_iter().take(MAX_INSPECTED_ROOTS) {
        if report.eligible >= policy.batch {
            break;
        }
        let mut entry = Entry {
            build_directory: owner.build_directory.clone(),
            status: "skipped",
            allocated_bytes: 0,
            quarantine: None,
            reason: None,
        };
        match pass.inspect(&path, &key, &owner, &mut entry) {
            Ok(()) => {
                report.eligible += 1;
                report.removed += usize::from(entry.status == "removed");
                report.allocated_bytes =
                    report.allocated_bytes.saturating_add(entry.allocated_bytes);
            }
            Err(error) => {
                entry.reason = Some(format!("{error:#}"));
                if entry.quarantine.is_some() {
                    report.errors += 1;
                    report.eligible += 1;
                } else {
                    report.skipped += 1;
                }
            }
        }
        report.entries.push(entry);
    }
    // A previous interrupted pass may have left an isolated root. Report
    // it for explicit recovery; never automatically resume unknown deletion.
    if let Ok(builds) = open_child(
        &root,
        Path::new("builds/cargo"),
        libc::O_RDONLY | libc::O_DIRECTORY,
    ) {
        for prefix in dir_entries(&builds)? {
            let prefix = prefix?;
            let name = prefix.file_name();
            if name.as_bytes().len() != 2 || !name.as_bytes().iter().all(u8::is_ascii_hexdigit) {
                continue;
            }
            let Ok(dir) = open_child(
                &builds,
                Path::new(&name),
                libc::O_RDONLY | libc::O_DIRECTORY,
            ) else {
                continue;
            };
            for item in dir_entries(&dir)? {
                let item = item?;
                if item.file_name().as_bytes().starts_with(b".evicting-") {
                    report.recovery_directories.push(
                        cache
                            .join("builds/cargo")
                            .join(&name)
                            .join(item.file_name()),
                    );
                }
            }
        }
    }
    report.available_bytes_after = free_bytes(&root)?;
    report.below_soft_budget = policy.below_budget(report.available_bytes_after);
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
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let workspace = root.path().canonicalize().unwrap();
            let projects = workspace.join("projects");
            let project = projects.join("example");
            let cache = workspace.join("caches/server/data");
            let build = cache.join("builds/cargo/ab/0123456789abcd");
            fs::create_dir_all(&project).unwrap();
            fs::create_dir_all(build.join("debug/deps")).unwrap();
            fs::create_dir_all(cache.join(".leases")).unwrap();
            let lease = cache
                .join(".leases")
                .join(format!("{}.lock", lease_key(&project)));
            fs::write(&lease, b"").unwrap();
            fs::write(build.join("CACHEDIR.TAG"), TAG).unwrap();
            fs::write(build.join("debug/.cargo-lock"), b"").unwrap();
            fs::write(build.join("debug/deps/fixture.o"), b"reproducible artifact").unwrap();
            record(&cache, &project, &build, true).unwrap();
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
                RetentionPolicy::default(),
                apply,
                SystemTime::now() + Duration::from_secs(86401),
                self_references,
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

    #[test]
    fn only_old_registered_orphan_is_removed_after_preview() {
        let f = Fixture::new();
        // An equally old, active owner is not deletion authority.
        assert_eq!(f.age(true).removed, 0);
        f.assert_preserved();
        f.orphan();
        assert_eq!(
            prune(&f.cache, &f.projects, RetentionPolicy::default(), true)
                .unwrap()
                .removed,
            0
        );
        let preview = f.age(false);
        assert_eq!(preview.eligible, 1, "{preview:?}");
        assert_eq!(preview.removed, 0);
        assert!(preview.allocated_bytes > 0);
        f.assert_preserved();
        let legacy = f.cache.join("builds/cargo/ff/1234567890abcd");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("CACHEDIR.TAG"), TAG).unwrap();
        fs::write(legacy.join("old.o"), b"unclassified").unwrap();
        let removed = f.age(true);
        assert_eq!(removed.removed, 1, "{removed:?}");
        assert!(!f.build.exists());
        assert!(legacy.join("old.o").is_file());
        assert!(f.lease.is_file(), "do not unlink shared lock inode");
        assert_eq!(f.age(true).removed, 0);
    }

    #[test]
    fn lease_native_lock_and_open_artifact_each_block_eviction() {
        let f = Fixture::new();
        f.orphan();
        for path in [&f.lease, &f.build.join("debug/.cargo-lock")] {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
            lock(&file).unwrap();
            let report = f.age(true);
            assert_eq!(report.removed, 0, "{report:?}");
            f.assert_preserved();
            drop(file);
        }
        let reader = File::open(f.build.join("debug/deps/fixture.o")).unwrap();
        let report = f.age(true);
        assert_eq!(report.removed, 0, "{report:?}");
        assert!(
            report
                .entries
                .iter()
                .any(|e| e.reason.as_deref() == Some("cache in use")),
            "{report:?}"
        );
        f.assert_preserved();
        drop(reader);
        assert_eq!(f.age(true).removed, 1);
    }

    #[test]
    fn symlink_ambiguous_owner_invalid_marker_and_missing_lock_fail_closed() {
        let f = Fixture::new();
        f.orphan();
        let outside = f._root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"unique").unwrap();
        symlink(&outside, &f.project).unwrap();
        assert_eq!(f.age(true).removed, 0);
        fs::remove_file(&f.project).unwrap();
        symlink(&outside, f.build.join("debug/escape")).unwrap();
        assert_eq!(f.age(true).removed, 0);
        f.assert_preserved();
        fs::remove_file(f.build.join("debug/escape")).unwrap();
        fs::write(f.build.join("CACHEDIR.TAG"), b"not a cache").unwrap();
        assert_eq!(f.age(true).removed, 0);
        fs::write(f.build.join("CACHEDIR.TAG"), TAG).unwrap();
        fs::remove_file(f.build.join("debug/.cargo-lock")).unwrap();
        assert_eq!(f.age(true).removed, 0);
        f.assert_preserved();
        assert_eq!(fs::read(outside.join("keep")).unwrap(), b"unique");
    }

    #[test]
    fn records_and_root_boundaries_are_checked_before_delete() {
        let f = Fixture::new();
        f.orphan();
        let record_path = f.cache.join(".owners/cargo/ab0123456789abcd.json");
        let mut owner: Owner = serde_json::from_slice(&fs::read(&record_path).unwrap()).unwrap();
        owner.lease_key = "wrong".into();
        fs::write(&record_path, serde_json::to_vec(&owner).unwrap()).unwrap();
        assert_eq!(f.age(true).removed, 0);
        f.assert_preserved();
        assert!(
            prune(
                &f.cache,
                &f.projects,
                RetentionPolicy {
                    hours: 23,
                    batch: 1,
                    ..RetentionPolicy::default()
                },
                true
            )
            .is_err()
        );
        let alias = f._root.path().join("alias");
        symlink(&f.cache, &alias).unwrap();
        assert!(prune(&alias, &f.projects, RetentionPolicy::default(), true).is_err());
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

    #[test]
    fn predelete_failure_restores_exact_original_root() {
        static CHECKS: AtomicUsize = AtomicUsize::new(0);
        fn references(_: &HashSet<Inode>, _: &HashSet<i32>) -> Result<bool> {
            if CHECKS.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(false)
            } else {
                anyhow::bail!("fixture process observation became unavailable")
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().canonicalize().unwrap();
        let projects = workspace.join("projects");
        let project = projects.join("removed");
        let cache = workspace.join("caches/server/data");
        let build = cache.join("builds/cargo/ab/0123456789abcd");
        fs::create_dir_all(&projects).unwrap();
        fs::create_dir_all(build.join("debug")).unwrap();
        fs::create_dir_all(cache.join(".leases")).unwrap();
        fs::write(
            cache
                .join(".leases")
                .join(format!("{}.lock", lease_key(&project))),
            b"",
        )
        .unwrap();
        fs::write(build.join("CACHEDIR.TAG"), TAG).unwrap();
        fs::write(build.join("debug/.cargo-lock"), b"").unwrap();
        fs::write(build.join("debug/fixture.o"), b"keep").unwrap();
        record(&cache, &project, &build, true).unwrap();
        let before = identity(&build.metadata().unwrap());
        let report = prune_at(
            &cache,
            &projects,
            RetentionPolicy::default(),
            true,
            SystemTime::now() + Duration::from_secs(86401),
            references,
        )
        .unwrap();
        assert_eq!(report.removed, 0, "{report:?}");
        assert_eq!(report.errors, 0, "{report:?}");
        assert!(report.recovery_directories.is_empty());
        assert_eq!(identity(&build.metadata().unwrap()), before);
        assert_eq!(fs::read(build.join("debug/fixture.o")).unwrap(), b"keep");
        assert_eq!(CHECKS.load(Ordering::SeqCst), 2);
    }
}
