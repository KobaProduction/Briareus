//! Durable V1 job records, bounded log output and PTY-backed process jobs.
use crate::rejection::{RequestRejected, require_request};
use crate::{
    process::{
        ProcessGroup, ProcessRuntime, Slot, bounded_seconds, return_code, rounded, terminate,
    },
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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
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
struct PreparedJob {
    request: StartRequest,
    workspace_id: String,
    cwd: PathBuf,
    budget: Duration,
    command: tokio::process::Command,
    reader: Arc<AsyncFd<OwnedFd>>,
    master: Option<Arc<AsyncFd<OwnedFd>>>,
}

type AsyncReadFd = Arc<AsyncFd<OwnedFd>>;
type PipeEnds = (AsyncReadFd, OwnedFd);
type JobIo = (AsyncReadFd, Option<AsyncReadFd>);

struct LaunchedJob {
    record: Record,
    budget: Duration,
    child: tokio::process::Child,
    group: ProcessGroup,
    reader: Arc<AsyncFd<OwnedFd>>,
    master: Option<Arc<AsyncFd<OwnedFd>>>,
    log: File,
    slot: Slot,
}

struct JobMonitor {
    jobs: Jobs,
    start: LaunchedJob,
    cancellation: mpsc::Receiver<Duration>,
    events: Arc<JobEvents>,
}

struct JobOutcome {
    status: Result<std::process::ExitStatus>,
    timed_out: bool,
}

impl Record {
    fn started(plan: &PreparedJob, id: String, pid: i32, log_path: PathBuf) -> Self {
        let time = now();
        Self {
            job_id: id,
            workspace_id: plan.workspace_id.clone(),
            command: plan.request.command.clone(),
            cwd: plan.cwd.to_string_lossy().into_owned(),
            interactive: plan.request.interactive,
            label: plan.request.label.clone(),
            state: "running".into(),
            created_at: time,
            started_at: time,
            pid: Some(pid),
            log_path,
            timeout_seconds: plan.budget.as_secs_f64(),
            ..Self::default()
        }
    }

    fn complete(&mut self, outcome: JobOutcome, incomplete: bool) {
        self.ended_at = Some(now());
        self.exit_code = outcome.status.ok().map(return_code);
        self.signal_number = self.exit_code.filter(|code| *code < 0).map(|code| -code);
        self.state = if outcome.timed_out {
            "timed_out"
        } else if self.state == "cancelling" {
            "cancelled"
        } else if self.exit_code == Some(0) {
            "completed"
        } else {
            "failed"
        }
        .into();
        self.log_truncated |= incomplete;
        self.pid = None;
    }

    fn retention_time(&self) -> f64 {
        self.ended_at.unwrap_or(self.created_at)
    }

    fn expired(&self, cutoff: f64) -> bool {
        !active(&self.state) && self.retention_time() <= cutoff
    }

    fn output_bytes(&self) -> u64 {
        fs::metadata(&self.log_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0)
    }

    fn public(&self) -> Value {
        json!({
            "job_id":self.job_id, "workspace_id":self.workspace_id,
            "label":self.label, "command":self.command, "cwd":self.cwd,
            "interactive":self.interactive, "state":self.state, "pid":self.pid,
            "exit_code":self.exit_code, "signal":self.signal_number,
            "created_at":timestamp(self.created_at), "started_at":timestamp(self.started_at),
            "ended_at":self.ended_at.and_then(timestamp),
            "duration_seconds":rounded(self.ended_at.unwrap_or_else(now)-self.started_at),
            "output_bytes":self.output_bytes(),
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

enum OutputSnapshot {
    Ready {
        record: Box<Record>,
        size: u64,
        file: File,
    },
    Pending(watch::Receiver<()>),
}

impl OutputSnapshot {
    fn page(record: Record, size: u64, mut file: File, cursor: u64, limit: usize) -> Result<Value> {
        // Read outside the registry lock; an opened file survives retention deletion.
        file.seek(SeekFrom::Start(cursor))?;
        let mut data = Vec::new();
        file.take((limit as u64).min(size - cursor))
            .read_to_end(&mut data)?;
        let next = cursor + data.len() as u64;
        Ok(json!({
            "job_id":record.job_id,"cursor":cursor,"next_cursor":next,
            "output":String::from_utf8_lossy(&data),"total_output_bytes":size,
            "state":record.state,"eof":!active(&record.state) && next>=size,
            "output_truncated":record.log_truncated
        }))
    }
}

struct LogContext {
    jobs: Jobs,
    id: String,
    limit: u64,
    events: Arc<JobEvents>,
}

struct LogDrain {
    fd: Arc<AsyncFd<OwnedFd>>,
    log: tokio::fs::File,
    stop: oneshot::Receiver<()>,
    context: LogContext,
    total: u64,
    truncated: bool,
    buffer: [u8; 65536],
}

fn read_descriptor(fd: &impl AsRawFd, bytes: &mut [u8]) -> io::Result<usize> {
    // SAFETY: the owned descriptor and writable buffer remain valid for this syscall.
    let count = unsafe { libc::read(fd.as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
    if count < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(count as usize)
    }
}

impl LogDrain {
    fn new(
        fd: Arc<AsyncFd<OwnedFd>>,
        log: File,
        context: LogContext,
        stop: oneshot::Receiver<()>,
    ) -> Self {
        Self {
            fd,
            log: tokio::fs::File::from_std(log),
            stop,
            context,
            total: 0,
            truncated: false,
            buffer: [0; 65536],
        }
    }

    async fn read_chunk(&mut self) -> Result<Option<usize>> {
        loop {
            let mut ready = tokio::select! {
                biased;
                _ = &mut self.stop => return Ok(None),
                ready = self.fd.readable() => ready?,
            };
            let read = ready.try_io(|fd| read_descriptor(fd, &mut self.buffer));
            drop(ready);
            match read {
                Err(_) => continue,
                Ok(Err(error)) if error.raw_os_error() == Some(libc::EIO) => return Ok(Some(0)),
                Ok(result) => return Ok(Some(result?)),
            }
        }
    }

    async fn publish_truncation(&mut self) -> Result<()> {
        self.truncated = true;
        let jobs = self.context.jobs.clone();
        let id = self.context.id.clone();
        tokio::task::spawn_blocking(move || jobs.mark_log_truncated(&id)).await??;
        Ok(())
    }

    async fn append(&mut self, length: usize) -> Result<()> {
        let copy = length.min(self.context.limit.saturating_sub(self.total) as usize);
        if copy > 0 {
            self.log.write_all(&self.buffer[..copy]).await?;
            // Only notify after pending Tokio writes become reader-visible.
            self.log.flush().await?;
            self.total += copy as u64;
        }
        if copy != length && !self.truncated {
            self.publish_truncation().await?;
        }
        if copy > 0 {
            self.context.events.output.send_replace(());
        }
        Ok(())
    }

    async fn run(mut self) -> Result<bool> {
        let drained = loop {
            match self.read_chunk().await? {
                None => break false,
                Some(0) => break true,
                Some(length) => self.append(length).await?,
            }
        };
        self.log.sync_all().await?;
        Ok(drained)
    }
}

async fn wait_for_job(
    child: &mut tokio::process::Child,
    group: &ProcessGroup,
    budget: Duration,
    mut cancellation: mpsc::Receiver<Duration>,
) -> JobOutcome {
    tokio::select! {
        status = timeout(budget, child.wait()) => match status {
            Ok(status) => JobOutcome {
                status: status.map_err(anyhow::Error::from), timed_out: false,
            },
            Err(_) => JobOutcome {
                status: terminate(child, group, Duration::from_secs(2)).await, timed_out: true,
            },
        },
        grace = cancellation.recv() => JobOutcome {
            status: terminate(child, group,
                grace.unwrap_or(Duration::from_secs(1))).await,
            timed_out: false,
        },
    }
}

async fn await_drain(
    reader: &mut tokio::task::JoinHandle<Result<bool>>,
    stop: oneshot::Sender<()>,
) -> bool {
    let result = match timeout(Duration::from_secs(2), &mut *reader).await {
        Ok(result) => result,
        Err(_) => {
            // Stop at the next descriptor wait, never abort an in-flight write.
            let _ = stop.send(());
            reader.await
        }
    };
    !matches!(result, Ok(Ok(true)))
}

struct JobCompletion {
    jobs: Jobs,
    id: String,
    outcome: JobOutcome,
    incomplete: bool,
    slot: Slot,
    events: Arc<JobEvents>,
}

impl JobCompletion {
    async fn persist_and_notify(self) {
        let JobCompletion {
            jobs,
            id,
            outcome,
            incomplete,
            slot,
            events,
        } = self;
        let result =
            tokio::task::spawn_blocking(move || jobs.finish_job(&id, outcome, incomplete, slot))
                .await;
        if !matches!(result, Ok(Ok(()))) {
            eprintln!("Server job final metadata could not be persisted");
        }
        // Completion events follow durable metadata, log drain and slot release.
        events.finish();
    }
}

struct ProcessObservation<'a> {
    child: &'a mut tokio::process::Child,
    group: &'a ProcessGroup,
    budget: Duration,
    cancellation: mpsc::Receiver<Duration>,
    reader: &'a mut tokio::task::JoinHandle<Result<bool>>,
    stop: oneshot::Sender<()>,
}

struct JobPipeline {
    jobs: Jobs,
    id: String,
    events: Arc<JobEvents>,
    child: tokio::process::Child,
    group: ProcessGroup,
    budget: Duration,
    cancellation: mpsc::Receiver<Duration>,
    reader: tokio::task::JoinHandle<Result<bool>>,
    stop: oneshot::Sender<()>,
    slot: Slot,
}

struct JobFinalizer {
    jobs: Jobs,
    id: String,
    events: Arc<JobEvents>,
    slot: Slot,
}

impl JobFinalizer {
    async fn finalize(self, outcome: JobOutcome, incomplete: bool) {
        JobCompletion {
            jobs: self.jobs,
            id: self.id,
            outcome,
            incomplete,
            slot: self.slot,
            events: self.events,
        }
        .persist_and_notify()
        .await;
    }
}

impl JobPipeline {
    fn launch_log(
        descriptor: Arc<AsyncFd<OwnedFd>>,
        log: File,
        context: LogContext,
    ) -> (tokio::task::JoinHandle<Result<bool>>, oneshot::Sender<()>) {
        let (stop, receiver) = oneshot::channel();
        let reader = tokio::spawn(LogDrain::new(descriptor, log, context, receiver).run());
        (reader, stop)
    }

    fn launch(
        start: LaunchedJob,
        context: LogContext,
        jobs: Jobs,
        events: Arc<JobEvents>,
        cancellation: mpsc::Receiver<Duration>,
    ) -> Self {
        let id = start.record.job_id.clone();
        let (reader, stop) = Self::launch_log(start.reader, start.log, context);
        Self {
            jobs,
            id,
            events,
            child: start.child,
            group: start.group,
            budget: start.budget,
            cancellation,
            reader,
            stop,
            slot: start.slot,
        }
    }

    async fn finish(mut self) {
        let finalizer = JobFinalizer {
            jobs: self.jobs,
            id: self.id,
            slot: self.slot,
            events: self.events,
        };
        let (outcome, incomplete) = JobMonitor::observe_process(ProcessObservation {
            child: &mut self.child,
            group: &self.group,
            budget: self.budget,
            cancellation: self.cancellation,
            reader: &mut self.reader,
            stop: self.stop,
        })
        .await;
        finalizer.finalize(outcome, incomplete).await;
    }
}

impl JobMonitor {
    fn log_context(&self, id: &str) -> LogContext {
        LogContext {
            limit: self.jobs.runtime.settings.max_job_log_bytes,
            jobs: self.jobs.clone(),
            id: id.into(),
            events: self.events.clone(),
        }
    }

    async fn observe_process(phase: ProcessObservation<'_>) -> (JobOutcome, bool) {
        let outcome =
            wait_for_job(phase.child, phase.group, phase.budget, phase.cancellation).await;
        phase.group.finish().await;
        let incomplete = await_drain(phase.reader, phase.stop).await;
        (outcome, incomplete)
    }

    fn start_pipeline(self) -> JobPipeline {
        let id = self.start.record.job_id.clone();
        let context = self.log_context(&id);
        JobPipeline::launch(
            self.start,
            context,
            self.jobs,
            self.events,
            self.cancellation,
        )
    }

    async fn run(self) {
        self.start_pipeline().finish().await;
    }
}

impl Entry {
    fn started(
        record: Record,
        cancel: mpsc::Sender<Duration>,
        master: Option<Arc<AsyncFd<OwnedFd>>>,
        events: Arc<JobEvents>,
    ) -> Self {
        Self {
            record,
            running: Some(Running {
                cancel,
                master,
                events,
            }),
        }
    }

    fn subscribe_output(&self) -> Option<watch::Receiver<()>> {
        self.running
            .as_ref()
            .map(|running| running.events.output.subscribe())
    }

    fn output_snapshot(&self, cursor: u64, deadline: Instant) -> Result<OutputSnapshot> {
        // Subscription and size check remain under the same registry lock.
        let output = self.subscribe_output();
        let size = self.record.output_bytes();
        if size <= cursor && active(&self.record.state) && Instant::now() < deadline {
            return Ok(OutputSnapshot::Pending(
                output.ok_or_else(|| anyhow::anyhow!("job process unavailable"))?,
            ));
        }
        require_request!(
            cursor <= size,
            "cursor {cursor} is beyond retained output size {size}"
        );
        Ok(OutputSnapshot::Ready {
            record: Box::new(self.record.clone()),
            size,
            file: File::open(&self.record.log_path)?,
        })
    }

    fn cancel(&mut self, root: &Path, grace: Duration) -> Result<()> {
        let running = self
            .running
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("job process unavailable"))?;
        if self.record.state != "cancelling" {
            let mut record = self.record.clone();
            record.state = "cancelling".into();
            persist(root, &record)?;
            self.record = record;
            // Persist first, then signal without await to avoid stranded cancellation.
            let _ = running.cancel.try_send(grace);
        }
        Ok(())
    }
}

impl Jobs {
    fn validate_retained_record(record: &Record, item: &fs::DirEntry, id: &str) -> Result<()> {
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
        Ok(())
    }

    fn recover_record(root: &Path, item: &fs::DirEntry, id: &str) -> Result<Record> {
        let mut record: Record =
            serde_json::from_reader(File::open(item.path().join("metadata.json"))?)?;
        Self::validate_retained_record(&record, item, id)?;
        if active(&record.state) {
            record.state = "interrupted".into();
            record.ended_at = Some(now());
            record.pid = None;
            persist(root, &record)?;
        }
        Ok(record)
    }

    fn optional_record(root: &Path, item: &fs::DirEntry, id: &str) -> Option<Record> {
        match Self::recover_record(root, item, id) {
            Ok(record) => Some(record),
            Err(_) => {
                eprintln!("retained Server job could not be loaded");
                None
            }
        }
    }

    fn restore_candidate(root: &Path, item: fs::DirEntry) -> Result<Option<(String, Entry)>> {
        if !item.file_type()?.is_dir() {
            return Ok(None);
        }
        let id = item.file_name().to_string_lossy().into_owned();
        if !valid_id(&id) {
            return Ok(None);
        }
        Ok(Self::optional_record(root, &item, &id).map(|record| {
            (
                id,
                Entry {
                    record,
                    running: None,
                },
            )
        }))
    }

    fn restore_records(root: &Path) -> Result<BTreeMap<String, Entry>> {
        let mut entries = BTreeMap::new();
        for item in fs::read_dir(root)? {
            if let Some((id, entry)) = Self::restore_candidate(root, item?)? {
                entries.insert(id, entry);
            }
        }
        Ok(entries)
    }

    pub fn open(runtime: ProcessRuntime) -> Result<Self> {
        let root = runtime.settings.home.join(".terminal/jobs");
        fs::create_dir_all(&root)?;
        let entries = Self::restore_records(&root)?;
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
    fn matches_filter(record: &Record, workspace_id: &str, state: &str) -> bool {
        (workspace_id.is_empty() || record.workspace_id == workspace_id)
            && (state.is_empty() || record.state == state)
    }

    fn selected_records(&self, workspace_id: &str, state: &str) -> Result<Vec<Record>> {
        Ok(self
            .records()?
            .into_iter()
            .filter(|record| Self::matches_filter(record, workspace_id, state))
            .collect())
    }

    fn job_page(records: &[Record], offset: usize, limit: usize) -> Value {
        let total = records.len();
        let jobs: Vec<_> = records
            .iter()
            .skip(offset)
            .take(limit)
            .map(Record::public)
            .collect();
        json!({"jobs":jobs,"count":jobs.len(),"total":total,"offset":offset,
            "limit":limit,"truncated":offset.saturating_add(jobs.len()) < total})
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
        let records = self.selected_records(workspace_id, state.trim())?;
        Ok(Self::job_page(&records, offset, limit))
    }
    pub async fn start(&self, request: StartRequest, policy: Policy) -> Result<Value> {
        // Setup includes durable metadata and process/PTY creation. A job
        // belongs to the Server once started, not to the requesting observer.
        let jobs = self.clone();
        tokio::task::spawn_blocking(move || jobs.start_inner(request, policy)).await?
    }
    fn job_budget(request: &StartRequest, policy: Policy) -> Result<Duration> {
        bounded_seconds(
            request
                .timeout_seconds
                .unwrap_or(policy.max_job_runtime_seconds as f64),
            policy.max_job_runtime_seconds,
        )
    }

    fn prepare_start(&self, mut request: StartRequest, policy: Policy) -> Result<PreparedJob> {
        let workspace_id = project_identifier(&request.workspace_id)?.to_owned();
        let cwd = self.runtime.cwd(&workspace_id, &request.cwd)?;
        let budget = Self::job_budget(&request, policy)?;
        let mut command = self
            .runtime
            .command(&request.command, &cwd, request.env.take())?;
        let (reader, master) = configure_job_io(&mut command, &request)?;
        Ok(PreparedJob {
            request,
            workspace_id,
            cwd,
            budget,
            command,
            reader,
            master,
        })
    }

    fn launch_prepared(
        &self,
        mut plan: PreparedJob,
        id: String,
        slot: Slot,
    ) -> Result<LaunchedJob> {
        let log_path = self.root.join(&id).join("output.log");
        let log = File::create_new(&log_path)?;
        let child = plan.command.spawn()?;
        let group = ProcessGroup::new(&child)?;
        let record = Record::started(&plan, id, group.pid(), log_path);
        persist(&self.root, &record)?;
        // Parent-side pipe/slave copies must close before reading output.
        drop(plan.command);
        Ok(LaunchedJob {
            record,
            budget: plan.budget,
            child,
            group,
            reader: plan.reader,
            master: plan.master,
            log,
            slot,
        })
    }

    fn launch_job(&self, plan: PreparedJob, slot: Slot) -> Result<LaunchedJob> {
        let id = Uuid::new_v4().simple().to_string();
        let directory = self.root.join(&id);
        fs::create_dir(&directory)?;
        let launched = self.launch_prepared(plan, id, slot);
        if launched.is_err() {
            let _ = fs::remove_dir_all(&directory);
        }
        launched
    }

    fn insert_started(
        &self,
        started: &mut LaunchedJob,
        cancel: mpsc::Sender<Duration>,
        events: Arc<JobEvents>,
    ) -> Result<()> {
        self.lock()?.insert(
            started.record.job_id.clone(),
            Entry::started(
                started.record.clone(),
                cancel,
                started.master.take(),
                events,
            ),
        );
        Ok(())
    }

    fn register_job(&self, mut started: LaunchedJob) -> Result<Value> {
        let result = started.record.public();
        let (cancel, cancellation) = mpsc::channel(1);
        let events = Arc::new(JobEvents::new());
        self.insert_started(&mut started, cancel, events.clone())?;
        tokio::spawn(
            JobMonitor {
                jobs: self.clone(),
                start: started,
                cancellation,
                events,
            }
            .run(),
        );
        Ok(result)
    }

    fn finish_job(
        &self,
        id: &str,
        outcome: JobOutcome,
        incomplete: bool,
        slot: Slot,
    ) -> Result<()> {
        let mut entries = self.lock()?;
        let persisted = if let Some(entry) = entries.get_mut(id) {
            entry.record.complete(outcome, incomplete);
            entry.running = None;
            persist(&self.root, &entry.record)
        } else {
            Ok(())
        };
        // Release admission before unlocking, even on storage failure.
        drop(slot);
        persisted
    }

    fn mark_log_truncated(&self, id: &str) -> Result<()> {
        if let Some(entry) = self.lock()?.get_mut(id) {
            entry.record.log_truncated = true;
            persist(&self.root, &entry.record)?;
        }
        Ok(())
    }

    fn start_inner(&self, request: StartRequest, policy: Policy) -> Result<Value> {
        let prepared = self.prepare_start(request, policy)?;
        let slot = self
            .runtime
            .admission
            .acquire(policy.max_concurrent_processes)?;
        self.register_job(self.launch_job(prepared, slot)?)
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
        entry.cancel(&self.root, grace)?;
        Ok(None)
    }
    fn read_limit(&self, requested: Option<usize>) -> usize {
        let maximum = self.runtime.settings.max_job_read_bytes;
        requested
            .filter(|size| *size != 0)
            .unwrap_or(maximum)
            .min(maximum)
    }

    async fn read_observation(
        &self,
        id: &str,
        cursor: u64,
        limit: usize,
        deadline: Instant,
    ) -> Result<Observation> {
        let jobs = self.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || jobs.observe_output(&id, cursor, limit, deadline))
            .await?
    }

    pub async fn read(
        &self,
        id: &str,
        cursor: u64,
        max_bytes: Option<usize>,
        wait: f64,
    ) -> Result<Value> {
        require_request!(wait.is_finite(), "wait timeout must be finite");
        let limit = self.read_limit(max_bytes);
        let deadline = Instant::now() + Duration::from_secs_f64(wait.clamp(0.0, 30.0));
        loop {
            match self.read_observation(id, cursor, limit, deadline).await? {
                Observation::Ready(value) => return Ok(value),
                Observation::Pending(mut output) => {
                    // New retained bytes, completion, or deadline trigger the next read.
                    let _ = timeout_at(deadline, output.changed()).await;
                }
            }
        }
    }
    fn output_snapshot(&self, id: &str, cursor: u64, deadline: Instant) -> Result<OutputSnapshot> {
        let entries = self.lock()?;
        Self::lookup(&entries, id)?.output_snapshot(cursor, deadline)
    }

    fn observe_output(
        &self,
        id: &str,
        cursor: u64,
        limit: usize,
        deadline: Instant,
    ) -> Result<Observation> {
        match self.output_snapshot(id, cursor, deadline)? {
            OutputSnapshot::Ready { record, size, file } => Ok(Observation::Ready(
                OutputSnapshot::page(*record, size, file, cursor, limit)?,
            )),
            OutputSnapshot::Pending(output) => Ok(Observation::Pending(output)),
        }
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
    fn cleanup_candidates(&self, hours: u64, limit: usize) -> Result<Vec<Record>> {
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
            .filter(|record| record.expired(cutoff))
            .collect();
        records.sort_by(|a, b| a.retention_time().total_cmp(&b.retention_time()));
        records.truncate(limit);
        Ok(records)
    }

    fn cleanup_selected(&self, ids: &[String], dry_run: bool) -> Result<(u64, u64)> {
        let mut candidate_bytes = 0;
        let mut freed_bytes = 0;
        for id in ids {
            candidate_bytes += tree_size(&self.root.join(id))?;
            if !dry_run {
                freed_bytes += self.delete(id, "retention_expired")?["freed_bytes"]
                    .as_u64()
                    .unwrap_or(0);
            }
        }
        Ok((candidate_bytes, freed_bytes))
    }

    pub fn cleanup(&self, hours: u64, dry_run: bool, limit: usize) -> Result<Value> {
        let records = self.cleanup_candidates(hours, limit)?;
        let ids: Vec<_> = records.iter().map(|record| record.job_id.clone()).collect();
        let (candidate_bytes, freed_bytes) = self.cleanup_selected(&ids, dry_run)?;
        Ok(json!({"dry_run":dry_run,"older_than_hours":hours,
            "job_ids":ids,"count":ids.len(),"candidate_bytes":candidate_bytes,
            "freed_bytes":freed_bytes,"reason":"retention_expired"}))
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
fn attach_terminal(command: &mut tokio::process::Command, request: &StartRequest) -> Result<JobIo> {
    let (master, slave) = pty(request.cols, request.rows)?;
    command
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave));
    // SAFETY: fd 0 is the configured slave after setsid; ioctl is a
    // direct syscall, without locks or allocations in the child.
    unsafe {
        command.pre_exec(|| {
            if libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok((master.clone(), Some(master)))
}

fn attach_pipe(command: &mut tokio::process::Command) -> Result<JobIo> {
    let (reader, writer) = pipe()?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(writer.try_clone()?))
        .stderr(Stdio::from(writer));
    Ok((reader, None))
}

fn configure_job_io(
    command: &mut tokio::process::Command,
    request: &StartRequest,
) -> Result<JobIo> {
    if request.interactive {
        attach_terminal(command, request)
    } else {
        attach_pipe(command)
    }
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
fn pipe() -> Result<PipeEnds> {
    let (reader, writer) = std::io::pipe()?;
    Ok((nonblocking(reader.into())?, writer.into()))
}
fn allocate_pty() -> Result<(OwnedFd, OwnedFd)> {
    let mut master = -1;
    let mut slave = -1;
    // SAFETY: pointers refer to writable fd integers; no optional termios.
    let result = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: openpty returned new descriptors and ownership transfers here.
    Ok(unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) })
}

fn mark_pty_close_on_exec(fd: &OwnedFd) -> Result<()> {
    // SAFETY: fcntl owns the live descriptor; only close-on-exec flag changes.
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}

fn pty(cols: u16, rows: u16) -> Result<PipeEnds> {
    let (master, slave) = allocate_pty()?;
    mark_pty_close_on_exec(&master)?;
    mark_pty_close_on_exec(&slave)?;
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
