//! Durable V1 job records, bounded log output and PTY-backed process jobs.
use crate::rejection::{RequestRejected, require_request};
use crate::{
    process::{ProcessGroup, ProcessRuntime, bounded_seconds, return_code, rounded, terminate},
    settings::Policy,
    workspace::project_identifier,
};
use anyhow::{Result, ensure};
use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncWriteExt, unix::AsyncFd},
    sync::{mpsc, oneshot, watch},
    time::{Instant, timeout, timeout_at},
};
use uuid::Uuid;

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
fn timestamp(seconds: f64) -> Option<String> {
    if !seconds.is_finite() {
        return None;
    }
    let whole = seconds.floor();
    DateTime::from_timestamp(whole as i64, ((seconds - whole) * 1e9) as u32)
        .map(|t| t.to_rfc3339_opts(SecondsFormat::Micros, false))
}
fn active(state: &str) -> bool {
    matches!(state, "running" | "cancelling")
}
fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub job_id: String,
    pub workspace_id: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub label: String,
    pub state: String,
    pub created_at: f64,
    pub started_at: f64,
    pub ended_at: Option<f64>,
    pub exit_code: Option<i32>,
    pub signal_number: Option<i32>,
    pub pid: Option<i32>,
    pub log_path: PathBuf,
    #[serde(default)]
    pub log_truncated: bool,
    #[serde(default)]
    pub timeout_seconds: f64,
}
impl Record {
    fn public(&self) -> Value {
        json!({
            "job_id":self.job_id, "workspace_id":self.workspace_id,
            "label":self.label, "command":self.command, "cwd":self.cwd,
            "interactive":self.interactive, "state":self.state, "pid":self.pid,
            "exit_code":self.exit_code, "signal":self.signal_number,
            "created_at":timestamp(self.created_at), "started_at":timestamp(self.started_at),
            "ended_at":self.ended_at.and_then(timestamp),
            "duration_seconds":rounded(self.ended_at.unwrap_or_else(now)-self.started_at),
            "output_bytes":fs::metadata(&self.log_path).map(|m|m.len()).unwrap_or(0),
            "output_truncated":self.log_truncated, "timeout_seconds":self.timeout_seconds
        })
    }
}
#[derive(Clone)]
struct Running {
    cancel: mpsc::Sender<Duration>,
    master: Option<Arc<AsyncFd<OwnedFd>>>,
    events: Arc<JobEvents>,
}

/// Separate channels keep completion waiters asleep during log writes.
/// A watch receiver records the version even before its first await.
struct JobEvents {
    completion: watch::Sender<()>,
    output: watch::Sender<()>,
}
impl JobEvents {
    fn new() -> Self {
        Self {
            completion: watch::channel(()).0,
            output: watch::channel(()).0,
        }
    }
    fn finish(&self) {
        self.completion.send_replace(());
        self.output.send_replace(());
    }
}

struct Entry {
    record: Record,
    running: Option<Running>,
}

enum Observation {
    Ready(Value),
    Pending(watch::Receiver<()>),
}
#[derive(Clone)]
pub struct Jobs {
    runtime: ProcessRuntime,
    root: PathBuf,
    entries: Arc<Mutex<BTreeMap<String, Entry>>>,
}
#[derive(Deserialize)]
pub struct StartRequest {
    pub workspace_id: String,
    pub command: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
    #[serde(default)]
    pub timeout_seconds: Option<f64>,
}
fn default_cols() -> u16 {
    120
}
fn default_rows() -> u16 {
    40
}

impl Jobs {
    pub fn open(runtime: ProcessRuntime) -> Result<Self> {
        let root = runtime.settings.home.join(".terminal/jobs");
        fs::create_dir_all(&root)?;
        let mut entries = BTreeMap::new();
        for item in fs::read_dir(&root)? {
            let item = item?;
            if !item.file_type()?.is_dir() {
                continue;
            }
            let id = item.file_name().to_string_lossy().into_owned();
            if !valid_id(&id) {
                continue;
            }
            let path = item.path().join("metadata.json");
            let read = || -> Result<Record> {
                let mut record: Record = serde_json::from_reader(File::open(&path)?)?;
                ensure!(
                    record.job_id == id && project_identifier(&record.workspace_id).is_ok(),
                    "invalid stored job identity"
                );
                ensure!(
                    record.log_path == item.path().join("output.log"),
                    "invalid stored job log path"
                );
                ensure!(
                    record.created_at.is_finite() && record.started_at.is_finite(),
                    "invalid stored timestamps"
                );
                if active(&record.state) {
                    record.state = "interrupted".into();
                    record.ended_at = Some(now());
                    record.pid = None;
                    persist(&root, &record)?;
                }
                Ok(record)
            };
            match read() {
                Ok(record) => {
                    entries.insert(
                        id,
                        Entry {
                            record,
                            running: None,
                        },
                    );
                }
                Err(_) => eprintln!("retained Server job could not be loaded"),
            }
        }
        Ok(Self {
            runtime,
            root,
            entries: Arc::new(Mutex::new(entries)),
        })
    }
    fn lock(&self) -> Result<MutexGuard<'_, BTreeMap<String, Entry>>> {
        self.entries
            .lock()
            .map_err(|_| anyhow::anyhow!("job registry unavailable"))
    }
    pub fn runtime(&self) -> &ProcessRuntime {
        &self.runtime
    }
    fn lookup<'a>(entries: &'a BTreeMap<String, Entry>, id: &str) -> Result<&'a Entry> {
        entries
            .get(id.trim())
            .ok_or_else(|| RequestRejected(format!("job not found: {id}")).into())
    }
    pub fn status(&self, id: &str) -> Result<Value> {
        Ok(Self::lookup(&*self.lock()?, id)?.record.public())
    }
    pub fn records(&self) -> Result<Vec<Record>> {
        let mut records: Vec<_> = self.lock()?.values().map(|e| e.record.clone()).collect();
        records.sort_by(|a, b| b.created_at.total_cmp(&a.created_at));
        Ok(records)
    }
    pub fn list(
        &self,
        workspace_id: &str,
        state: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Value> {
        let workspace_id = workspace_id.trim();
        if !workspace_id.is_empty() {
            self.runtime.cwd(workspace_id, "")?;
        }
        require_request!(
            (1..=1000).contains(&limit),
            "limit must be between 1 and 1000"
        );
        let records: Vec<_> = self
            .records()?
            .into_iter()
            .filter(|r| {
                (workspace_id.is_empty() || r.workspace_id == workspace_id)
                    && (state.trim().is_empty() || r.state == state.trim())
            })
            .collect();
        let total = records.len();
        let jobs: Vec<_> = records
            .iter()
            .skip(offset)
            .take(limit)
            .map(Record::public)
            .collect();
        Ok(
            json!({"jobs":jobs, "count":jobs.len(), "total":total, "offset":offset,
            "limit":limit, "truncated":offset.saturating_add(jobs.len()) < total}),
        )
    }
    pub async fn start(&self, request: StartRequest, policy: Policy) -> Result<Value> {
        // Setup includes durable metadata and process/PTY creation. A job
        // belongs to the Server once started, not to the requesting observer.
        let jobs = self.clone();
        tokio::task::spawn_blocking(move || jobs.start_inner(request, policy)).await?
    }
    fn start_inner(&self, request: StartRequest, policy: Policy) -> Result<Value> {
        let workspace_id = project_identifier(&request.workspace_id)?.to_owned();
        let cwd = self.runtime.cwd(&workspace_id, &request.cwd)?;
        let budget = bounded_seconds(
            request
                .timeout_seconds
                .unwrap_or(policy.max_job_runtime_seconds as f64),
            policy.max_job_runtime_seconds,
        )?;
        let mut cmd = self.runtime.command(&request.command, &cwd, request.env)?;
        let (reader, master) = if request.interactive {
            let (master, slave) = pty(request.cols, request.rows)?;
            cmd.stdin(Stdio::from(slave.try_clone()?))
                .stdout(Stdio::from(slave.try_clone()?))
                .stderr(Stdio::from(slave));
            // SAFETY: fd 0 is the configured slave after setsid; ioctl is a
            // direct syscall, with no locks or allocations in the child.
            unsafe {
                cmd.pre_exec(|| {
                    if libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            (master.clone(), Some(master))
        } else {
            let (reader, writer) = pipe()?;
            cmd.stdin(Stdio::null())
                .stdout(Stdio::from(writer.try_clone()?))
                .stderr(Stdio::from(writer));
            (reader, None)
        };
        let slot = self
            .runtime
            .admission
            .acquire(policy.max_concurrent_processes)?;
        let id = Uuid::new_v4().simple().to_string();
        let dir = self.root.join(&id);
        fs::create_dir(&dir)?;
        let log_path = dir.join("output.log");
        let setup = (|| -> Result<_> {
            let log = File::create_new(&log_path)?;
            let child = cmd.spawn()?;
            let group = ProcessGroup::new(&child)?;
            let time = now();
            let record = Record {
                job_id: id.clone(),
                workspace_id,
                command: request.command,
                cwd: cwd.to_string_lossy().into_owned(),
                interactive: request.interactive,
                label: request.label,
                state: "running".into(),
                created_at: time,
                started_at: time,
                ended_at: None,
                exit_code: None,
                signal_number: None,
                pid: Some(group.pid()),
                log_path,
                log_truncated: false,
                timeout_seconds: budget.as_secs_f64(),
            };
            persist(&self.root, &record)?;
            Ok((log, child, group, record))
        })();
        drop(cmd); // Release parent-side pipe/slave copies before awaiting output.
        let (log, mut child, group, record) = match setup {
            Ok(values) => values,
            Err(error) => {
                let _ = fs::remove_dir_all(&dir);
                return Err(error);
            }
        };
        let result = record.public();
        let (cancel, mut cancellation) = mpsc::channel(1);
        let events = Arc::new(JobEvents::new());
        self.lock()?.insert(
            id.clone(),
            Entry {
                record,
                running: Some(Running {
                    cancel,
                    master,
                    events: events.clone(),
                }),
            },
        );
        let jobs = self.clone();
        let max_log = self.runtime.settings.max_job_log_bytes;
        tokio::spawn(async move {
            let (stop_reader, stop) = oneshot::channel();
            let mut reader = tokio::spawn(read_log(
                reader,
                log,
                max_log,
                jobs.clone(),
                id.clone(),
                events.clone(),
                stop,
            ));
            let outcome = tokio::select! {
                status = timeout(budget, child.wait()) => {
                    match status {
                        Ok(status) => (status.map_err(anyhow::Error::from), false),
                        Err(_) => (terminate(&mut child, &group, Duration::from_secs(2)).await, true)
                    }
                }
                grace = cancellation.recv() => {
                    (terminate(&mut child, &group, grace.unwrap_or(Duration::from_secs(1))).await, false)
                }
            };
            group.finish().await;
            let drained = match timeout(Duration::from_secs(2), &mut reader).await {
                Ok(result) => result,
                Err(_) => {
                    // Stop at the next descriptor wait, never abort an
                    // in-flight file write. Join before publishing EOF.
                    let _ = stop_reader.send(());
                    reader.await
                }
            };
            let incomplete = !matches!(drained, Ok(Ok(true)));
            let finalized = tokio::task::spawn_blocking(move || -> Result<()> {
                let mut entries = jobs.lock()?;
                let persisted = if let Some(entry) = entries.get_mut(&id) {
                    let record = &mut entry.record;
                    record.ended_at = Some(now());
                    record.exit_code = outcome.0.ok().map(return_code);
                    record.signal_number =
                        record.exit_code.filter(|code| *code < 0).map(|code| -code);
                    record.state = if outcome.1 {
                        "timed_out"
                    } else if record.state == "cancelling" {
                        "cancelled"
                    } else if record.exit_code == Some(0) {
                        "completed"
                    } else {
                        "failed"
                    }
                    .into();
                    record.log_truncated |= incomplete;
                    record.pid = None;
                    entry.running = None;
                    persist(&jobs.root, record)
                } else {
                    Ok(())
                };
                // Release admission before unlocking even on persistence error.
                drop(slot);
                persisted
            })
            .await;
            if !matches!(finalized, Ok(Ok(()))) {
                eprintln!("Server job final metadata could not be persisted");
            }
            // Publish only after log finalization, metadata and admission release.
            events.finish();
        });
        Ok(result)
    }
    pub async fn wait(&self, id: &str, seconds: f64) -> Result<Value> {
        require_request!(seconds.is_finite(), "wait timeout must be finite");
        let deadline = Instant::now() + Duration::from_secs_f64(seconds.clamp(0.0, 300.0));
        let jobs = self.clone();
        let job_id = id.to_owned();
        let observation =
            tokio::task::spawn_blocking(move || jobs.observe_completion(&job_id, deadline))
                .await??;
        match observation {
            Observation::Ready(value) => Ok(value),
            Observation::Pending(mut completion) => {
                let _ = timeout_at(deadline, completion.changed()).await;
                let jobs = self.clone();
                let id = id.to_owned();
                tokio::task::spawn_blocking(move || jobs.status(&id)).await?
            }
        }
    }
    fn observe_completion(&self, id: &str, deadline: Instant) -> Result<Observation> {
        let entries = self.lock()?;
        let entry = Self::lookup(&entries, id)?;
        if !active(&entry.record.state) || Instant::now() >= deadline {
            return Ok(Observation::Ready(entry.record.public()));
        }
        // Subscribe under the registry lock: a final state transition cannot
        // race past this observer. Log writes never wake this waiter.
        Ok(Observation::Pending(
            entry
                .running
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("job process unavailable"))?
                .events
                .completion
                .subscribe(),
        ))
    }
    pub async fn cancel(&self, id: &str, grace: f64) -> Result<Value> {
        require_request!(grace.is_finite(), "cancel grace must be finite");
        let grace = Duration::from_secs_f64(grace.clamp(0.1, 30.0));
        let jobs = self.clone();
        let job_id = id.to_owned();
        let completed =
            tokio::task::spawn_blocking(move || jobs.request_cancel(&job_id, grace)).await??;
        if let Some(value) = completed {
            return Ok(value);
        }
        self.wait(id, grace.as_secs_f64() + 5.0).await
    }
    fn request_cancel(&self, id: &str, grace: Duration) -> Result<Option<Value>> {
        let mut entries = self.lock()?;
        let entry = entries
            .get_mut(id.trim())
            .ok_or_else(|| RequestRejected(format!("job not found: {id}")))?;
        if !active(&entry.record.state) {
            return Ok(Some(entry.record.public()));
        }
        let running = entry
            .running
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("job process unavailable"))?;
        if entry.record.state != "cancelling" {
            let mut record = entry.record.clone();
            record.state = "cancelling".into();
            persist(&self.root, &record)?;
            entry.record = record;
            // Do not separate the persisted transition from the signal by an
            // await: a disconnected cancellation caller must not strand it.
            let _ = running.cancel.try_send(grace);
        }
        Ok(None)
    }
    pub async fn read(
        &self,
        id: &str,
        cursor: u64,
        max_bytes: Option<usize>,
        wait: f64,
    ) -> Result<Value> {
        require_request!(wait.is_finite(), "wait timeout must be finite");
        let limit = max_bytes
            .filter(|v| *v != 0)
            .unwrap_or(self.runtime.settings.max_job_read_bytes)
            .min(self.runtime.settings.max_job_read_bytes);
        let deadline = Instant::now() + Duration::from_secs_f64(wait.clamp(0.0, 30.0));
        loop {
            let jobs = self.clone();
            let id = id.to_owned();
            let observation = tokio::task::spawn_blocking(move || {
                jobs.observe_output(&id, cursor, limit, deadline)
            })
            .await??;
            match observation {
                Observation::Ready(value) => return Ok(value),
                Observation::Pending(mut output) => {
                    // Only new retained bytes, completion, or the requested
                    // deadline can trigger another read.
                    let _ = timeout_at(deadline, output.changed()).await;
                }
            }
        }
    }
    fn observe_output(
        &self,
        id: &str,
        cursor: u64,
        limit: usize,
        deadline: Instant,
    ) -> Result<Observation> {
        let (record, size, mut file) = {
            let entries = self.lock()?;
            let entry = Self::lookup(&entries, id)?;
            // Subscribe before checking file size. The version covers a write
            // racing the size check, including before the first await.
            let output = entry
                .running
                .as_ref()
                .map(|running| running.events.output.subscribe());
            let record = &entry.record;
            let size = fs::metadata(&record.log_path).map(|m| m.len()).unwrap_or(0);
            if size > cursor || !active(&record.state) || Instant::now() >= deadline {
                require_request!(
                    cursor <= size,
                    "cursor {cursor} is beyond retained output size {size}"
                );
                (record.clone(), size, File::open(&record.log_path)?)
            } else {
                return Ok(Observation::Pending(
                    output.ok_or_else(|| anyhow::anyhow!("job process unavailable"))?,
                ));
            }
        };
        // The opened file stays valid across retention deletion. Reading
        // potentially megabytes must not hold the global job-registry lock.
        file.seek(SeekFrom::Start(cursor))?;
        let mut data = Vec::new();
        file.take((limit as u64).min(size - cursor))
            .read_to_end(&mut data)?;
        let next = cursor + data.len() as u64;
        Ok(Observation::Ready(json!({
            "job_id":record.job_id, "cursor":cursor, "next_cursor":next,
            "output":String::from_utf8_lossy(&data), "total_output_bytes":size,
            "state":record.state, "eof":!active(&record.state) && next>=size,
            "output_truncated":record.log_truncated
        })))
    }
    fn master(&self, id: &str) -> Result<Arc<AsyncFd<OwnedFd>>> {
        let entries = self.lock()?;
        let entry = Self::lookup(&entries, id)?;
        require_request!(entry.record.interactive, "job is not interactive");
        require_request!(
            entry.record.state == "running",
            "interactive job is not running"
        );
        entry
            .running
            .as_ref()
            .and_then(|r| r.master.clone())
            .ok_or_else(|| anyhow::anyhow!("interactive job is not running"))
    }
    pub fn write(&self, id: &str, data: &str) -> Result<Value> {
        let master = self.master(id)?;
        // SAFETY: descriptor is owned for the duration of the write; bytes
        // live for the call and nonblocking mode prevents event-loop stalls.
        let n = unsafe { libc::write(master.as_raw_fd(), data.as_ptr().cast(), data.len()) };
        if n < 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(json!({"job_id":id.trim(), "written_bytes":n}))
    }
    pub fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<Value> {
        let master = self.master(id)?;
        resize(master.as_raw_fd(), cols, rows)?;
        Ok(json!({"job_id":id.trim(),"cols":cols,"rows":rows}))
    }
    pub fn delete(&self, id: &str, reason: &str) -> Result<Value> {
        let mut entries = self.lock()?;
        let entry = Self::lookup(&entries, id)?;
        require_request!(
            !active(&entry.record.state),
            "running jobs must be cancelled before deletion"
        );
        let id = entry.record.job_id.clone();
        let dir = self.root.join(&id);
        let bytes = tree_size(&dir)?;
        match fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        entries.remove(&id);
        Ok(json!({"job_id":id,"deleted":true,"reason":reason,"freed_bytes":bytes}))
    }
    pub fn cleanup(&self, hours: u64, dry_run: bool, limit: usize) -> Result<Value> {
        require_request!(
            (1..=87600).contains(&hours),
            "older_than_hours must be between 1 and 87600"
        );
        require_request!(
            (1..=10000).contains(&limit),
            "limit must be between 1 and 10000"
        );
        let cutoff = now() - (hours * 3600) as f64;
        let mut records: Vec<_> = self
            .records()?
            .into_iter()
            .filter(|r| !active(&r.state) && r.ended_at.unwrap_or(r.created_at) <= cutoff)
            .collect();
        records.sort_by(|a, b| {
            a.ended_at
                .unwrap_or(a.created_at)
                .total_cmp(&b.ended_at.unwrap_or(b.created_at))
        });
        records.truncate(limit);
        let ids: Vec<_> = records.iter().map(|r| r.job_id.clone()).collect();
        let mut candidate_bytes = 0;
        let mut freed_bytes = 0;
        for id in &ids {
            candidate_bytes += tree_size(&self.root.join(id))?;
            if !dry_run {
                freed_bytes += self.delete(id, "retention_expired")?["freed_bytes"]
                    .as_u64()
                    .unwrap_or(0);
            }
        }
        Ok(
            json!({"dry_run":dry_run,"older_than_hours":hours,"job_ids":ids,"count":ids.len(),
            "candidate_bytes":candidate_bytes,"freed_bytes":freed_bytes,"reason":"retention_expired"}),
        )
    }
}
fn persist(root: &Path, record: &Record) -> Result<()> {
    let dir = root.join(&record.job_id);
    let mut temporary = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer_pretty(&mut temporary, record)?;
    temporary.flush()?;
    temporary.as_file().sync_all()?;
    temporary.persist(dir.join("metadata.json"))?;
    Ok(())
}
pub fn tree_size(path: &Path) -> Result<u64> {
    let mut total = 0u64;
    let mut stack = vec![path.to_owned()];
    while let Some(path) = stack.pop() {
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if meta.is_dir() {
            for item in fs::read_dir(path)? {
                stack.push(item?.path());
            }
        } else if meta.is_file() {
            total = total.saturating_add(meta.len());
        }
    }
    Ok(total)
}
fn nonblocking(fd: OwnedFd) -> Result<Arc<AsyncFd<OwnedFd>>> {
    // SAFETY: valid owned descriptor; fcntl modifies its file status flags.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    if flags < 0
        || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0
    {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: OwnedFd has a stable descriptor for the whole registration;
    // it cannot be closed or replaced through a shared reference.
    Ok(Arc::new(unsafe { AsyncFd::register(fd) }.map_err(
        |error| anyhow::anyhow!("could not register job descriptor: {error}"),
    )?))
}
fn pipe() -> Result<(Arc<AsyncFd<OwnedFd>>, OwnedFd)> {
    let (reader, writer) = std::io::pipe()?;
    Ok((nonblocking(reader.into())?, writer.into()))
}
fn pty(cols: u16, rows: u16) -> Result<(Arc<AsyncFd<OwnedFd>>, OwnedFd)> {
    let mut master = -1;
    let mut slave = -1;
    // SAFETY: pointers refer to writable fd integers; no optional termios.
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    } < 0
    {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: openpty returned new descriptors and ownership transfers here.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    for fd in [&master, &slave] {
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
    }
    resize(master.as_raw_fd(), cols, rows)?;
    Ok((nonblocking(master)?, slave))
}
fn resize(fd: i32, cols: u16, rows: u16) -> Result<()> {
    require_request!(
        (1..=1000).contains(&cols) && (1..=1000).contains(&rows),
        "terminal size must be between 1 and 1000"
    );
    let size = libc::winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: ioctl takes a valid winsize pointer for a live terminal fd.
    if unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
async fn read_log(
    fd: Arc<AsyncFd<OwnedFd>>,
    log: File,
    limit: u64,
    jobs: Jobs,
    id: String,
    events: Arc<JobEvents>,
    mut stop: oneshot::Receiver<()>,
) -> Result<bool> {
    let mut log = tokio::fs::File::from_std(log);
    let mut total = 0u64;
    let mut truncated = false;
    let mut buffer = [0u8; 65536];
    let drained = loop {
        let mut ready = tokio::select! {
            biased;
            _ = &mut stop => break false,
            ready = fd.readable() => ready?,
        };
        let read = ready.try_io(|inner| {
            // SAFETY: the owned descriptor and writable buffer remain valid.
            let n =
                unsafe { libc::read(inner.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            if n < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        });
        drop(ready);
        let n = match read {
            Err(_) => continue,
            Ok(Err(e)) if e.raw_os_error() == Some(libc::EIO) => break true, // closed PTY slave
            Ok(result) => result?,
        };
        if n == 0 {
            break true;
        }
        let copy = n.min(limit.saturating_sub(total) as usize);
        if copy != 0 {
            log.write_all(&buffer[..copy]).await?;
            // Tokio File may buffer a pending write. Publish only after the
            // bytes are actually visible to an independent file reader.
            log.flush().await?;
            total += copy as u64;
        }
        if copy != n && !truncated {
            truncated = true;
            let jobs = jobs.clone();
            let id = id.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                if let Some(entry) = jobs.lock()?.get_mut(&id) {
                    entry.record.log_truncated = true;
                    persist(&jobs.root, &entry.record)?;
                }
                Ok(())
            })
            .await??;
        }
        if copy != 0 {
            events.output.send_replace(());
        }
    };
    log.sync_all().await?;
    Ok(drained)
}
