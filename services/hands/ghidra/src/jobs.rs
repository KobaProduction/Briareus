//! Durable one-shot analysis operations. A lost client never authorizes replay.
//! Java has no generic interrupt endpoint; cancellation stops waiting only
//! after dispatch and requires explicit worker recovery for uncertain results.
mod linked_log;
mod queue;
mod review;
use crate::{
    dispatch::NativeRequest,
    engine::{Arguments, EngineError},
    project_analysis::{
        self, ExportContext, Progress, ProjectAnalysisJob, ResumePlan, RunResources,
    },
    projects::{ProjectLease, ProjectPool},
};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    io::{Read, Write},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;
use uuid::Uuid;

const MAX_RECORD: u64 = 16 * 1024 * 1024;
// One-shot RPC results retain their existing contract. Project jobs keep
// structured evidence for up to 512 programs and need a larger checkpoint
// budget. Reserve capacity at admission, rather than silently dropping rows.
const MAX_OUTPUT: usize = 2 * 1024 * 1024;
const MAX_PROJECT_OUTPUT: usize = 6 * 1024 * 1024;
// Linking produces a GUID and (optionally) a service receipt per directed
// pair, in addition to the per-program analysis and export receipts.
const MAX_LINK_OUTPUT: usize = 32 * 1024 * 1024;
// The NDJSON output is escaped once more in the outer JSON record.
const MAX_LINK_RECORD: u64 = MAX_RECORD + 2 * (MAX_LINK_OUTPUT - MAX_PROJECT_OUTPUT) as u64;
const MAX_INPUT: usize = 256 * 1024;
const MAX_READ: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum State {
    #[default]
    Accepted,
    Running,
    Succeeded,
    Partial,
    Failed,
    Cancelled,
    OutcomeUnknown,
}
impl State {
    fn terminal(self) -> bool {
        !matches!(self, Self::Accepted | Self::Running)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    sequence: u64,
    #[serde(default)]
    started_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_operation_id: Option<Uuid>,
    #[serde(default)]
    error_code: Option<String>,
    #[serde(default)]
    retryable: bool,
    #[serde(default)]
    cancel_requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read_plan: Option<queue::ReadPlan>,
    #[serde(skip)]
    restored: bool,
    job_id: Uuid,
    fingerprint: String,
    project_id: String,
    program: String,
    operation: String,
    state: State,
    created_at_ms: u64,
    updated_at_ms: u64,
    worker_index: Option<usize>,
    worker_pid: Option<u32>,
    output: String,
    output_bytes: usize,
    output_sha256: String,
    output_truncated: bool,
    #[serde(default)]
    output_discarded: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    script_source: Option<crate::scripts::ScriptIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_progress: Option<Progress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_spec: Option<ProjectAnalysisJob>,
    /// Frozen historical source + exact selected paths, durably saved before dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dependency_selection: Option<DependencySelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    durable_export: Option<Value>,
    native_termination_confirmed: bool,
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    destination_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transfer_spec: Option<CrossProjectCopyJob>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transfer_progress: Option<Value>,
}
fn output_limit(spec: Option<&ProjectAnalysisJob>) -> usize {
    match spec {
        Some(job) if job.link_guid_candidates => MAX_LINK_OUTPUT,
        Some(_) => MAX_PROJECT_OUTPUT,
        None => MAX_OUTPUT,
    }
}

impl Record {
    fn record_limit(&self) -> u64 {
        if self
            .project_spec
            .as_ref()
            .is_some_and(|job| job.link_guid_candidates)
        {
            MAX_LINK_RECORD
        } else {
            MAX_RECORD
        }
    }

    fn output_budget(&self) -> usize {
        if self.output_discarded {
            0
        } else if self.project_spec.is_some() && self.state.terminal() {
            // Return unused pair capacity at completion. Existing terminal
            // jobs keep their original reservation when the Hand upgrades.
            MAX_PROJECT_OUTPUT.max(self.output.len())
        } else {
            output_limit(self.project_spec.as_ref())
        }
    }

    fn append_project_event(&mut self, event: &Value) -> Result<(), EngineError> {
        let text = serialize_project_event(event)?;
        if self.output.len().saturating_add(text.len()) > output_limit(self.project_spec.as_ref()) {
            return Err(EngineError::CallerRejected(
                "Project checkpoint output capacity reached; prior records retained".into(),
            ));
        }
        self.output.push_str(&text);
        self.output_bytes = self.output.len();
        self.output_sha256 = format!("{:x}", Sha256::digest(self.output.as_bytes()));
        Ok(())
    }

    fn queue_ms(&self) -> u64 {
        self.started_at_ms
            .unwrap_or_else(|| {
                if self.state.terminal() {
                    self.updated_at_ms
                } else {
                    now()
                }
            })
            .saturating_sub(self.created_at_ms)
    }
    fn public(&self) -> Value {
        let mut result = serde_json::to_value(self).expect("serializable record");
        let object = result.as_object_mut().expect("record object");
        object.remove("fingerprint");
        object.remove("output");
        object.remove("read_plan");
        result["restored"] = json!(self.restored);
        result["queue_ms"] = json!(self.queue_ms());

        result["terminal"] = json!(self.state.terminal());
        result["retained_bytes"] = json!(self.output.len());
        result["output_limit_bytes"] = json!(output_limit(self.project_spec.as_ref()));
        result
    }
    fn finish(
        &mut self,
        state: State,
        output: Option<Value>,
        error: Option<String>,
        confirmed: bool,
    ) {
        self.state = state;
        self.updated_at_ms = now();
        self.error = error;
        self.native_termination_confirmed = confirmed;
        if let Some(output) = output {
            let text = serde_json::to_string(&output).expect("serializable native result");
            self.output_bytes = text.len();
            self.output_sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
            let end = char_boundary(&text, MAX_OUTPUT);
            self.output_truncated = end < text.len();
            self.output = text[..end].to_owned();
        }
    }
}

fn char_boundary(text: &str, mut end: usize) -> usize {
    end = end.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
pub(crate) fn sync_directory(dir: &Dir) -> Result<(), EngineError> {
    // cap-std may retain an O_PATH descriptor; open an ordinary directory
    // descriptor relative to that capability for the fsync.
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, fsync, openat};
        let fd = openat(
            dir,
            ".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|_| storage())?;
        fsync(&fd).map_err(|_| storage())
    }
    #[cfg(not(unix))]
    Err(EngineError::Configuration)
}

fn storage() -> EngineError {
    EngineError::Queue("journal_unavailable")
}
fn job_id(value: &str) -> Result<Uuid, EngineError> {
    Uuid::parse_str(value).map_err(|_| EngineError::Invalid("job_id must be a UUID"))
}

struct Journal {
    sequence: u64,
    dir: Dir,
    // Keep an exclusive OS lock for the lifetime of the router.
    _lock: std::fs::File,
    records: HashMap<Uuid, Record>,
    limits: crate::job_capacity::Limits,
    cancellations: HashMap<Uuid, watch::Sender<bool>>,
    stopping: bool,
    failed: bool,
}

fn journal_directory(root: &Path) -> Result<Dir, EngineError> {
    let parent = Dir::open_ambient_dir(root, ambient_authority()).map_err(|_| storage())?;
    match parent.create_dir("analyzer-jobs") {
        Ok(()) => sync_directory(&parent)?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err(storage()),
    }
    let meta = parent
        .symlink_metadata("analyzer-jobs")
        .map_err(|_| storage())?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(storage());
    }
    parent.open_dir("analyzer-jobs").map_err(|_| storage())
}

fn journal_lock_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}

fn locked_journal(dir: &Dir) -> Result<std::fs::File, EngineError> {
    let lock = dir
        .open_with(".lock", &journal_lock_options())
        .map_err(|_| storage())?;
    if !lock.metadata().map_err(|_| storage())?.is_file() {
        return Err(storage());
    }
    let lock = lock.into_std();
    #[cfg(unix)]
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|_| EngineError::Rejected("Another Ghidra router owns the job journal".into()))?;
    #[cfg(not(unix))]
    return Err(EngineError::Configuration);
    Ok(lock)
}

fn journal_record_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    options
}

fn journal_record_name(name: &str) -> Result<Option<Uuid>, EngineError> {
    if name == ".lock"
        || name == "job_capacity.json"
        || (name.starts_with(".job-capacity-") && name.ends_with(".tmp"))
        || (name.starts_with(".job-") && name.ends_with(".tmp"))
    {
        return Ok(None);
    }
    Ok(Some(job_id(
        name.strip_suffix(".json").ok_or_else(storage)?,
    )?))
}

fn read_journal_record(dir: &Dir, name: &str, id: Uuid) -> Result<Record, EngineError> {
    let file = dir
        .open_with(name, &journal_record_options())
        .map_err(|_| storage())?;
    if !file.metadata().map_err(|_| storage())?.is_file() {
        return Err(storage());
    }
    let mut bytes = Vec::new();
    file.take(MAX_LINK_RECORD + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| storage())?;
    if bytes.len() as u64 > MAX_LINK_RECORD {
        return Err(storage());
    }
    let record = linked_log::read(dir, id, &bytes)?;
    if record.job_id != id || bytes.len() as u64 > record.record_limit() {
        return Err(storage());
    }
    Ok(record)
}

fn record_dependency_valid(record: &Record) -> bool {
    if let Some(spec) = &record.project_spec {
        record.dependency_selection.is_some() == spec.dependency_job_id.is_some()
            && record
                .dependency_selection
                .as_ref()
                .is_none_or(|selection| selection.valid_for(spec))
    } else {
        record.dependency_selection.is_none()
    }
}

fn serialize_project_event(event: &Value) -> Result<String, EngineError> {
    let rows = event
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(event));
    if rows.is_empty() || rows.iter().any(|r| !r.is_object()) {
        return Err(EngineError::InvalidResponse);
    }
    let mut text = String::new();
    for row in rows {
        text.push_str(&serde_json::to_string(row).map_err(|_| storage())?);
        text.push('\n');
    }
    Ok(text)
}

fn read_journal_records(dir: &Dir) -> Result<HashMap<Uuid, Record>, EngineError> {
    let mut records = HashMap::new();
    for entry in dir.entries().map_err(|_| storage())? {
        let entry = entry.map_err(|_| storage())?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(storage)?;
        let Some(id) = journal_record_name(name)? else {
            continue;
        };
        let record = read_checked_record(dir, &entry, name, id, records.len())?;
        if records.insert(id, record).is_some() {
            return Err(storage());
        }
    }
    Ok(records)
}

fn read_checked_record(
    dir: &Dir,
    entry: &cap_std::fs::DirEntry,
    name: &str,
    id: Uuid,
    count: usize,
) -> Result<Record, EngineError> {
    let meta = entry.metadata().map_err(|_| storage())?;
    if !meta.is_file() || meta.len() > MAX_LINK_RECORD || count >= 16384 {
        return Err(storage());
    }
    let record = read_journal_record(dir, name, id)?;
    if !record_dependency_valid(&record) {
        return Err(storage());
    }
    Ok(record)
}

fn interrupted_record(mut record: Record) -> Record {
    let dispatched = record.state == State::Running;
    let (state, code) = if dispatched {
        (State::OutcomeUnknown, "outcome_unknown")
    } else {
        (State::Cancelled, "interrupted")
    };
    record.error_code = Some(code.into());
    record.finish(
        state,
        None,
        Some("Analyzer restarted; job was not replayed".into()),
        !dispatched,
    );
    record
}

fn durable_record_bytes(record: &Record) -> Result<Vec<u8>, EngineError> {
    let bytes = serde_json::to_vec(record).map_err(|_| storage())?;
    if bytes.len() as u64 > record.record_limit() {
        return Err(storage());
    }
    Ok(bytes)
}

fn journal_write_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

fn write_journal_file(
    dir: &Dir,
    temp: &str,
    target: &str,
    previous: Option<&Record>,
    record: &mut Record,
) -> Result<(), EngineError> {
    let bytes = linked_log::write(dir, previous, record)?;
    let mut file = dir
        .open_with(temp, &journal_write_options())
        .map_err(|_| storage())?;
    file.write_all(&bytes).map_err(|_| storage())?;
    file.sync_all().map_err(|_| storage())?;
    dir.rename(temp, dir, target).map_err(|_| storage())?;
    sync_directory(dir)?;
    if record.state.terminal() {
        linked_log::cleanup(dir, record)?;
    }
    Ok(())
}
impl Journal {
    fn recover_interrupted(&mut self) -> Result<(), EngineError> {
        let records = self
            .records
            .values()
            .filter(|record| !record.state.terminal())
            .cloned()
            .collect::<Vec<_>>();
        for mut record in records {
            if record.recoverable() {
                record.restored = true;
                self.records.insert(record.job_id, record);
                continue;
            }
            self.put(interrupted_record(record))?;
        }
        Ok(())
    }

    fn clean_terminal_logs<'a>(
        dir: &Dir,
        records: impl Iterator<Item = &'a Record>,
    ) -> Result<(), EngineError> {
        for record in records.filter(|r| r.state.terminal()) {
            linked_log::cleanup(dir, record)?;
        }
        Ok(())
    }
    fn last_sequence(records: &HashMap<Uuid, Record>) -> u64 {
        records
            .values()
            .map(|r| r.sequence)
            .max()
            .unwrap_or_default()
    }
    fn open(root: &Path) -> Result<Self, EngineError> {
        let dir = journal_directory(root)?;
        let lock = locked_journal(&dir)?;
        let records = read_journal_records(&dir)?;
        let limits = crate::job_capacity::load(&dir)?;
        Self::clean_terminal_logs(&dir, records.values())?;
        let sequence = Self::last_sequence(&records);
        let mut journal = Self {
            dir,
            _lock: lock,
            sequence,
            records,
            limits,
            cancellations: HashMap::new(),
            stopping: false,
            failed: false,
        };
        journal.recover_interrupted()?;
        Ok(journal)
    }

    fn put(&mut self, mut record: Record) -> Result<(), EngineError> {
        if self.failed {
            return Err(storage());
        }
        let temp = format!(".job-{}.tmp", Uuid::new_v4());
        let target = format!("{}.json", record.job_id);
        let previous = self.records.get(&record.job_id);
        let result = write_journal_file(&self.dir, &temp, &target, previous, &mut record);
        if result.is_err() {
            let _ = self.dir.remove_file(&temp);
            self.failed = true;
            return result;
        }
        self.records.insert(record.job_id, record);
        Ok(())
    }
}

#[derive(Clone)]
pub struct Jobs {
    changed: watch::Sender<()>,
    telemetry: Arc<std::sync::OnceLock<briareus_hand_core::Telemetry>>,
    journal: Arc<Mutex<Journal>>,
    supervisor: Option<crate::supervisor::Supervisor>,
    scripts: bool,
    script_gate: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptJob {
    pub job_id: String,
    pub project_id: String,
    pub program: String,
    pub code: String,
    #[serde(default)]
    pub args: String,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredScriptJob {
    pub job_id: String,
    pub project_id: String,
    pub program: String,
    pub script_name: String,
    pub source_sha256: String,
    #[serde(default)]
    pub args: String,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
}

fn default_timeout() -> u64 {
    300
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BehaviorJob {
    pub job_id: String,
    pub project_id: String,
    pub program: String,
    pub actions: String,
    #[serde(default = "default_action_timeout")]
    pub timeout_seconds: u64,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMode {
    #[default]
    Copy,
    Move,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrossProjectCopyJob {
    pub job_id: String,
    pub source_project_id: String,
    pub destination_project_id: String,
    pub source_program_path: String,
    pub target_folder: String,
    pub target_name: String,
    #[serde(default)]
    pub mode: TransferMode,
}

fn safe_transfer_path(path: &str, folder: bool) -> bool {
    if !path.starts_with('/') || path.len() > 4096 {
        return false;
    }
    if path == "/" {
        return folder;
    }
    path[1..].split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && segment.len() <= 255
            && !segment.contains('\\')
            && !segment.chars().any(char::is_control)
    })
}

fn safe_transfer_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && !name.contains('/')
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
}

fn validate_copy_spec(spec: &CrossProjectCopyJob) -> Result<Uuid, EngineError> {
    let id = job_id(&spec.job_id)?;
    if spec.source_project_id.is_empty()
        || spec.destination_project_id.is_empty()
        || spec.source_project_id == spec.destination_project_id
        || !safe_transfer_path(&spec.source_program_path, false)
        || !safe_transfer_path(&spec.target_folder, true)
        || !safe_transfer_name(&spec.target_name)
    {
        return Err(EngineError::Invalid("Invalid cross-project copy selectors"));
    }
    Ok(id)
}

struct ExportedCopy {
    workspace: String,
    payload: Value,
}

struct CopyReceipts<'a> {
    exported: &'a Value,
    imported: &'a Value,
}

fn copy_admission(spec: &CrossProjectCopyJob) -> Value {
    json!({
        "source":spec.source_project_id,"destination":spec.destination_project_id,
        "source_path":spec.source_program_path,"target_folder":spec.target_folder,
        "target_name":spec.target_name
    })
}

fn copy_transfers(work: &Work) -> Result<&crate::transfer::Transfers, EngineError> {
    work.transfers
        .as_ref()
        .ok_or(EngineError::Invalid("workspace transfer unavailable"))
}

fn copy_export_request(
    spec: &CrossProjectCopyJob,
    workspace: &str,
) -> crate::transfer::ExportProgram {
    crate::transfer::ExportProgram {
        project_id: spec.source_project_id.clone(),
        program_name: spec.source_program_path.clone(),
        workspace_path: workspace.into(),
        overwrite: false,
    }
}

fn copy_import_request(
    spec: &CrossProjectCopyJob,
    workspace: &str,
) -> crate::transfer::ImportProgram {
    crate::transfer::ImportProgram {
        project_id: spec.destination_project_id.clone(),
        workspace_path: workspace.into(),
        target_folder: spec.target_folder.clone(),
        target_name: spec.target_name.clone(),
        overwrite: false,
    }
}

fn copy_native_request() -> NativeRequest {
    NativeRequest {
        method: Method::GET,
        path: "/cross_project_copy".into(),
        query: BTreeMap::new(),
        body: None,
        timeout: Duration::from_secs(1800),
    }
}

fn copy_work(
    spec: CrossProjectCopyJob,
    transfers: crate::transfer::Transfers,
) -> Result<Work, EngineError> {
    let id = validate_copy_spec(&spec)?;
    let source = spec.source_project_id.clone();
    let program = spec.source_program_path.clone();
    Ok(Work {
        id,
        project: source,
        program,
        request: copy_native_request(),
        script: false,
        source: None,
        project_analysis: None,
        dependency_selection: None,
        transfers: Some(transfers),
        resume: None,
        cross_copy: Some(spec),
    })
}

fn domain_parent(path: &str) -> &str {
    path.rsplit_once('/').map_or(
        "/",
        |(parent, _)| if parent.is_empty() { "/" } else { parent },
    )
}

fn domain_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn destination_path(folder: &str, name: &str) -> String {
    if folder == "/" {
        format!("/{name}")
    } else {
        format!("{folder}/{name}")
    }
}

async fn exact_project_listing(
    pool: &ProjectPool,
    id: &str,
    folder: &str,
) -> Result<Value, EngineError> {
    let query = BTreeMap::from([("folder".into(), folder.to_owned())]);
    pool.call(
        id,
        crate::engine::NativeCall::get("/list_project_files", &query, Duration::from_secs(60)),
    )
    .await
}

fn matching_project_files<'a>(list: &'a Value, path: &str) -> Result<Vec<&'a Value>, EngineError> {
    let files = list["files"]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?;
    let name = domain_name(path);
    Ok(files
        .iter()
        .filter(|file| file["name"] == name && file["path"] == path)
        .collect())
}

fn confirmed_copy_digest<'a>(export: &'a Value, workspace: &str) -> Result<&'a str, EngineError> {
    let digest = export["sha256"]
        .as_str()
        .ok_or(EngineError::InvalidResponse)?;
    if export["path"] != workspace
        || digest.len() != 64
        || !digest.bytes().all(|v| v.is_ascii_hexdigit())
        || export["size_bytes"].as_u64().is_none_or(|v| v == 0)
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(digest)
}

fn verified_copy_import(
    copy: &CrossProjectCopyJob,
    output: &Value,
    digest: &str,
) -> Result<(), EngineError> {
    if output["sha256"] != digest
        || output["result"]["success"] != true
        || output["result"]["program"] != copy.target_name
        || output["result"]["folder"] != copy.target_folder
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

fn copy_proof(spec: &CrossProjectCopyJob, export: &Value, imported: &Value, path: &str) -> Value {
    json!({
        "success":true,"copy_stage_complete":true,
        "source_project_id":spec.source_project_id,
        "destination_project_id":spec.destination_project_id,
        "source_program_path":spec.source_program_path,"destination_path":path,
        "transfer_sha256":export["sha256"],"import_sha256":imported["sha256"],
        "destination_readback_verified":true,"source_still_present":true,
        "content_identity_verified":false,"source_deletion_performed":false,
        "move_complete":false,
        "source_deletion_requires_separate_authorization":spec.mode==TransferMode::Move,
        "note":"GZF transport, destination listing and matching content type verified; full native program content equivalence not proven"
    })
}
fn default_action_timeout() -> u64 {
    60
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DependencySelection {
    source_job_id: String,
    source_journal_sha256: String,
    source_scope_sha256: String,
    roots: Vec<String>,
    program_paths: Vec<String>,
    include_conditional_dependencies: bool,
}

fn digest_value(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn selected_paths_valid(selected: &DependencySelection, spec: &ProjectAnalysisJob) -> bool {
    !selected.program_paths.is_empty()
        && selected.program_paths.len() <= spec.max_programs
        && selected
            .program_paths
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == selected.program_paths.len()
        && selected
            .roots
            .iter()
            .all(|root| selected.program_paths.contains(root))
        && selected.program_paths.iter().all(|path| {
            project_analysis::valid_path(path)
                && path != "/"
                && (spec.folder == "/" || path.starts_with(&format!("{}/", spec.folder)))
        })
}
impl DependencySelection {
    fn valid_for(&self, spec: &ProjectAnalysisJob) -> bool {
        spec.dependency_job_id.as_deref() == Some(&self.source_job_id)
            && Uuid::parse_str(&self.source_job_id).is_ok()
            && self.roots == spec.dependency_roots
            && self.include_conditional_dependencies == spec.include_conditional_dependencies
            && digest_value(&self.source_journal_sha256)
            && digest_value(&self.source_scope_sha256)
            && selected_paths_valid(self, spec)
    }
}

struct Work {
    id: Uuid,
    project: String,
    program: String,
    request: NativeRequest,
    script: bool,
    source: Option<crate::scripts::ScriptIdentity>,
    project_analysis: Option<ProjectAnalysisJob>,
    dependency_selection: Option<DependencySelection>,
    transfers: Option<crate::transfer::Transfers>,
    resume: Option<ResumePlan>,
    cross_copy: Option<CrossProjectCopyJob>,
}
impl Work {
    fn fingerprint(&self) -> Result<String, EngineError> {
        let mut identity = json!({
            "project":self.project,"program":self.program,"path":self.request.path,"query":self.request.query,
            "body":self.request.body,"timeout":self.request.timeout.as_secs()
        });
        if let Some(spec) = &self.project_analysis {
            identity["project_analysis"] = serde_json::to_value(spec).map_err(|_| storage())?;
        }
        if let Some(spec) = &self.cross_copy {
            identity["cross_copy"] = serde_json::to_value(spec).map_err(|_| storage())?;
        }
        self.add_script_fingerprint(&mut identity)?;
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&identity).map_err(|_| storage())?)
        ))
    }

    fn add_script_fingerprint(&self, identity: &mut Value) -> Result<(), EngineError> {
        if let Some(source) = &self.source {
            identity["script_source"] = serde_json::to_value(source).map_err(|_| storage())?;
            if let Some(body) = identity["body"].as_object_mut() {
                body.remove("code");
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct ProjectCheckpoint {
    inventory: Option<Value>,
    firmware_inventory: Option<Value>,
    firmware_bindings: BTreeMap<String, Value>,
    verified: BTreeMap<String, Value>,
    summary: Option<Value>,
    relation_summary: Option<Value>,
}

fn unique_checkpoint(slot: &mut Option<Value>, value: Value) -> Result<(), EngineError> {
    if slot.replace(value).is_some() {
        return Err(storage());
    }
    Ok(())
}

fn unique_program_checkpoint(
    rows: &mut BTreeMap<String, Value>,
    value: Value,
) -> Result<(), EngineError> {
    let path = value["path"].as_str().ok_or_else(storage)?.to_owned();
    if rows.insert(path, value).is_some() {
        return Err(storage());
    }
    Ok(())
}

fn confirmed_firmware_scope(
    inventory: &Value,
    rows: &[Value],
    expected: &str,
    progress: &Progress,
    paths: &std::collections::BTreeSet<String>,
) -> bool {
    let sources: Option<std::collections::BTreeSet<_>> = rows
        .iter()
        .map(|row| row["path"].as_str().map(str::to_owned))
        .collect();
    inventory["container_sha256"] == expected
        && rows.len() == progress.firmware_total
        && progress.firmware_imported == paths.len()
        && progress.firmware_failed == 0
        && sources.as_ref() == Some(paths)
        && rows.len() == paths.len()
}

fn checkpoint_inventory_paths(
    inventory: &Value,
) -> Result<std::collections::BTreeSet<String>, EngineError> {
    let programs = inventory["programs"].as_array().ok_or_else(storage)?;
    let mut paths = std::collections::BTreeSet::new();
    for row in programs {
        let path = row["path"]
            .as_str()
            .filter(|path| project_analysis::valid_path(path))
            .ok_or_else(storage)?;
        if !paths.insert(path.to_owned()) {
            return Err(storage());
        }
    }
    Ok(paths)
}

fn checkpoint_paths_valid(
    paths: &std::collections::BTreeSet<String>,
    checkpoint: &ProjectCheckpoint,
    inventory: &Value,
    progress: &Progress,
) -> bool {
    paths.len() <= project_analysis::MAX_PROGRAMS
        && paths.len() == progress.total
        && checkpoint.verified.len() == progress.verified
        && checkpoint.verified.keys().all(|path| paths.contains(path))
        && inventory["inventory_sha256"].as_str() == progress.inventory_sha256.as_deref()
}
impl ProjectCheckpoint {
    fn parse(output: &str) -> Result<Self, EngineError> {
        let mut checkpoint = Self::default();
        for line in output.lines() {
            let value: Value = serde_json::from_str(line).map_err(|_| storage())?;
            checkpoint.accept(value)?;
        }
        Ok(checkpoint)
    }

    fn accept(&mut self, value: Value) -> Result<(), EngineError> {
        match value["event"].as_str() {
            Some("inventory") => unique_checkpoint(&mut self.inventory, value),
            Some("firmware_inventory") => unique_checkpoint(&mut self.firmware_inventory, value),
            Some("firmware_section_verified") => {
                unique_program_checkpoint(&mut self.firmware_bindings, value)
            }
            Some("program_verified") => unique_program_checkpoint(&mut self.verified, value),
            Some("guid_candidate_summary") => unique_checkpoint(&mut self.relation_summary, value),
            Some("summary") => unique_checkpoint(&mut self.summary, value),
            _ => Ok(()),
        }
    }

    fn paths(
        &self,
        progress: &Progress,
    ) -> Result<std::collections::BTreeSet<String>, EngineError> {
        let inventory = self.inventory.as_ref().ok_or(EngineError::Invalid(
            "job has no confirmed program inventory",
        ))?;
        let paths = checkpoint_inventory_paths(inventory)?;
        if !checkpoint_paths_valid(&paths, self, inventory, progress) {
            return Err(storage());
        }
        Ok(paths)
    }

    fn firmware_verified(
        &self,
        spec: &ProjectAnalysisJob,
        progress: &Progress,
        paths: &std::collections::BTreeSet<String>,
    ) -> bool {
        let Some(expected) = &spec.firmware_sha256 else {
            return true;
        };
        let Some(inventory) = &self.firmware_inventory else {
            return false;
        };
        let Some(rows) = inventory["planned"].as_array() else {
            return false;
        };
        confirmed_firmware_scope(inventory, rows, expected, progress, paths)
            && self.firmware_bindings.len() == paths.len()
            && rows.iter().all(|row| self.firmware_row_verified(row))
    }

    fn firmware_row_verified(&self, row: &Value) -> bool {
        let Some(path) = row["path"].as_str() else {
            return false;
        };
        let (Some(binding), Some(program)) =
            (self.firmware_bindings.get(path), self.verified.get(path))
        else {
            return false;
        };
        let identity = &program["export"]["identity"];
        binding["section_sha256"] == row["section_sha256"]
            && identity["source_sha256"] == row["section_sha256"]
            && identity["domain_file_id"] == binding["domain_file_id"]
            && identity["language"] == binding["language"]
            && row["section_sha256"]
                .as_str()
                .is_some_and(crate::firmware_job::valid_sha)
            && binding["native_mapping_verified"] == true
    }
}

#[derive(Default)]
struct ArtifactAudit {
    verified: usize,
    functions: u64,
    external: u64,
    bytes: u64,
    problems: Vec<Value>,
}

impl ArtifactAudit {
    fn record_proof(
        &mut self,
        proof: crate::project_export::ExportProof,
    ) -> Result<(), EngineError> {
        self.verified += 1;
        self.functions = self
            .functions
            .checked_add(proof.functions)
            .ok_or_else(storage)?;
        self.external = self
            .external
            .checked_add(proof.external)
            .ok_or_else(storage)?;
        self.bytes = self.bytes.checked_add(proof.bytes).ok_or_else(storage)?;
        Ok(())
    }

    async fn inspect(
        &mut self,
        path: &str,
        row: Option<&Value>,
        transfers: &crate::transfer::Transfers,
    ) -> Result<(), EngineError> {
        let problem = match row {
            None => Some("program has no verified checkpoint"),
            Some(row) if row["native_analyzed_flag"] != true => {
                Some("native analysis not verified")
            }
            Some(row) => self.inspect_export(path, row, transfers).await?,
        };
        if let Some(reason) = problem
            && self.problems.len() < 32
        {
            self.problems.push(json!({"path":path,"reason":reason}));
        }
        Ok(())
    }

    fn validated_export_row(row: &Value) -> Result<(&Value, &Value), &'static str> {
        let identity = &row["export"]["identity"];
        let artifact = &row["export"]["artifact"];
        if identity["resume_identity_verified"] != true
            || identity["function_count"] != row["function_count"]
        {
            return Err("stable native export identity not verified");
        }
        if artifact["coverage"]["complete"] != true {
            return Err("C coverage incomplete");
        }
        Ok((identity, artifact))
    }

    async fn inspect_export(
        &mut self,
        path: &str,
        row: &Value,
        transfers: &crate::transfer::Transfers,
    ) -> Result<Option<&'static str>, EngineError> {
        let (identity, artifact) = match Self::validated_export_row(row) {
            Ok(fields) => fields,
            Err(reason) => return Ok(Some(reason)),
        };
        match crate::project_export::verify_complete_export(transfers, path, identity, artifact)
            .await
        {
            Ok(proof) => {
                self.record_proof(proof)?;
                Ok(None)
            }
            Err(_) => Ok(Some(
                "C artifact missing, altered or inconsistent with recorded inventory",
            )),
        }
    }

    async fn inspect_all(
        &mut self,
        paths: &std::collections::BTreeSet<String>,
        checkpoint: &ProjectCheckpoint,
        transfers: &crate::transfer::Transfers,
    ) -> Result<(), EngineError> {
        for path in paths {
            self.inspect(path, checkpoint.verified.get(path), transfers)
                .await?;
        }
        Ok(())
    }

    fn complete_c(&self, planned: usize, progress: &Progress) -> bool {
        self.verified == planned
            && planned > 0
            && self.functions == progress.functions_succeeded
            && self.external == progress.external_without_local_body
            && self.bytes == progress.export_bytes
            && progress.export_complete == planned
            && progress.functions_failed == 0
            && progress.functions_unknown == 0
            && progress.functions_not_attempted == 0
            && progress.export_incomplete == 0
    }
}

fn required_stages_ok(
    record: &Record,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    record.state == State::Succeeded
        && checkpoint
            .summary
            .as_ref()
            .is_some_and(|s| s["success"] == true)
        && progress.verified == planned
        && progress.failed == 0
        && progress.skipped == 0
        && progress.firmware_failed == 0
        && progress.firmware_mapping_unavailable == 0
        && progress.recovery_incomplete == 0
        && progress.uefi_typing_incomplete == 0
        && progress.uefi_table_incomplete == 0
        && progress.guid_discovery_incomplete == 0
        && !progress.guid_candidate_incomplete
        && !progress.dispatch_incomplete
        && !progress.service_evidence_incomplete
}

fn confirmed_uefi_stages(
    spec: &ProjectAnalysisJob,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    (!spec.apply_uefi_types
        || progress.uefi_typing_verified == planned
            && checkpoint
                .verified
                .values()
                .all(|row| row["uefi_typing"]["complete"] == true))
        && (!spec.propagate_uefi_tables
            || progress.uefi_table_verified == planned
                && checkpoint
                    .verified
                    .values()
                    .all(|row| row["uefi_tables"]["complete"] == true))
}

fn confirmed_guid_stages(
    spec: &ProjectAnalysisJob,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    (!spec.discover_uefi_guids
        || progress.guid_discovery_verified == planned
            && checkpoint
                .verified
                .values()
                .all(|row| row["guid_discovery"]["complete"] == true))
        && (!spec.link_guid_candidates
            || checkpoint
                .relation_summary
                .as_ref()
                .is_some_and(|row| row["complete"] == true))
}

fn confirmed_recovery_stage(spec: &ProjectAnalysisJob, checkpoint: &ProjectCheckpoint) -> bool {
    !(spec.recover_direct_calls || spec.recover_functions)
        || checkpoint
            .verified
            .values()
            .all(|row| row["direct_call_recovery"]["converged"] == true)
}

fn optional_stages_ok(
    spec: &ProjectAnalysisJob,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    confirmed_uefi_stages(spec, checkpoint, progress, planned)
        && confirmed_guid_stages(spec, checkpoint, progress, planned)
        && confirmed_recovery_stage(spec, checkpoint)
}

fn confirmed_prior_scope(previous: &Record, args: &ProjectAnalysisJob) -> bool {
    previous.project_id == args.project_id
        && previous.state.terminal()
        && previous.native_termination_confirmed
        && !previous.output_discarded
        && previous.project_spec.as_ref().is_some_and(|spec| {
            spec.export_c
                && spec.folder == args.folder
                && spec.firmware_sha256 == args.firmware_sha256
                && spec.firmware_existing_folder == args.firmware_existing_folder
                && spec.repair_compact_pe_mappings == args.repair_compact_pe_mappings
                && spec.dependency_job_id == args.dependency_job_id
                && spec.dependency_roots == args.dependency_roots
                && spec.include_conditional_dependencies == args.include_conditional_dependencies
                && previous.dependency_selection.is_some() == args.dependency_job_id.is_some()
        })
}

fn resume_event(
    event: Value,
    scope: &mut Option<String>,
    programs: &mut BTreeMap<String, Value>,
) -> Result<(), EngineError> {
    if event["event"] == "inventory" {
        *scope = event["scope_sha256"].as_str().map(str::to_owned);
    } else if matches!(
        event["event"].as_str(),
        Some("program_verified" | "program_export_checkpoint")
    ) && event["export"].is_object()
    {
        let path = event["path"].as_str().ok_or_else(storage)?.to_owned();
        if programs.insert(path, event["export"].clone()).is_some() {
            return Err(storage());
        }
    }
    Ok(())
}

fn failed_progress(progress: &mut Progress, state: State) {
    progress.stage = if state == State::Cancelled {
        "cancelled"
    } else {
        "failed"
    }
    .into();
    if progress.current_program.is_some() {
        progress.failed += 1;
    }
}

fn resume_records(output: &str) -> Result<(Option<String>, BTreeMap<String, Value>), EngineError> {
    let mut scope = None;
    let mut programs = BTreeMap::new();
    for line in output.lines() {
        let event: Value = serde_json::from_str(line).map_err(|_| storage())?;
        resume_event(event, &mut scope, &mut programs)?;
    }
    Ok((scope, programs))
}

fn resume_plan(previous: &Record, args: &ProjectAnalysisJob) -> Result<ResumePlan, EngineError> {
    if !confirmed_prior_scope(previous, args) {
        return Err(EngineError::Invalid(
            "Resume requires a confirmed terminal C-export job of the same project and scope",
        ));
    }
    let (scope, mut programs) = resume_records(&previous.output)?;
    if let Some(prefix) = &previous.durable_export {
        let path = prefix["path"].as_str().ok_or_else(storage)?.to_owned();
        programs
            .entry(path)
            .or_insert_with(|| prefix["export"].clone());
    }
    Ok(ResumePlan {
        scope_sha256: scope.ok_or(EngineError::Invalid("Resume inventory not available"))?,
        programs,
    })
}

fn identical_job(record: &Record, fingerprint: &str) -> Result<Value, EngineError> {
    if record.fingerprint != fingerprint {
        return Err(EngineError::Invalid(
            "job_id already belongs to different arguments",
        ));
    }
    Ok(record.public())
}

fn analysis_inventory_request(args: &ProjectAnalysisJob) -> NativeRequest {
    NativeRequest {
        method: Method::GET,
        path: "/list_project_files".into(),
        query: BTreeMap::from([("folder".into(), args.folder.clone())]),
        body: None,
        timeout: Duration::from_secs(args.timeout_seconds),
    }
}

fn analysis_work(
    args: &ProjectAnalysisJob,
    id: Uuid,
    transfers: Option<crate::transfer::Transfers>,
) -> Work {
    Work {
        id,
        project: args.project_id.clone(),
        program: String::new(),
        request: analysis_inventory_request(args),
        script: false,
        source: None,
        project_analysis: Some(args.clone()),
        dependency_selection: None,
        transfers,
        resume: None,
        cross_copy: None,
    }
}

fn validate_analysis_request(
    args: &ProjectAnalysisJob,
    transfers: bool,
) -> Result<Uuid, EngineError> {
    args.validate()?;
    if (args.export_c || args.firmware_sha256.is_some()) && !transfers {
        return Err(EngineError::Invalid(
            "Project C export or firmware import requires a configured Server workspace",
        ));
    }
    let id = job_id(&args.job_id)?;
    if args
        .resume_from
        .as_ref()
        .is_some_and(|prior| job_id(prior).ok() == Some(id))
    {
        return Err(EngineError::Invalid("Resume requires a new job UUID"));
    }
    Ok(id)
}

fn prior_record<'a>(
    journal: &'a Journal,
    args: &ProjectAnalysisJob,
) -> Result<Option<&'a Record>, EngineError> {
    let Some(prior) = &args.resume_from else {
        return Ok(None);
    };
    let previous = journal
        .records
        .get(&job_id(prior)?)
        .ok_or(EngineError::Invalid("Unknown resume job"))?;
    Ok(Some(previous))
}

fn stored_script_source(
    args: &StoredScriptJob,
) -> Result<crate::scripts::ScriptIdentity, EngineError> {
    if args.args.len() > 4096
        || !(1..=1800).contains(&args.timeout_seconds)
        || args.source_sha256.len() != 64
        || !args
            .source_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(EngineError::Invalid(
            "invalid stored script identity or timeout",
        ));
    }
    Ok(crate::scripts::ScriptIdentity {
        script_name: args.script_name.clone(),
        source_sha256: args.source_sha256.clone(),
    })
}

fn stored_script_request(args: &StoredScriptJob) -> NativeRequest {
    NativeRequest {
        method: Method::POST,
        path: "/run_script_inline".into(),
        query: BTreeMap::from([("program".into(), args.program.clone())]),
        body: Some(Arguments::from_iter([
            ("code".into(), json!("")),
            ("args".into(), json!(args.args)),
        ])),
        timeout: Duration::from_secs(args.timeout_seconds),
    }
}

fn behavior_request(args: &BehaviorJob, budget: u64) -> NativeRequest {
    NativeRequest {
        method: Method::GET,
        path: "/decompile_function".into(),
        query: BTreeMap::from([
            ("program".into(), args.program.clone()),
            ("functions".into(), args.actions.clone()),
            ("timeout".into(), args.timeout_seconds.to_string()),
        ]),
        body: None,
        timeout: Duration::from_secs(budget),
    }
}

fn stored_script_work(
    args: StoredScriptJob,
    source: crate::scripts::ScriptIdentity,
) -> Result<Work, EngineError> {
    let request = stored_script_request(&args);
    Ok(Work {
        id: job_id(&args.job_id)?,
        project: args.project_id,
        program: args.program.clone(),
        script: true,
        source: Some(source),
        project_analysis: None,
        dependency_selection: None,
        transfers: None,
        resume: None,
        cross_copy: None,
        request,
    })
}

fn inline_script_request(args: &ScriptJob) -> NativeRequest {
    NativeRequest {
        method: Method::POST,
        path: "/run_script_inline".into(),
        query: BTreeMap::from([("program".into(), args.program.clone())]),
        body: Some(Arguments::from_iter([
            ("code".into(), json!(args.code)),
            ("args".into(), json!(args.args)),
        ])),
        timeout: Duration::from_secs(args.timeout_seconds),
    }
}

fn action_budget(args: &BehaviorJob) -> Result<u64, EngineError> {
    let count = args
        .actions
        .split(',')
        .filter(|action| !action.trim().is_empty())
        .count() as u64;
    if count == 0 || args.actions.len() > MAX_INPUT || !(1..=1800).contains(&args.timeout_seconds) {
        return Err(EngineError::Invalid("invalid action batch or timeout"));
    }
    count
        .checked_mul(args.timeout_seconds)
        .and_then(|seconds| seconds.checked_add(15))
        .filter(|seconds| *seconds <= 1815)
        .ok_or(EngineError::Invalid(
            "action batch exceeds managed job budget",
        ))
}

fn script_work(
    args: ScriptJob,
    source: Option<crate::scripts::ScriptIdentity>,
) -> Result<Work, EngineError> {
    let request = inline_script_request(&args);
    Ok(Work {
        id: job_id(&args.job_id)?,
        project: args.project_id,
        program: args.program,
        request,
        script: true,
        source,
        project_analysis: None,
        dependency_selection: None,
        transfers: None,
        resume: None,
        cross_copy: None,
    })
}

fn validate_script(args: &ScriptJob) -> Result<(), EngineError> {
    if args.code.trim().is_empty()
        || args.code.len() > MAX_INPUT
        || args.args.len() > 4096
        || !(1..=1800).contains(&args.timeout_seconds)
    {
        return Err(EngineError::Invalid(
            "invalid script source, args or timeout",
        ));
    }
    Ok(())
}

fn behavior_work(args: BehaviorJob) -> Result<Work, EngineError> {
    let budget = action_budget(&args)?;
    let request = behavior_request(&args, budget);
    Ok(Work {
        id: job_id(&args.job_id)?,
        project: args.project_id,
        program: args.program,
        request,
        script: false,
        source: None,
        project_analysis: None,
        dependency_selection: None,
        transfers: None,
        resume: None,
        cross_copy: None,
    })
}

fn active_job(record: &Record) -> bool {
    !record.state.terminal()
        || record.state == State::OutcomeUnknown && !record.native_termination_confirmed
}

fn capacity_reserved(journal: &Journal, work: &Work) -> bool {
    let retained = journal
        .records
        .values()
        .filter(|record| !record.output_discarded)
        .count();
    let budget = journal
        .records
        .values()
        .map(Record::output_budget)
        .sum::<usize>()
        .saturating_add(output_limit(work.project_analysis.as_ref()));
    journal.records.len() >= journal.limits.identities
        || journal
            .limits
            .retained
            .is_some_and(|limit| retained >= limit)
        || budget > journal.limits.output_bytes
}

fn admit_job_capacity(journal: &Journal, work: &Work) -> Result<(), EngineError> {
    if capacity_reserved(journal, work) {
        return Err(EngineError::Queue("retention_limit"));
    }
    Ok(())
}

fn record_has_conflicting_project(
    record: &Record,
    source: &str,
    destination: Option<&str>,
) -> bool {
    let current = record.project_id.as_str();
    let other = record.destination_project_id.as_deref();
    current == source
        || other == Some(source)
        || destination.is_some_and(|target| target == current || other == Some(target))
}

fn admit_work(journal: &Journal, work: &Work) -> Result<(), EngineError> {
    if journal.stopping {
        return Err(EngineError::Queue("shutting_down"));
    }
    admit_job_capacity(journal, work)?;
    queue::admit(journal, work)
}

fn validate_work(work: &Work) -> Result<(), EngineError> {
    if work.project.trim().is_empty()
        || (work.project_analysis.is_none() && work.program.trim().is_empty())
        || work.program.len() > 4096
    {
        return Err(EngineError::Invalid("project_id and program required"));
    }
    if let Some(copy) = &work.cross_copy {
        validate_copy_spec(copy)?;
        if copy.source_project_id != work.project
            || copy.source_program_path != work.program
            || work.transfers.is_none()
            || work.project_analysis.is_some()
        {
            return Err(EngineError::Invalid("Invalid managed cross-project copy"));
        }
    }
    Ok(())
}

fn accepted_record(work: &Work, fingerprint: String) -> Record {
    let mut record = base_record(work, fingerprint);
    record.script_source = work.source.clone();
    record.project_spec = work.project_analysis.clone();
    record.dependency_selection = work.dependency_selection.clone();
    record.transfer_spec = work.cross_copy.clone();
    record.destination_project_id = work
        .cross_copy
        .as_ref()
        .map(|spec| spec.destination_project_id.clone());
    record.project_progress = work.project_analysis.as_ref().map(|_| Progress {
        stage: "accepted".into(),
        ..Default::default()
    });
    record
}

fn work_operation(work: &Work) -> &'static str {
    if work.cross_copy.is_some() {
        "cross_project_copy"
    } else if work.project_analysis.is_some() {
        "project_analysis"
    } else if work.script {
        "script"
    } else {
        "behavior"
    }
}

fn base_record(work: &Work, fingerprint: String) -> Record {
    let operation = work_operation(work).into();
    Record {
        job_id: work.id,
        fingerprint,
        project_id: work.project.clone(),
        program: work.program.clone(),
        operation,
        created_at_ms: now(),
        updated_at_ms: now(),
        ..Default::default()
    }
}

enum Admission {
    Existing(Value),
    New(Box<Record>),
}

fn partial_analysis(progress: &Progress, export_c: bool) -> bool {
    progress.stage == "finished"
        && progress.total > 0
        && progress.verified == progress.total
        && no_primary_failures(progress, export_c)
        && incomplete_secondary_evidence(progress)
}

fn no_primary_failures(p: &Progress, export_c: bool) -> bool {
    p.failed == 0
        && p.skipped == 0
        && p.firmware_failed == 0
        && p.firmware_mapping_unavailable == 0
        && p.export_incomplete == 0
        && (!export_c || p.export_complete == p.total)
        && p.functions_unknown == 0
        && p.functions_failed == 0
        && p.functions_not_attempted == 0
}

fn incomplete_secondary_evidence(p: &Progress) -> bool {
    p.recovery_incomplete > 0
        || p.uefi_typing_incomplete > 0
        || p.uefi_table_incomplete > 0
        || p.guid_discovery_incomplete > 0
        || p.guid_candidate_incomplete
        || p.dispatch_incomplete
        || p.service_evidence_incomplete
}

fn complete_success(record: &mut Record, work: &Work, value: Value) {
    let project_job = work.project_analysis.is_some();
    let state = completion_state(record, work, &value);
    record.error_code = match state {
        State::Failed => Some("native_failure".into()),
        State::Cancelled => Some("cancelled".into()),
        State::Partial => Some("partial_result".into()),
        _ => None,
    };
    record.finish(
        state,
        if project_job { None } else { Some(value) },
        None,
        true,
    );
}

fn completion_state(record: &Record, work: &Work, value: &Value) -> State {
    if work.project_analysis.is_some() && value["cancelled"] == true {
        return State::Cancelled;
    }
    if summary_is_partial(record, work, value) {
        return State::Partial;
    }
    let failed = value.get("success") == Some(&Value::Bool(false))
        || value.get("error").is_some()
        || (work.script && value.get("success") != Some(&Value::Bool(true)));
    if failed {
        State::Failed
    } else {
        State::Succeeded
    }
}

fn summary_is_partial(record: &Record, work: &Work, value: &Value) -> bool {
    if value["event"] != "summary" || value["success"] != false || value.get("error").is_some() {
        return false;
    }
    let (Some(spec), Some(progress)) = (&work.project_analysis, &record.project_progress) else {
        return false;
    };
    partial_analysis(progress, spec.export_c)
        || (spec.export_c
            && progress.functions_succeeded > 0
            && review::finished_with_missing_functions(progress))
}

fn complete_failure(record: &mut Record, error: EngineError, cancelled: bool) {
    let dispatched = record.state == State::Running;
    let ambiguous = dispatched && matches!(error, EngineError::OutcomeUnknown);
    let state = if ambiguous {
        State::OutcomeUnknown
    } else if matches!(error, EngineError::Queue("cancelled")) || (cancelled && !dispatched) {
        State::Cancelled
    } else {
        State::Failed
    };
    let code = match state {
        State::Cancelled => "cancelled",
        _ => error.code(),
    };
    record.error_code = Some(code.into());
    record.retryable = error.retryable() && !cancelled;
    record.read_plan = None;
    record.restored = false;
    record.finish(state, None, Some(error.to_string()), !ambiguous);
}

fn final_progress(record: &mut Record) {
    if let Some(progress) = record.project_progress.as_mut() {
        if record.state == State::OutcomeUnknown {
            progress.stage = "outcome_unknown".into();
        } else if record.error.is_some() {
            failed_progress(progress, record.state);
        }
    }
}

fn finished_record(
    mut record: Record,
    work: &Work,
    result: Result<Value, EngineError>,
    cancelled: bool,
) -> Record {
    match result {
        Ok(value) => complete_success(&mut record, work, value),
        Err(error) => complete_failure(&mut record, error, cancelled),
    }
    final_progress(&mut record);
    record
}

fn confirmed_program_selection(value: &Value, program: &str) -> Result<(), EngineError> {
    let list = value
        .get("programs")
        .and_then(Value::as_array)
        .ok_or(EngineError::InvalidResponse)?;
    let count = list
        .iter()
        .filter(|item| {
            item["name"].as_str() == Some(program) || item["path"].as_str() == Some(program)
        })
        .count();
    if count != 1 {
        return Err(EngineError::Invalid("select exactly one open program"));
    }
    Ok(())
}

async fn checked_program_for_job(
    lease: &mut ProjectLease<'_>,
    program: &str,
) -> Result<(), EngineError> {
    let programs = lease
        .request(crate::projects::ProjectCall {
            method: Method::GET,
            path: "/list_open_programs",
            query: &BTreeMap::new(),
            body: None,
            timeout: Duration::from_secs(30),
        })
        .await?;
    confirmed_program_selection(&programs, program)
}

fn selected_analysis(work: &Work) -> Result<ProjectAnalysisJob, EngineError> {
    let mut selected = work
        .project_analysis
        .clone()
        .ok_or(EngineError::Invalid("project analysis scope required"))?;
    if let Some(scope) = &work.dependency_selection {
        selected.program_paths = scope.program_paths.clone();
    }
    Ok(selected)
}

fn confirmed_output_digest(record: &Record) -> Result<(), EngineError> {
    if record.output.len() != record.output_bytes
        || format!("{:x}", Sha256::digest(record.output.as_bytes())) != record.output_sha256
    {
        return Err(storage());
    }
    Ok(())
}

fn unique_dependency_roots(roots: &[String]) -> Result<(), EngineError> {
    if roots.is_empty()
        || roots.len() > project_analysis::MAX_PROGRAMS
        || roots.iter().any(|root| !project_analysis::valid_path(root))
        || roots
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != roots.len()
    {
        return Err(EngineError::Invalid(
            "Unique exact dependency root paths required",
        ));
    }
    Ok(())
}

fn confirmed_relation_job<'a>(
    record: &'a Record,
    project: &str,
) -> Result<&'a ProjectAnalysisJob, EngineError> {
    let spec = record
        .project_spec
        .as_ref()
        .filter(|spec| spec.link_guid_candidates)
        .ok_or(EngineError::Invalid(
            "A managed native relation job is required",
        ))?;
    if !spec.refresh_link_paths.is_empty() || !confirmed_relation_state(record, project, spec) {
        return Err(EngineError::Invalid(
            "Confirmed retained relation evidence for selected project required",
        ));
    }
    confirmed_output_digest(record)?;
    Ok(spec)
}

fn confirmed_c_export_job(record: &Record, project: &str) -> Result<(), EngineError> {
    let spec = record
        .project_spec
        .as_ref()
        .filter(|spec| spec.export_c)
        .ok_or(EngineError::Invalid(
            "C-export project analysis job required",
        ))?;
    if record.project_id != project || spec.project_id != project {
        return Err(EngineError::Invalid(
            "job does not belong to selected project",
        ));
    }
    if !confirmed_export_state(record, project, spec) {
        return Err(EngineError::Invalid(
            "verification requires retained, confirmed terminal job output",
        ));
    }
    confirmed_output_digest(record)
}

fn relation_result(
    record: &Record,
    project: &str,
    id: &str,
    roots: &[String],
    include_service: bool,
) -> Result<Value, EngineError> {
    let mut result = crate::project_relations::dependency_closure(
        &record.output,
        record.project_progress.as_ref().ok_or_else(storage)?,
        roots,
        include_service,
    )?;
    result["job_id"] = json!(id);
    result["project_id"] = json!(project);
    result["journal_sha256"] = json!(record.output_sha256);
    result["source_job_state"] = json!(record.state);
    result["read_only_partial_graph"] = json!(record.state != State::Succeeded);
    if record.state != State::Succeeded {
        result["complete_for_recorded_graph"] = json!(false);
        result["warning"] = json!(
            "Incomplete semantic evidence. Only retained verified edges are shown. Missing edges do not establish absence."
        );
    }
    Ok(result)
}

fn confirmed_closure_paths(
    closure: &Value,
    spec: &ProjectAnalysisJob,
) -> Result<Vec<String>, EngineError> {
    require_complete_graph(closure, spec)?;
    closure[closure_field(spec)]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?
        .iter()
        .map(|row| {
            row.as_str()
                .map(str::to_owned)
                .ok_or(EngineError::InvalidResponse)
        })
        .collect()
}

fn require_complete_graph(closure: &Value, spec: &ProjectAnalysisJob) -> Result<(), EngineError> {
    if closure["read_only_partial_graph"] != false || closure["complete_for_recorded_graph"] != true
    {
        return Err(EngineError::Invalid(
            "Partial graph is read-only and cannot select a new job",
        ));
    }
    if spec.include_conditional_dependencies && closure["service_evidence_included"] != true {
        return Err(EngineError::Invalid(
            "Selected relation job lacks conditional service evidence",
        ));
    }
    Ok(())
}

fn validate_closure_paths(paths: &[String], spec: &ProjectAnalysisJob) -> Result<(), EngineError> {
    if paths.is_empty()
        || paths.len() > spec.max_programs
        || paths.iter().any(|path| {
            !project_analysis::valid_path(path)
                || path == "/"
                || (spec.folder != "/" && !path.starts_with(&format!("{}/", spec.folder)))
        })
    {
        return Err(EngineError::Invalid(
            "Dependency closure exceeds selected folder or program limit",
        ));
    }
    Ok(())
}

fn frozen_dependency_selection(
    spec: &ProjectAnalysisJob,
    closure: &Value,
    source: &str,
    paths: Vec<String>,
) -> Result<DependencySelection, EngineError> {
    let selected = DependencySelection {
        source_job_id: source.into(),
        source_journal_sha256: closure["journal_sha256"]
            .as_str()
            .ok_or(EngineError::InvalidResponse)?
            .into(),
        source_scope_sha256: closure["scope_sha256"]
            .as_str()
            .ok_or(EngineError::InvalidResponse)?
            .into(),
        roots: spec.dependency_roots.clone(),
        program_paths: paths,
        include_conditional_dependencies: spec.include_conditional_dependencies,
    };
    if !selected.valid_for(spec) {
        return Err(EngineError::InvalidResponse);
    }
    Ok(selected)
}

fn restart_generation_confirmed(
    supervisor: Option<&crate::supervisor::Supervisor>,
    record: &Record,
) -> Result<(), EngineError> {
    let (Some(supervisor), Some(index), Some(old)) =
        (supervisor, record.worker_index, record.worker_pid)
    else {
        return Err(EngineError::Rejected(
            "Unconfirmed previous job requires operator recovery before startup".into(),
        ));
    };
    let pid = supervisor.pid(index)?;
    if pid.is_none_or(|pid| pid == old) {
        return Err(EngineError::Rejected(
            "Unconfirmed previous job: worker generation not changed".into(),
        ));
    }
    Ok(())
}

fn copy_generation_changed(
    supervisor: &crate::supervisor::Supervisor,
    snapshot: &Value,
) -> Result<bool, EngineError> {
    let index = snapshot["worker_index"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .ok_or(EngineError::InvalidResponse)?;
    let old = snapshot["worker_pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or(EngineError::InvalidResponse)?;
    let current = supervisor.pid(index)?;
    let stopped = supervisor.stopped(index)?;
    Ok((stopped && current.is_none()) || current.is_some_and(|pid| pid != old))
}

fn cross_copy_generations_confirmed(
    supervisor: Option<&crate::supervisor::Supervisor>,
    record: &Record,
) -> Result<bool, EngineError> {
    let Some(supervisor) = supervisor else {
        return Ok(false);
    };
    let Some(stages) = record.transfer_progress.as_ref().and_then(Value::as_object) else {
        return Ok(false);
    };
    let mut found = false;
    for stage in ["worker_source", "worker_destination"] {
        let Some(snapshot) = stages.get(stage) else {
            continue;
        };
        if !copy_generation_changed(supervisor, snapshot)? {
            return Ok(false);
        }
        found = true;
    }
    Ok(found)
}

fn restart_record_confirmed(
    supervisor: Option<&crate::supervisor::Supervisor>,
    record: &Record,
) -> Result<bool, EngineError> {
    if record.operation == "cross_project_copy" {
        return cross_copy_generations_confirmed(supervisor, record);
    }
    restart_generation_confirmed(supervisor, record)?;
    Ok(true)
}

fn reconcile_pending_copies(
    journal: &mut Journal,
    supervisor: &crate::supervisor::Supervisor,
) -> Result<(), EngineError> {
    let pending = journal
        .records
        .values()
        .filter(|r| r.operation == "cross_project_copy" && unresolved_record(r))
        .cloned()
        .collect::<Vec<_>>();
    for mut record in pending {
        if cross_copy_generations_confirmed(Some(supervisor), &record)? {
            confirm_termination(&mut record);
            journal.put(record)?;
        }
    }
    Ok(())
}

fn confirm_termination(record: &mut Record) {
    record.native_termination_confirmed = true;
    record.updated_at_ms = now();
}

fn worker_generation_changed(record: &Record, pid: Option<u32>, stopped: bool) -> bool {
    (stopped && pid.is_none())
        || pid.is_some() && record.worker_pid.is_some() && pid != record.worker_pid
}

fn unresolved_record(record: &Record) -> bool {
    record.state == State::OutcomeUnknown && !record.native_termination_confirmed
}

fn durable_prefix_event(
    record: &Record,
    progress: &Progress,
    event: &Value,
) -> Result<bool, EngineError> {
    if event["event"] != "durable_export_prefix" {
        return Ok(false);
    }
    if record.state != State::Running
        || event["path"].as_str() != progress.current_program.as_deref()
    {
        return Err(storage());
    }
    Ok(true)
}

fn checkpoint_record(
    record: &mut Record,
    progress: &Progress,
    event: Value,
) -> Result<(), EngineError> {
    if durable_prefix_event(record, progress, &event)? {
        record.durable_export = Some(event);
    } else {
        if matches!(
            event["event"].as_str(),
            Some("program_verified" | "program_export_checkpoint")
        ) && record
            .durable_export
            .as_ref()
            .is_some_and(|prefix| prefix["path"] == event["path"])
        {
            record.durable_export = None;
        }
        record.append_project_event(&event)?;
        record.project_progress = Some(progress.clone());
    }
    record.updated_at_ms = now();
    Ok(())
}

fn confirmed_discard(record: &Record, expected: &str) -> Result<(), EngineError> {
    if !record.state.terminal() || !record.native_termination_confirmed {
        return Err(EngineError::Invalid(
            "job is active or native termination unconfirmed",
        ));
    }
    if record.output_sha256 != expected {
        return Err(EngineError::Invalid(
            "output SHA-256 does not match job status",
        ));
    }
    Ok(())
}

fn discarded_record(record: &mut Record) {
    record.output.clear();
    record.output_discarded = true;
    record.durable_export = None;
    record.updated_at_ms = now();
}

fn analysis_export_context<'a>(
    work: &'a Work,
    cancel: &'a watch::Receiver<bool>,
) -> Result<Option<ExportContext<'a>>, EngineError> {
    let spec = work
        .project_analysis
        .as_ref()
        .ok_or(EngineError::Invalid("project analysis scope required"))?;
    if !spec.export_c {
        return Ok(None);
    }
    Ok(Some(ExportContext {
        transfers: work.transfers.as_ref().ok_or(EngineError::Configuration)?,
        job_id: work.id,
        resume: work.resume.as_ref(),
        cancel,
    }))
}

fn confirmed_script_code(
    transfers: &crate::transfer::Transfers,
    work: &Work,
    source: &crate::scripts::ScriptIdentity,
) -> Result<String, EngineError> {
    let snapshot = transfers.read_script(&work.project, &source.script_name)?;
    if snapshot.identity != *source {
        return Err(EngineError::Invalid(
            "stored script source SHA-256 differs from reviewed source",
        ));
    }
    Ok(snapshot.code)
}

fn apply_script_code(work: &mut Work, code: String) {
    work.request
        .body
        .as_mut()
        .expect("script body")
        .insert("code".into(), json!(code));
}

fn journal_usage(journal: &Journal) -> Value {
    json!({
        "retained_record_count":journal.records.values().filter(|record|
            !record.output_discarded).count(),
        "retained_record_limit":journal.limits.retained,
        "identity_count":journal.records.len(),"identity_limit":journal.limits.identities,
        "retained_output_budget_reserved_bytes":journal.records.values()
            .map(Record::output_budget).sum::<usize>(),
        "retained_output_budget_limit_bytes":journal.limits.output_bytes,
        "project_output_limit_bytes":MAX_PROJECT_OUTPUT,
        "linked_project_output_limit_bytes":MAX_LINK_OUTPUT,
    })
}

fn ordered_jobs<'a>(journal: &'a Journal, project: &str, compact: bool) -> Vec<&'a Record> {
    let mut records: Vec<_> = journal
        .records
        .values()
        .filter(|r| {
            r.project_id == project
                || (compact && r.destination_project_id.as_deref() == Some(project))
        })
        .collect();

    records.sort_by_key(|r| match active_job(r) {
        true => (false, r.sequence, r.job_id),
        false => (true, u64::MAX - r.created_at_ms, r.job_id),
    });
    records
}
fn listed_job_window(
    journal: &Journal,
    project: &str,
    offset: usize,
    limit: usize,
    compact: bool,
) -> Value {
    let records = ordered_jobs(journal, project, compact);
    let count = records.len();
    let jobs: Vec<_> = records
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|r| if compact { r.summary() } else { r.public() })
        .collect();
    json!({"project_id":project,"count":count,"offset":offset,
        "returned":jobs.len(),"next_offset":if offset.saturating_add(jobs.len())<count{
            Some(offset+jobs.len())
        }else{None},"jobs":jobs})
}

fn job_chunk_end(record: &Record, cursor: usize, max_bytes: usize) -> Result<usize, EngineError> {
    if cursor > record.output.len() || !record.output.is_char_boundary(cursor) {
        return Err(EngineError::Invalid("invalid output cursor"));
    }
    let end = char_boundary(&record.output, cursor.saturating_add(max_bytes));
    if end == cursor && cursor < record.output.len() {
        return Err(EngineError::Invalid(
            "max_bytes too small for next UTF-8 character",
        ));
    }
    Ok(end)
}

struct VerificationReport<'a> {
    record: &'a Record,
    spec: &'a ProjectAnalysisJob,
    checkpoint: &'a ProjectCheckpoint,
    artifacts: ArtifactAudit,
    planned: usize,
    complete_c: bool,
    stages: bool,
    firmware: bool,
}

fn confirmed_requested_stages(
    record: &Record,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    let spec = record
        .project_spec
        .as_ref()
        .expect("confirmed C-export spec");
    required_stages_ok(record, checkpoint, progress, planned)
        && optional_stages_ok(spec, checkpoint, progress, planned)
}
impl<'a> VerificationReport<'a> {
    fn prepare(
        record: &'a Record,
        checkpoint: &'a ProjectCheckpoint,
        progress: &Progress,
        paths: &std::collections::BTreeSet<String>,
        artifacts: ArtifactAudit,
    ) -> Self {
        let spec = record
            .project_spec
            .as_ref()
            .expect("confirmed C-export spec");
        let planned = paths.len();
        let firmware = checkpoint.firmware_verified(spec, progress, paths);
        let complete_c = artifacts.complete_c(planned, progress);
        let stages = confirmed_requested_stages(record, checkpoint, progress, planned);
        Self {
            record,
            spec,
            checkpoint,
            artifacts,
            planned,
            complete_c,
            stages,
            firmware,
        }
    }

    fn state(&self, project: &str, id: &str) -> Value {
        json!({"job_id":id,"project_id":project,"job_state":self.record.state,
            "journal_verified":true,"native_termination_confirmed":true,
            "planned_programs":self.planned,
            "verified_programs":self.checkpoint.verified.len(),
            "complete_c_coverage":self.complete_c,
            "all_requested_stages_succeeded":self.stages,
            "firmware_source_scope_verified":self.spec.firmware_sha256
                .as_ref().map(|_|self.firmware),
            "complete_requested_scope":self.complete_c&&self.stages&&self.firmware,
            "corpus_complete":false,"current_native_state_verified":false,
            "verification":"historical durable checkpoint and native C artifact readback; not current program state or complete semantic recovery"})
    }

    fn artifacts(&self) -> Value {
        json!({"artifacts_verified":self.artifacts.verified,
            "artifacts_unverified":self.planned-self.artifacts.verified,
            "functions_verified":self.artifacts.functions,
            "external_without_local_body":self.artifacts.external,
            "export_bytes_verified":self.artifacts.bytes,
            "problem_samples":self.artifacts.problems,
            "problem_samples_truncated":self.planned-self.artifacts.verified>32})
    }

    fn report(&self, project: &str, id: &str) -> Result<Value, EngineError> {
        let mut result = self.state(project, id);
        let artifacts = self.artifacts();
        result
            .as_object_mut()
            .ok_or_else(storage)?
            .extend(artifacts.as_object().ok_or_else(storage)?.clone());
        Ok(result)
    }
}

fn confirmed_relation_state(record: &Record, project: &str, spec: &ProjectAnalysisJob) -> bool {
    record.project_id == project
        && spec.project_id == project
        && (record.state == State::Succeeded
            || review::warning_only(record)
            || review::incomplete_export(record))
        && record.native_termination_confirmed
        && !record.output_discarded
        && !record.output_truncated
}

fn confirmed_export_state(record: &Record, project: &str, spec: &ProjectAnalysisJob) -> bool {
    record.project_id == project
        && spec.project_id == project
        && record.state.terminal()
        && record.native_termination_confirmed
        && !record.output_discarded
        && !record.output_truncated
}

fn closure_field(spec: &ProjectAnalysisJob) -> &'static str {
    if spec.include_conditional_dependencies {
        "dependency_paths"
    } else {
        "native_import_paths"
    }
}

fn prior_scope_result(
    previous: &Record,
    args: &ProjectAnalysisJob,
) -> Result<(ResumePlan, Option<DependencySelection>), EngineError> {
    let plan = resume_plan(previous, args)?;
    let selection = previous.dependency_selection.clone();
    if selection
        .as_ref()
        .is_some_and(|scope| !scope.valid_for(args))
    {
        return Err(EngineError::Invalid("Saved dependency selection differs"));
    }
    Ok((plan, selection))
}

fn confirmed_lease_result(
    lease: &ProjectLease<'_>,
    result: Result<Value, EngineError>,
) -> Result<Value, EngineError> {
    if lease.confirmed() {
        result
    } else {
        Err(EngineError::OutcomeUnknown)
    }
}

fn worker_pending_records(journal: &Journal, index: usize) -> Vec<Record> {
    journal
        .records
        .values()
        .filter(|record| record.worker_index == Some(index) && unresolved_record(record))
        .cloned()
        .collect()
}

fn prior_resume_data(
    journal: &Journal,
    args: &ProjectAnalysisJob,
) -> Result<Option<(ResumePlan, Option<DependencySelection>)>, EngineError> {
    prior_record(journal, args)?
        .map(|previous| prior_scope_result(previous, args))
        .transpose()
}
impl Jobs {
    /// Close admission under the same lock as record_admission. Only project
    /// analysis can stop at a saved boundary after native dispatch.
    pub fn begin_shutdown(&self) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        journal.stopping = true;
        for (id, sender) in &journal.cancellations {
            if journal
                .records
                .get(id)
                .is_some_and(|r| r.project_spec.is_some())
            {
                sender.send_replace(true);
            }
        }
        Ok(())
    }

    /// execute owns the receiver until it has persisted the final receipt.
    pub async fn drain_for_shutdown(&self, budget: Duration) -> Result<(), EngineError> {
        self.begin_shutdown()?;
        let active = {
            let journal = self.journal.lock().map_err(|_| storage())?;
            journal.cancellations.values().cloned().collect::<Vec<_>>()
        };
        tokio::time::timeout(budget, async {
            for sender in active {
                sender.closed().await;
            }
        })
        .await
        .map_err(|_| EngineError::Rejected("Job shutdown deadline exceeded".into()))?;
        let journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed || !journal.cancellations.is_empty() {
            return Err(storage());
        }
        Ok(())
    }

    pub fn open(
        root: &Path,
        supervisor: Option<crate::supervisor::Supervisor>,
        scripts: bool,
    ) -> Result<Self, EngineError> {
        Ok(Self {
            journal: Arc::new(Mutex::new(Journal::open(root)?)),
            supervisor,
            scripts,
            changed: watch::channel(()).0,
            telemetry: Default::default(),
            script_gate: Arc::new(tokio::sync::Mutex::new(())),
        })
    }
    pub fn capacity_settings(&self) -> Result<Value, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        let mut usage = journal_usage(&journal);
        usage["unlimited_retained_records"] = json!(journal.limits.retained.is_none());
        Ok(usage)
    }
    pub(crate) fn set_capacity_settings(
        &self,
        limits: crate::job_capacity::Limits,
    ) -> Result<Value, EngineError> {
        limits.validate()?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        crate::job_capacity::persist(&journal.dir, limits)?;
        journal.limits = limits;
        drop(journal);
        self.capacity_settings()
    }
    pub fn scripts_enabled(&self) -> bool {
        self.scripts
    }
    pub fn reconcile_restart(&self) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let pending = journal
            .records
            .values()
            .filter(|record| unresolved_record(record))
            .cloned()
            .collect::<Vec<_>>();
        for mut record in pending {
            if restart_record_confirmed(self.supervisor.as_ref(), &record)? {
                confirm_termination(&mut record);
                journal.put(record)?;
            }
        }
        Ok(())
    }
    fn unresolved(&self, project: &str) -> Result<bool, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        Ok(journal.records.values().any(|record| {
            (record.project_id == project
                || record.destination_project_id.as_deref() == Some(project))
                && active_job(record)
        }))
    }
    pub fn status(&self, id: &str) -> Result<Value, EngineError> {
        let record = self.stored_record(id)?;
        let mut result = record.public();
        review::attach(&record, &mut result)?;
        Ok(result)
    }

    fn stored_record(&self, id: &str) -> Result<Record, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        journal
            .records
            .get(&job_id(id)?)
            .cloned()
            .ok_or(EngineError::Invalid("unknown job_id"))
    }

    /// Compute a directed closure from a confirmed native relation job.
    pub fn firmware_dependency_closure(
        &self,
        project: &str,
        id: &str,
        roots: &[String],
    ) -> Result<Value, EngineError> {
        unique_dependency_roots(roots)?;
        let record = self.stored_record(id)?;
        let spec = confirmed_relation_job(&record, project)?;
        relation_result(&record, project, id, roots, spec.link_service_evidence)
    }

    fn confirmed_project_record(&self, project: &str, id: &str) -> Result<Record, EngineError> {
        let record = self.stored_record(id)?;
        confirmed_c_export_job(&record, project)?;
        Ok(record)
    }

    async fn audit_project_artifacts(
        &self,
        record: &Record,
        transfers: &crate::transfer::Transfers,
    ) -> Result<Value, EngineError> {
        let progress = record.project_progress.as_ref().ok_or_else(storage)?;
        let checkpoint = ProjectCheckpoint::parse(&record.output)?;
        let paths = checkpoint.paths(progress)?;
        let mut artifacts = ArtifactAudit::default();
        artifacts
            .inspect_all(&paths, &checkpoint, transfers)
            .await?;
        VerificationReport::prepare(record, &checkpoint, progress, &paths, artifacts)
            .report(&record.project_id, &record.job_id.to_string())
    }

    pub async fn verify_project_analysis(
        &self,
        project: &str,
        id: &str,
        transfers: &crate::transfer::Transfers,
    ) -> Result<Value, EngineError> {
        let record = self.confirmed_project_record(project, id)?;
        let mut result = self.audit_project_artifacts(&record, transfers).await?;
        review::attach(&record, &mut result)?;
        result["job_id"] = json!(id);
        Ok(result)
    }

    pub fn discard_output(&self, id: &str, expected_sha256: &str) -> Result<Value, EngineError> {
        let id = job_id(id)?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal
            .records
            .get(&id)
            .cloned()
            .ok_or(EngineError::Invalid("unknown job_id"))?;
        confirmed_discard(&record, expected_sha256)?;
        if !record.output_discarded {
            discarded_record(&mut record);
            journal.put(record.clone())?;
        }
        Ok(record.public())
    }

    pub fn list(&self, project: &str, offset: usize, limit: usize) -> Result<Value, EngineError> {
        self.list_view(project, offset, limit, false)
    }
    pub(crate) fn list_view(
        &self,
        project: &str,
        offset: usize,
        limit: usize,
        compact: bool,
    ) -> Result<Value, EngineError> {
        if limit == 0 || limit > 100 {
            return Err(EngineError::Invalid("limit must be 1..100"));
        }
        let journal = self.journal.lock().map_err(|_| storage())?;
        let mut result = listed_job_window(&journal, project, offset, limit, compact);
        result["journal_healthy"] = json!(!journal.failed);
        result["queue_limit"] = json!(queue::PER_PROJECT);
        let usage = journal_usage(&journal);
        result
            .as_object_mut()
            .ok_or_else(storage)?
            .extend(usage.as_object().ok_or_else(storage)?.clone());
        Ok(result)
    }

    pub fn read(&self, id: &str, cursor: usize, max_bytes: usize) -> Result<Value, EngineError> {
        if max_bytes == 0 || max_bytes > MAX_READ {
            return Err(EngineError::Invalid("max_bytes must be 1..65536"));
        }
        let journal = self.journal.lock().map_err(|_| storage())?;
        let record = journal
            .records
            .get(&job_id(id)?)
            .ok_or(EngineError::Invalid("unknown job_id"))?;
        let end = job_chunk_end(record, cursor, max_bytes)?;
        Ok(json!({"job_id":id,"cursor":cursor,"next_cursor":end,
            "output":&record.output[cursor..end],
            "eof":record.state.terminal()&&end==record.output.len(),
            "state":record.state,"output_truncated":record.output_truncated,
            "output_discarded":record.output_discarded}))
    }
    pub fn cancel(&self, id: &str) -> Result<Value, EngineError> {
        let id = job_id(id)?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal
            .records
            .get(&id)
            .cloned()
            .ok_or(EngineError::Invalid("unknown job_id"))?;
        if record.state.terminal() {
            return Ok(record.public());
        }
        let sender = journal.cancellations.get(&id).ok_or_else(storage)?.clone();
        record.cancel_requested = true;
        record.updated_at_ms = now();
        journal.put(record.clone())?;
        sender.send_replace(true);
        Ok(record.public())
    }

    pub async fn start_script(
        &self,
        pool: &ProjectPool,
        args: ScriptJob,
    ) -> Result<Value, EngineError> {
        self.start_script_source(pool, args, None).await
    }

    fn saved_script(&self, work: &Work) -> Result<Option<Value>, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        journal
            .records
            .get(&work.id)
            .map(|record| identical_job(record, &work.fingerprint()?))
            .transpose()
    }

    pub async fn start_stored_script(
        &self,
        pool: &ProjectPool,
        args: StoredScriptJob,
        transfers: &crate::transfer::Transfers,
    ) -> Result<Value, EngineError> {
        if !self.scripts {
            return Err(EngineError::Invalid("managed script execution is disabled"));
        }
        let source = stored_script_source(&args)?;
        let mut work = stored_script_work(args, source.clone())?;
        if let Some(record) = self.saved_script(&work)? {
            return Ok(record);
        }
        let code = confirmed_script_code(transfers, &work, &source)?;
        apply_script_code(&mut work, code);
        self.start(pool, work).await
    }

    async fn start_script_source(
        &self,
        pool: &ProjectPool,
        args: ScriptJob,
        source: Option<crate::scripts::ScriptIdentity>,
    ) -> Result<Value, EngineError> {
        if !self.scripts {
            return Err(EngineError::Invalid("managed script execution is disabled"));
        }
        validate_script(&args)?;
        self.start(pool, script_work(args, source)?).await
    }

    pub async fn start_behavior(
        &self,
        pool: &ProjectPool,
        args: BehaviorJob,
    ) -> Result<Value, EngineError> {
        self.start(pool, behavior_work(args)?).await
    }

    pub async fn start_project_analysis(
        &self,
        pool: &ProjectPool,
        args: ProjectAnalysisJob,
    ) -> Result<Value, EngineError> {
        self.start_project_analysis_with_export(pool, args, None)
            .await
    }

    // Omitted firmware stages on a UUID retry must retain the original plan,
    // even after an engine upgrade. saved_analysis still checks the full fingerprint.
    pub(crate) fn saved_firmware_plan(
        &self,
        spec: &ProjectAnalysisJob,
    ) -> Result<Option<ProjectAnalysisJob>, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        Ok(journal
            .records
            .get(&job_id(&spec.job_id)?)
            .and_then(|record| record.project_spec.as_ref())
            .filter(|prior| {
                prior.project_id == spec.project_id && prior.firmware_sha256 == spec.firmware_sha256
            })
            .cloned())
    }

    fn saved_analysis(
        &self,
        work: &mut Work,
        args: &ProjectAnalysisJob,
    ) -> Result<Option<Value>, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        if let Some(record) = journal.records.get(&work.id) {
            return identical_job(record, &work.fingerprint()?).map(Some);
        }
        if let Some((plan, selection)) = prior_resume_data(&journal, args)? {
            work.dependency_selection = selection;
            work.resume = Some(plan);
        }
        Ok(None)
    }

    pub async fn start_project_analysis_with_export(
        &self,
        pool: &ProjectPool,
        args: ProjectAnalysisJob,
        transfers: Option<crate::transfer::Transfers>,
    ) -> Result<Value, EngineError> {
        let id = validate_analysis_request(&args, transfers.is_some())?;
        let mut work = analysis_work(&args, id, transfers);
        if let Some(existing) = self.saved_analysis(&mut work, &args)? {
            return Ok(existing);
        }
        if args.dependency_job_id.is_some() && work.dependency_selection.is_none() {
            work.dependency_selection = Some(self.resolve_dependency_selection(&args)?);
        }
        self.start(pool, work).await
    }

    fn resolve_dependency_selection(
        &self,
        spec: &ProjectAnalysisJob,
    ) -> Result<DependencySelection, EngineError> {
        let source = spec.dependency_job_id.as_ref().ok_or(EngineError::Invalid(
            "A confirmed relation job must be selected",
        ))?;
        let closure =
            self.firmware_dependency_closure(&spec.project_id, source, &spec.dependency_roots)?;
        let paths = confirmed_closure_paths(&closure, spec)?;
        validate_closure_paths(&paths, spec)?;
        frozen_dependency_selection(spec, &closure, source, paths)
    }

    fn record_admission(
        &self,
        work: &Work,
        fingerprint: String,
        sender: watch::Sender<bool>,
    ) -> Result<Admission, EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        if let Some(record) = journal.records.get(&work.id) {
            return Ok(Admission::Existing(identical_job(record, &fingerprint)?));
        }
        admit_work(&journal, work)?;
        let mut record = accepted_record(work, fingerprint);
        journal.sequence = journal.sequence.checked_add(1).ok_or_else(storage)?;
        record.sequence = journal.sequence;
        record.read_plan = queue::ReadPlan::from_work(work);
        journal.put(record.clone())?;
        journal.cancellations.insert(work.id, sender);
        Ok(Admission::New(Box::new(record)))
    }

    async fn start(&self, pool: &ProjectPool, work: Work) -> Result<Value, EngineError> {
        validate_work(&work)?;
        let fingerprint = work.fingerprint()?;
        let (sender, receiver) = watch::channel(false);
        let record = match self.record_admission(&work, fingerprint, sender)? {
            Admission::Existing(value) => return Ok(value),
            Admission::New(record) => *record,
        };
        let jobs = self.clone();
        let pool = pool.clone();
        tokio::spawn(async move {
            jobs.execute(pool, work, receiver).await;
        });
        Ok(record.public())
    }

    pub async fn start_cross_project_copy(
        &self,
        pool: &ProjectPool,
        spec: CrossProjectCopyJob,
        transfers: crate::transfer::Transfers,
    ) -> Result<Value, EngineError> {
        let work = copy_work(spec, transfers)?;
        self.start(pool, work).await
    }

    fn transfer_stage(&self, id: Uuid, stage: &str, evidence: Value) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal.records.get(&id).cloned().ok_or_else(storage)?;
        let mut progress = record.transfer_progress.take().unwrap_or_else(|| json!({}));
        if !progress.is_object() {
            return Err(storage());
        }
        progress[stage] = evidence;
        record.transfer_progress = Some(progress);
        if stage != "admitted" {
            if record.state == State::Accepted && record.cancel_requested {
                return Err(EngineError::Queue("cancelled"));
            }
            record.started_at_ms.get_or_insert_with(now);
            record.state = State::Running;
        }
        record.updated_at_ms = now();
        journal.put(record)
    }

    fn snapshot_held_worker(
        &self,
        work_id: Uuid,
        lease: &ProjectLease<'_>,
        project: &str,
        stage: &str,
    ) -> Result<(), EngineError> {
        let supervisor = self.supervisor.as_ref().ok_or(EngineError::Invalid(
            "Verified native worker supervisor required for durable cross-project copy",
        ))?;
        let index = lease.worker_index();
        let pid = supervisor.pid(index)?.ok_or(EngineError::Invalid(
            "Cannot identify native worker process before cross-project transfer",
        ))?;
        self.transfer_stage(
            work_id,
            stage,
            json!({
                "project_id":project,"worker_index":index,"worker_pid":pid
            }),
        )
    }

    async fn run_cross_copy(
        &self,
        pool: &ProjectPool,
        work: &Work,
        spec: &CrossProjectCopyJob,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Value, EngineError> {
        self.transfer_stage(work.id, "admitted", copy_admission(spec))?;
        self.cross_copy_preflight(pool, spec).await?;
        if *cancel.borrow() {
            return Err(EngineError::Invalid("Copy cancelled before export"));
        }
        let exported = self.cross_copy_export(pool, work, spec).await?;
        if *cancel.borrow() {
            return Err(EngineError::Invalid("Copy cancelled before import"));
        }
        let imported = self.cross_copy_import(pool, work, spec, &exported).await?;
        let receipts = CopyReceipts {
            exported: &exported.payload,
            imported: &imported,
        };
        self.cross_copy_readback(pool, work, spec, receipts).await
    }

    async fn cross_copy_preflight(
        &self,
        pool: &ProjectPool,
        spec: &CrossProjectCopyJob,
    ) -> Result<(), EngineError> {
        let folder = domain_parent(&spec.source_program_path);
        let source = exact_project_listing(pool, &spec.source_project_id, folder).await?;
        let source_files = matching_project_files(&source, &spec.source_program_path)?;
        if source_files.len() != 1 {
            return Err(EngineError::Invalid(
                "Exact source program path unavailable",
            ));
        }
        let source_type = source_files[0]["content_type"]
            .as_str()
            .ok_or(EngineError::InvalidResponse)?;
        if !source_type.to_ascii_lowercase().contains("program") {
            return Err(EngineError::Invalid(
                "Source is not a native Ghidra program",
            ));
        }
        self.cross_copy_empty_target(pool, spec).await?;
        Ok(())
    }

    async fn cross_copy_empty_target(
        &self,
        pool: &ProjectPool,
        spec: &CrossProjectCopyJob,
    ) -> Result<(), EngineError> {
        let listing =
            exact_project_listing(pool, &spec.destination_project_id, &spec.target_folder).await?;
        let path = destination_path(&spec.target_folder, &spec.target_name);
        if !matching_project_files(&listing, &path)?.is_empty() {
            return Err(EngineError::CallerRejected(
                "Destination already exists; cross-project copy never overwrites".into(),
            ));
        }
        Ok(())
    }

    async fn cross_copy_export(
        &self,
        pool: &ProjectPool,
        work: &Work,
        spec: &CrossProjectCopyJob,
    ) -> Result<ExportedCopy, EngineError> {
        let workspace = format!("cross-project-transfers/{}.gzf", work.id);
        let transfers = copy_transfers(work)?;
        let mut lease = pool.lease(&spec.source_project_id).await?;
        self.snapshot_held_worker(work.id, &lease, &spec.source_project_id, "worker_source")?;
        let request = copy_export_request(spec, &workspace);
        let export = transfers.export_program_leased(&mut lease, request).await?;
        confirmed_copy_digest(&export, &workspace)?;
        self.transfer_stage(work.id, "export", export.clone())?;
        Ok(ExportedCopy {
            workspace,
            payload: export,
        })
    }

    async fn cross_copy_import(
        &self,
        pool: &ProjectPool,
        work: &Work,
        spec: &CrossProjectCopyJob,
        exported: &ExportedCopy,
    ) -> Result<Value, EngineError> {
        let transfers = copy_transfers(work)?;
        let digest = confirmed_copy_digest(&exported.payload, &exported.workspace)?;
        let mut lease = pool.lease(&spec.destination_project_id).await?;
        self.snapshot_held_worker(
            work.id,
            &lease,
            &spec.destination_project_id,
            "worker_destination",
        )?;
        let request = copy_import_request(spec, &exported.workspace);
        let response = transfers.import_program_leased(&mut lease, request).await?;
        verified_copy_import(spec, &response, digest).map_err(|_| EngineError::OutcomeUnknown)?;
        self.transfer_stage(work.id, "import", response.clone())?;
        Ok(response)
    }

    async fn cross_copy_readback(
        &self,
        pool: &ProjectPool,
        work: &Work,
        spec: &CrossProjectCopyJob,
        receipts: CopyReceipts<'_>,
    ) -> Result<Value, EngineError> {
        let target_path = destination_path(&spec.target_folder, &spec.target_name);
        let readback = self
            .read_copy_inventory(pool, spec, &target_path)
            .await
            .map_err(|_| EngineError::OutcomeUnknown)?;
        if !readback {
            return Err(EngineError::OutcomeUnknown);
        }
        let proof = copy_proof(spec, receipts.exported, receipts.imported, &target_path);
        self.transfer_stage(work.id, "readback", proof.clone())?;
        Ok(proof)
    }

    async fn read_copy_inventory(
        &self,
        pool: &ProjectPool,
        spec: &CrossProjectCopyJob,
        path: &str,
    ) -> Result<bool, EngineError> {
        let target =
            exact_project_listing(pool, &spec.destination_project_id, &spec.target_folder).await?;
        let destination = matching_project_files(&target, path)?;
        if destination.len() != 1 {
            return Ok(false);
        }
        let folder = domain_parent(&spec.source_program_path);
        let source = exact_project_listing(pool, &spec.source_project_id, folder).await?;
        let original = matching_project_files(&source, &spec.source_program_path)?;
        Ok(original.len() == 1 && original[0]["content_type"] == destination[0]["content_type"])
    }

    fn measure_execution(&self, started: std::time::Instant, result: &Result<Value, EngineError>) {
        let outcome = result.as_ref().map(|_| ());
        let native_error = EngineError::Rejected("Native job failed".into());

        let failed = result
            .as_ref()
            .is_ok_and(|value| value["success"] == false || value.get("error").is_some());
        self.measure(
            "job_execute",
            started,
            if failed { Err(&native_error) } else { outcome },
        );
    }
    async fn execute(&self, pool: ProjectPool, work: Work, mut cancel: watch::Receiver<bool>) {
        let started = std::time::Instant::now();
        let ready = self.await_turn(work.id, &mut cancel).await;
        self.measure("job_queue_wait", started, ready.as_ref().map(|_| ()));
        let started = std::time::Instant::now();
        let ready_to_run = ready.is_ok();
        let result = match ready {
            Ok(()) => self.run(&pool, &work, &mut cancel).await,
            Err(e) => Err(e),
        };
        if ready_to_run {
            self.measure_execution(started, &result);
        }
        let cancelled = *cancel.borrow();
        self.persist_completion(&work, result, cancelled);
    }

    fn persist_completion(&self, work: &Work, result: Result<Value, EngineError>, cancelled: bool) {
        let Ok(mut journal) = self.journal.lock() else {
            return;
        };
        let Some(record) = journal.records.get(&work.id).cloned() else {
            return;
        };
        let record = finished_record(record, work, result, cancelled);
        if let Err(error) = journal.put(record) {
            if let Some(t) = self.telemetry.get() {
                t.record_background_failure("ghidra.job", "journal_unavailable");
            }
            eprintln!("Managed job completion not persisted: {error}");
        }
        journal.cancellations.remove(&work.id);
        self.project_changed();
    }

    async fn run_analysis(
        &self,
        lease: &mut ProjectLease<'_>,
        work: &Work,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Value, EngineError> {
        self.mark_running(work.id, lease, None)?;
        let export = analysis_export_context(work, cancel)?;
        let selected = selected_analysis(work)?;
        let result = project_analysis::run(
            lease,
            &selected,
            cancel,
            RunResources {
                export,
                transfers: work.transfers.as_ref(),
            },
            |progress, event| self.checkpoint(work.id, progress, event),
        )
        .await;
        confirmed_lease_result(lease, result)
    }

    async fn run_native_job(
        &self,
        lease: &mut ProjectLease<'_>,
        work: &Work,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Value, EngineError> {
        checked_program_for_job(lease, &work.program).await?;
        if *cancel.borrow() {
            return Err(EngineError::Invalid("job cancelled before dispatch"));
        }
        let operation = Uuid::new_v4();
        self.mark_running(work.id, lease, Some(operation))?;
        lease
            .job_operation(&work.request, operation, Some(cancel))
            .await
    }

    fn try_script_permit(
        &self,
        work: &Work,
    ) -> Result<Option<tokio::sync::MutexGuard<'_, ()>>, EngineError> {
        if !work.script {
            return Ok(None);
        }
        let permit = self
            .script_gate
            .try_lock()
            .map_err(|_| EngineError::Invalid("script runtime busy"))?;
        Ok(Some(permit))
    }

    async fn run(
        &self,
        pool: &ProjectPool,
        work: &Work,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Value, EngineError> {
        if *cancel.borrow() {
            return Err(EngineError::Invalid("job cancelled before dispatch"));
        }
        if let Some(copy) = &work.cross_copy {
            return self.run_cross_copy(pool, work, copy, cancel).await;
        }
        let _script = self.try_script_permit(work)?;
        let mut lease = self.acquire(pool, work, cancel).await?;
        if work.project_analysis.is_some() {
            self.run_analysis(&mut lease, work, cancel).await
        } else {
            self.run_native_job(&mut lease, work, cancel).await
        }
    }

    fn running_pid(&self, index: usize) -> Result<Option<u32>, EngineError> {
        self.supervisor
            .as_ref()
            .map(|s| s.pid(index)?.ok_or(EngineError::OutcomeUnknown))
            .transpose()
    }
    fn mark_running(
        &self,
        id: Uuid,
        lease: &ProjectLease<'_>,
        operation: Option<Uuid>,
    ) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal.records.get(&id).cloned().ok_or_else(storage)?;
        record.worker_index = Some(lease.worker_index());
        record.worker_pid = self.running_pid(lease.worker_index())?;
        if record.cancel_requested {
            return Err(EngineError::Queue("cancelled"));
        }
        record.state = State::Running;
        record.read_plan = None;
        record.restored = false;
        record.native_operation_id = operation;
        record.started_at_ms = Some(now());
        record.updated_at_ms = now();
        journal.put(record)
    }

    fn checkpoint(&self, id: Uuid, progress: &Progress, event: Value) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal.records.get(&id).cloned().ok_or_else(storage)?;
        checkpoint_record(&mut record, progress, event)?;
        journal.put(record)
    }

    pub fn reconcile_worker(&self, index: usize) -> Result<(), EngineError> {
        let Some(supervisor) = &self.supervisor else {
            return Ok(());
        };
        let pid = supervisor.pid(index)?;
        let stopped = supervisor.stopped(index)?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        for mut record in worker_pending_records(&journal, index) {
            if worker_generation_changed(&record, pid, stopped) {
                confirm_termination(&mut record);
                journal.put(record)?;
            }
        }
        reconcile_pending_copies(&mut journal, supervisor)
    }

    pub fn ensure_project_available(&self, project: &str) -> Result<(), EngineError> {
        if self.unresolved(project)? {
            return Err(EngineError::CallerRejected(
                "Project has an active or unconfirmed managed job; inspect its status before continuing".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod corpus_journal_tests {
    use super::*;

    fn corpus_record(id: Uuid) -> Record {
        serde_json::from_value(json!({
            "job_id":id,"fingerprint":"fixture","project_id":"corpus-fixture",
            "program":"","operation":"project_analysis","state":"succeeded",
            "created_at_ms":0,"updated_at_ms":0,"worker_index":null,"worker_pid":null,
            "output":"","output_bytes":0,"output_sha256":"",
            "output_truncated":false,"output_discarded":false,
            "native_termination_confirmed":true,"error":null,
            "project_spec":{"job_id":id,"project_id":"corpus-fixture","export_c":true}
        }))
        .unwrap()
    }

    fn corpus_evidence(record: &mut Record) {
        for index in 0..265 {
            record
                .append_project_event(&json!({
                    "event":"program_analysis_verified","path":format!("/fixture/{index}"),
                    "evidence":"quoted \"GUID\" \\ path; ".repeat(440)
                }))
                .unwrap();
        }
    }

    fn stored_corpus(root: &Path) -> (Uuid, String, String) {
        let id = Uuid::new_v4();
        let mut record = corpus_record(id);
        assert_eq!(record.output_budget(), MAX_PROJECT_OUTPUT);
        corpus_evidence(&mut record);
        assert!(record.output.len() > MAX_OUTPUT);
        assert!(record.output.len() < MAX_PROJECT_OUTPUT);
        let expected = record.output.clone();
        let digest = record.output_sha256.clone();
        let too_large = json!({"event":"oversized","evidence":"x".repeat(MAX_PROJECT_OUTPUT)});
        assert!(record.append_project_event(&too_large).is_err());
        assert_eq!(record.output, expected);
        Journal::open(root).unwrap().put(record).unwrap();
        (id, expected, digest)
    }

    fn read_corpus(jobs: &Jobs, id: Uuid) -> String {
        let mut cursor = 0;
        let mut collected = String::new();
        loop {
            let page = jobs.read(&id.to_string(), cursor, MAX_READ).unwrap();
            collected.push_str(page["output"].as_str().unwrap());
            let next = page["next_cursor"].as_u64().unwrap() as usize;
            if page["eof"] == true {
                break;
            }
            assert!(next > cursor);
            cursor = next;
        }
        collected
    }

    fn verify_corpus(jobs: &Jobs, id: Uuid, expected: &str, digest: &str) {
        assert_eq!(read_corpus(jobs, id), expected);
        assert_eq!(
            jobs.status(&id.to_string()).unwrap()["output_sha256"],
            digest
        );
        let capacity = jobs.list("corpus-fixture", 0, 10).unwrap();
        assert_eq!(
            capacity["retained_output_budget_reserved_bytes"],
            MAX_PROJECT_OUTPUT
        );
        jobs.discard_output(&id.to_string(), digest).unwrap();
        assert_eq!(
            jobs.list("corpus-fixture", 0, 10).unwrap()["retained_output_budget_reserved_bytes"],
            0
        );
    }

    #[test]
    fn corpus_checkpoint_budget_and_cursor_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let (id, expected, digest) = stored_corpus(dir.path());
        let jobs = Jobs::open(dir.path(), None, false).unwrap();
        verify_corpus(&jobs, id, &expected, &digest);
    }

    fn linked_record(id: Uuid) -> Record {
        let mut record = corpus_record(id);
        record.project_spec.as_mut().unwrap().link_guid_candidates = true;
        record
    }

    fn warning_record() -> Record {
        let mut r = linked_record(Uuid::new_v4());
        r.state = State::Partial;
        r.project_progress = Some(Progress {
            stage: "finished".into(),
            total: 1,
            verified: 1,
            export_complete: 1,
            guid_discovery_incomplete: 1,
            service_evidence_incomplete: true,
            ..Default::default()
        });
        r.append_project_event(&json!({"event":"inventory","scope_sha256":"a".repeat(64)}))
            .unwrap();
        r.append_project_event(&json!({"event":"program_verified","path":"/a","name":"a",
            "guid_discovery":{"complete":false,"blocked_count":3,"samples":[
                {"state":"blocked","reason":"conflict","address":"1000"}]}}))
            .unwrap();
        r
    }

    #[test]
    fn warning_view_preserves_partial_state_and_blocks_job_selection() {
        let mut r = warning_record();
        let mut view = r.public();
        review::attach(&r, &mut view).unwrap();
        assert_eq!(view["analysis_outcome"], "completed_with_warnings");
        assert_eq!(view["state"], "partial");
        assert_eq!(view["manual_review"]["items"][0]["address"], "1000");
        assert_eq!(view["manual_review"]["omitted_objects"], 2);
        let closure = json!({"read_only_partial_graph":true,"complete_for_recorded_graph":false,"native_import_paths":["/a"]});
        assert!(confirmed_closure_paths(&closure, r.project_spec.as_ref().unwrap()).is_err());
        r.project_progress.as_mut().unwrap().failed = 1;
        assert!(!review::warning_only(&r));
    }

    fn missing_functions_fixture() -> (Record, Work, Progress, Value) {
        let id = Uuid::new_v4();
        let mut r = corpus_record(id);
        let work = analysis_work(r.project_spec.as_ref().unwrap(), id, None);
        let p = Progress {
            stage: "finished".into(),
            total: 1,
            verified: 1,
            export_incomplete: 1,
            functions_failed: 1,
            functions_succeeded: 3,
            ..Default::default()
        };
        r.append_project_event(&missing_function_event()).unwrap();
        let summary = json!({"event":"summary","success":false,"cancelled":false});
        r.project_progress = Some(p.clone());
        complete_success(&mut r, &work, summary.clone());
        (r, work, p, summary)
    }

    fn missing_function_event() -> Value {
        json!({"event":"program_verified","path":"/module",
            "export":{"artifact":{"workspace_path":"a.ndjson","coverage":{"failed":1}}}})
    }

    #[test]
    fn confirmed_missing_functions_are_partial_only_with_usable_output() {
        let (mut r, work, mut p, summary) = missing_functions_fixture();
        let mut view = r.public();
        review::attach(&r, &mut view).unwrap();
        assert_eq!(view["state"], "partial");
        assert_eq!(view["analysis_outcome"], "incomplete_c_export");
        assert_eq!(view["manual_review"]["items"][0]["reference"], "a.ndjson");
        verify_primary_failure_fields(&mut r, &work, &p, &summary);
        p.functions_succeeded = 0;
        r.project_progress = Some(p);
        complete_success(&mut r, &work, summary);
        assert_eq!(r.state, State::Failed);
    }

    fn verify_primary_failure_fields(r: &mut Record, work: &Work, p: &Progress, summary: &Value) {
        for key in [
            "functions_unknown",
            "functions_not_attempted",
            "failed",
            "skipped",
            "firmware_failed",
            "firmware_mapping_unavailable",
            "export_complete",
        ] {
            let mut invalid = json!(p);
            invalid[key] = json!(1);
            r.project_progress = Some(serde_json::from_value(invalid).unwrap());
            complete_success(r, work, summary.clone());
            assert_eq!(r.state, State::Failed, "{key}");
        }
    }

    fn incomplete_relation_record() -> Record {
        let mut r = linked_record(Uuid::new_v4());
        r.state = State::Failed;
        r.project_progress = Some(Progress {
            stage: "finished".into(),
            total: 2,
            verified: 2,
            export_complete: 1,
            export_incomplete: 1,
            functions_failed: 1,
            guid_candidate_pairs: 1,
            native_import_bindings: 1,
            ..Default::default()
        });
        append_incomplete_relation_record_events(&mut r);
        r
    }

    fn append_incomplete_relation_record_events(r: &mut Record) {
        let hash = "a".repeat(64);
        for event in [
            json!({"event":"inventory","scope_sha256":hash,"inventory_sha256":null,"programs":[{"path":"/a"},{"path":"/b"}]}),
            json!({"event":"guid_candidate_plan","scope_sha256":hash,"receipts":"native_source_v1","pairs":1}),
            json!({"event":"firmware_source_verified","scope_sha256":hash,"source":0,"edges":[[1,1,-1]],
                "verified":true,"resolved_calls":0,"workers":1,"batches":1,"relation_sha256":hash,
                "dispatch_relation_count":0,"relation_count":0,"interface_candidate_count":0}),
            json!({"event":"guid_candidate_summary","complete":true,"pairs":1,"resolved_calls":0,
                "dispatch_incomplete":false,"service_evidence_incomplete":false}),
        ] {
            r.append_project_event(&event).unwrap();
        }
    }

    #[test]
    fn incomplete_export_permits_only_a_verified_read_only_graph() {
        let mut r = incomplete_relation_record();
        let spec = confirmed_relation_job(&r, "corpus-fixture").unwrap();
        let closure = relation_result(&r, "corpus-fixture", "id", &["/a".into()], false).unwrap();
        assert_eq!(closure["source_job_state"], "failed");
        assert_eq!(closure["read_only_partial_graph"], true);
        assert_eq!(closure["dependency_paths"], json!(["/a", "/b"]));
        assert!(confirmed_closure_paths(&closure, spec).is_err());
        assert!(confirmed_relation_job(&r, "other").is_err());
        r.state = State::Partial;
        r.project_progress.as_mut().unwrap().functions_succeeded = 1;
        assert!(confirmed_relation_job(&r, "corpus-fixture").is_ok());
        assert_incomplete_export_rejects_lost_proofs(r);
    }

    fn service_warning_record() -> Record {
        let mut r = linked_record(Uuid::new_v4());
        r.state = State::Partial;
        let spec = r.project_spec.as_mut().unwrap();
        spec.export_c = false;
        spec.link_service_evidence = true;
        r.project_progress = Some(Progress {
            stage: "finished".into(),
            total: 2,
            verified: 2,
            guid_candidate_pairs: 1,
            service_evidence_incomplete: true,
            ..Default::default()
        });
        append_service_warning_record_events(&mut r);
        r
    }

    fn append_service_warning_record_events(r: &mut Record) {
        let hash = "b".repeat(64);
        for event in [
            json!({"event":"inventory","scope_sha256":hash,"inventory_sha256":null,"programs":[{"path":"/a"},{"path":"/b"}]}),
            json!({"event":"service_evidence_incomplete","path":"/a","bounded":true}),
            json!({"event":"guid_candidate_plan","scope_sha256":hash,"receipts":"native_source_v1","pairs":1}),
            json!({"event":"firmware_source_verified","scope_sha256":hash,"source":0,"edges":[[1,0,-1]],
                "verified":true,"resolved_calls":0,"workers":1,"batches":1,"relation_sha256":hash,
                "dispatch_relation_count":0,"relation_count":0,"interface_candidate_count":0}),
            json!({"event":"guid_candidate_summary","complete":true,"pairs":1,"resolved_calls":0,
                "dispatch_incomplete":false,"service_evidence_incomplete":true}),
        ] {
            r.append_project_event(&event).unwrap();
        }
    }

    #[test]
    fn service_only_warning_allows_readback_without_job_selection() {
        let r = service_warning_record();
        let spec = confirmed_relation_job(&r, "corpus-fixture").unwrap();
        let closure = relation_result(&r, "corpus-fixture", "id", &["/a".into()], true).unwrap();
        assert_eq!(closure["source_job_state"], "partial");
        assert_eq!(closure["read_only_partial_graph"], true);
        assert_eq!(closure["complete_for_recorded_graph"], false);
        assert!(confirmed_closure_paths(&closure, spec).is_err());
        assert_incomplete_export_rejects_lost_proofs(r);
    }

    fn assert_incomplete_export_rejects_lost_proofs(mut r: Record) {
        r.project_progress
            .as_mut()
            .unwrap()
            .guid_candidate_incomplete = true;
        assert!(confirmed_relation_job(&r, "corpus-fixture").is_err());
        r.project_progress
            .as_mut()
            .unwrap()
            .guid_candidate_incomplete = false;
        r.error = Some("transport error".into());
        assert!(confirmed_relation_job(&r, "corpus-fixture").is_err());
        r.error = None;
        r.native_termination_confirmed = false;
        assert!(confirmed_relation_job(&r, "corpus-fixture").is_err());
        r.native_termination_confirmed = true;
        r.output.push(' ');
        assert!(confirmed_relation_job(&r, "corpus-fixture").is_err());
    }

    #[test]
    fn linked_log_appends_once_and_recovers_only_the_published_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut r = linked_record(id);
        r.state = State::Running;
        let mut journal = Journal::open(dir.path()).unwrap();
        let event = json!({"event":"guid_candidate_pair_verified","target":"α".repeat(4096)});
        r.append_project_event(&event).unwrap();
        journal.put(r.clone()).unwrap();
        let path = dir
            .path()
            .join("analyzer-jobs")
            .join(format!(".job-events-{id}.tmp"));
        let file = std::fs::File::open(&path).unwrap();
        let batch = json!([{"event":"service_dependency_pair_verified"},event]);
        checkpoint_record(&mut r, &Progress::default(), batch).unwrap();
        journal.put(r.clone()).unwrap();
        verify_linked_log_prefix(&file, &r, &journal, id, &path);
        verify_linked_log_reopen(dir.path(), id, &r, journal, &path);
    }

    fn verify_linked_log_prefix(
        file: &std::fs::File,
        r: &Record,
        journal: &Journal,
        id: Uuid,
        path: &Path,
    ) {
        assert_eq!(file.metadata().unwrap().len(), r.output.len() as u64);
        assert_eq!(r.output.lines().count(), 3);
        assert_eq!(std::fs::read_to_string(path).unwrap(), r.output);
        assert!(journal.dir.metadata(format!("{id}.json")).unwrap().len() < r.output_bytes as u64);
    }

    fn verify_linked_log_reopen(dir: &Path, id: Uuid, r: &Record, journal: Journal, path: &Path) {
        drop(journal);
        std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b"uncommitted")
            .unwrap();
        let reopened = Journal::open(dir).unwrap();
        assert_eq!(reopened.records[&id].state, State::OutcomeUnknown);
        assert_eq!(reopened.records[&id].output, r.output);
        assert!(!path.exists());
        drop(reopened);
        assert_eq!(Journal::open(dir).unwrap().records[&id].output, r.output);
    }

    #[test]
    fn linked_log_rejects_modified_evidence_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut r = linked_record(id);
        r.state = State::Running;
        r.append_project_event(&json!({"event":"stored"})).unwrap();
        Journal::open(dir.path()).unwrap().put(r.clone()).unwrap();
        let path = dir
            .path()
            .join("analyzer-jobs")
            .join(format!(".job-events-{id}.tmp"));
        std::fs::write(path, r.output.replace("stored", "forged")).unwrap();
        assert!(Journal::open(dir.path()).is_err());
    }

    fn linked_large_checkpoint() -> Record {
        let mut record = linked_record(Uuid::new_v4());
        let pair = json!({"event":"guid_candidate_pair_verified",
            "source":"/module/path".repeat(12), "target":"/another/path".repeat(12),
            "relation_sha256":"a".repeat(64),"relation_count":1});
        let line = format!("{pair}\n");
        record.output = line.repeat(MAX_RECORD as usize / line.len());
        record.append_project_event(&pair).unwrap();
        record
    }

    #[test]
    fn linked_checkpoints_outgrow_plain_records_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut record = linked_large_checkpoint();
        record.job_id = id;
        let expected = record.output.clone();
        assert!(expected.len() > MAX_RECORD as usize);
        assert_eq!(record.output_budget(), expected.len());
        Journal::open(dir.path()).unwrap().put(record).unwrap();
        let jobs = Jobs::open(dir.path(), None, false).unwrap();
        let status = jobs.status(&id.to_string()).unwrap();
        assert_eq!(status["output_limit_bytes"], MAX_LINK_OUTPUT);
        assert_eq!(
            status["output_sha256"],
            format!("{:x}", Sha256::digest(&expected))
        );
        assert_eq!(read_corpus(&jobs, id), expected);
    }

    #[test]
    fn only_running_link_jobs_reserve_extra_capacity_and_never_exceed_global_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut journal = Journal::open(dir.path()).unwrap();
        let linked = linked_record(Uuid::new_v4());
        assert_eq!(linked.output_budget(), MAX_PROJECT_OUTPUT);
        assert_eq!(output_limit(None), MAX_OUTPUT);
        let work = analysis_work(linked.project_spec.as_ref().unwrap(), linked.job_id, None);
        for _ in 0..journal.limits.output_bytes / MAX_LINK_OUTPUT {
            assert!(!capacity_reserved(&journal, &work));
            let mut active = linked_record(Uuid::new_v4());
            active.state = State::Running;
            assert_eq!(active.output_budget(), MAX_LINK_OUTPUT);
            journal.records.insert(active.job_id, active);
        }
        assert!(capacity_reserved(&journal, &work));
        let plain = corpus_record(Uuid::new_v4());
        let work = analysis_work(plain.project_spec.as_ref().unwrap(), plain.job_id, None);
        journal.records.values_mut().next().unwrap().state = State::Succeeded;
        assert!(!capacity_reserved(&journal, &work));
    }

    #[test]
    fn linked_append_at_limit_preserves_the_prior_checkpoint() {
        let mut record = linked_record(Uuid::new_v4());
        let event = json!({"event":"summary"});
        record.output = "x".repeat(MAX_LINK_OUTPUT - event.to_string().len() - 1);
        record.append_project_event(&event).unwrap();
        let digest = record.output_sha256.clone();
        assert!(record.append_project_event(&event).is_err());
        assert_eq!(record.output.len(), MAX_LINK_OUTPUT);
        assert_eq!(record.output_sha256, digest);
    }

    fn selector_copy_fixture() -> CrossProjectCopyJob {
        CrossProjectCopyJob {
            job_id: Uuid::new_v4().to_string(),
            source_project_id: "ghp_source".into(),
            destination_project_id: "ghp_target".into(),
            source_program_path: "/firmware/program".into(),
            target_folder: "/renamed".into(),
            target_name: "program_copy".into(),
            mode: TransferMode::Copy,
        }
    }

    #[test]
    fn cross_project_selectors_never_accept_overlap_or_traversal() {
        let base = selector_copy_fixture();
        assert!(validate_copy_spec(&base).is_ok());
        let mut same = base.clone();
        same.destination_project_id = "ghp_source".into();
        assert!(validate_copy_spec(&same).is_err());
        let mut path = base.clone();
        path.source_program_path = "/../../etc/shadow".into();
        assert!(validate_copy_spec(&path).is_err());
        let mut target = base.clone();
        target.target_name = "../escape".into();
        assert!(validate_copy_spec(&target).is_err());
    }

    fn receipt_copy_fixture() -> CrossProjectCopyJob {
        CrossProjectCopyJob {
            job_id: Uuid::new_v4().to_string(),
            source_project_id: "s".into(),
            destination_project_id: "d".into(),
            source_program_path: "/a".into(),
            target_folder: "/".into(),
            target_name: "b".into(),
            mode: TransferMode::Move,
        }
    }

    #[test]
    fn cross_project_copy_receipt_never_claims_move_or_content_proof() {
        let spec = receipt_copy_fixture();
        let export = json!({"sha256":"a".repeat(64),"path":"cross-project-transfers/foo.gzf","size_bytes":10});
        let imported =
            json!({"sha256":"a".repeat(64),"result":{"success":true,"folder":"/","program":"b"}});
        assert!(confirmed_copy_digest(&export, "cross-project-transfers/foo.gzf").is_ok());
        assert!(verified_copy_import(&spec, &imported, export["sha256"].as_str().unwrap()).is_ok());
        let proof = copy_proof(&spec, &export, &imported, "/b");
        assert_eq!(proof["success"], true);
        assert_eq!(proof["copy_stage_complete"], true);
        assert_eq!(proof["source_deletion_performed"], false);
        assert_eq!(proof["move_complete"], false);
        assert_eq!(proof["content_identity_verified"], false);
    }

    fn interrupted_copy_record(id: Uuid) -> Record {
        Record {
            job_id: id,
            project_id: "ghp_origin".into(),
            destination_project_id: Some("ghp_dest".into()),
            operation: "cross_project_copy".into(),
            state: State::OutcomeUnknown,
            native_termination_confirmed: false,
            fingerprint: "immutable-fixture".into(),
            ..Default::default()
        }
    }

    #[test]
    fn interrupted_cross_project_copy_fences_source_and_destination_without_replay() {
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut journal = Journal::open(root.path()).unwrap();
        let record = interrupted_copy_record(id);
        journal.put(record).unwrap();
        drop(journal);
        let jobs = Jobs::open(root.path(), None, false).unwrap();
        jobs.reconcile_restart().unwrap();
        assert!(jobs.ensure_project_available("ghp_origin").is_err());
        assert!(jobs.ensure_project_available("ghp_dest").is_err());
        assert!(jobs.ensure_project_available("unrelated").is_ok());
        assert_eq!(
            jobs.status(&id.to_string()).unwrap()["state"],
            "outcome_unknown"
        );
    }
}
