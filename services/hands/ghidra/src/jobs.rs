//! Durable one-shot analysis operations. A lost client never authorizes replay.
//! Java has no generic interrupt endpoint; cancellation stops waiting only
//! after dispatch and requires explicit worker recovery for uncertain results.
use crate::{
    dispatch::NativeRequest,
    engine::{Arguments, EngineError},
    project_analysis::{self, ExportContext, Progress, ProjectAnalysisJob, ResumePlan},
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

const MAX_JOBS: usize = 256;
const MAX_IDENTITIES: usize = 16384;
const MAX_RECORD: u64 = 16 * 1024 * 1024;
// One-shot RPC results retain their existing contract. Project jobs keep
// structured evidence for up to 512 programs and need a larger checkpoint
// budget. Reserve capacity at admission, rather than silently dropping rows.
const MAX_OUTPUT: usize = 2 * 1024 * 1024;
const MAX_PROJECT_OUTPUT: usize = 6 * 1024 * 1024;
const MAX_RETAINED_OUTPUT_BUDGET: usize = MAX_JOBS * MAX_OUTPUT;
const MAX_INPUT: usize = 256 * 1024;
const MAX_READ: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum State {
    Accepted,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    OutcomeUnknown,
}
impl State {
    fn terminal(self) -> bool {
        !matches!(self, Self::Accepted | Self::Running)
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Record {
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
}
impl Record {
    fn output_budget(&self) -> usize {
        if self.output_discarded {
            0
        } else if self.project_spec.is_some() {
            MAX_PROJECT_OUTPUT
        } else {
            MAX_OUTPUT
        }
    }

    fn append_project_event(&mut self, event: &Value) -> Result<(), EngineError> {
        let text = serde_json::to_string(event).map_err(|_| storage())?;
        if self
            .output
            .len()
            .saturating_add(text.len())
            .saturating_add(1)
            > MAX_PROJECT_OUTPUT
        {
            return Err(EngineError::CallerRejected(
                "Project checkpoint output capacity reached; prior records retained".into(),
            ));
        }
        self.output.push_str(&text);
        self.output.push('\n');
        self.output_bytes = self.output.len();
        self.output_sha256 = format!("{:x}", Sha256::digest(self.output.as_bytes()));
        Ok(())
    }

    fn public(&self) -> Value {
        let mut result = serde_json::to_value(self).expect("serializable record");
        let object = result.as_object_mut().expect("record object");
        object.remove("output");
        object.remove("fingerprint");
        result["terminal"] = json!(self.state.terminal());
        result["retained_bytes"] = json!(self.output.len());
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
    EngineError::Rejected("Managed job journal unavailable or invalid".into())
}
fn job_id(value: &str) -> Result<Uuid, EngineError> {
    Uuid::parse_str(value).map_err(|_| EngineError::Invalid("job_id must be a UUID"))
}

struct Journal {
    dir: Dir,
    // Keep an exclusive OS lock for the lifetime of the router.
    _lock: std::fs::File,
    records: HashMap<Uuid, Record>,
    cancellations: HashMap<Uuid, watch::Sender<bool>>,
    failed: bool,
}
impl Journal {
    fn open(root: &Path) -> Result<Self, EngineError> {
        let parent = Dir::open_ambient_dir(root, ambient_authority()).map_err(|_| storage())?;
        match parent.create_dir("analyzer-jobs") {
            Ok(()) => {
                sync_directory(&parent)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(storage()),
        }
        let meta = parent
            .symlink_metadata("analyzer-jobs")
            .map_err(|_| storage())?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(storage());
        }
        let dir = parent.open_dir("analyzer-jobs").map_err(|_| storage())?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
        }
        let lock = dir.open_with(".lock", &options).map_err(|_| storage())?;
        if !lock.metadata().map_err(|_| storage())?.is_file() {
            return Err(storage());
        }
        let lock = lock.into_std();
        #[cfg(unix)]
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(
            |_| EngineError::Rejected("Another Ghidra router owns the job journal".into()),
        )?;
        #[cfg(not(unix))]
        return Err(EngineError::Configuration);
        let mut records = HashMap::new();
        for entry in dir.entries().map_err(|_| storage())? {
            let entry = entry.map_err(|_| storage())?;
            let name = entry.file_name();
            let name = name.to_str().ok_or_else(storage)?;
            if name == ".lock" {
                continue;
            }
            // A crash before atomic rename can leave a private temp file.
            // Retain it for inspection; never treat it as an executable record.
            if name.starts_with(".job-") && name.ends_with(".tmp") {
                continue;
            }
            let id = job_id(name.strip_suffix(".json").ok_or_else(storage)?)?;
            let meta = entry.metadata().map_err(|_| storage())?;
            if !meta.is_file() || meta.len() > MAX_RECORD || records.len() >= MAX_IDENTITIES {
                return Err(storage());
            }
            let mut options = OpenOptions::new();
            options.read(true);
            #[cfg(unix)]
            {
                use cap_std::fs::OpenOptionsExt;
                options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
            }
            let file = dir.open_with(name, &options).map_err(|_| storage())?;
            if !file.metadata().map_err(|_| storage())?.is_file() {
                return Err(storage());
            }
            let mut bytes = Vec::new();
            file.take(MAX_RECORD + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| storage())?;
            if bytes.len() as u64 > MAX_RECORD {
                return Err(storage());
            }
            let record: Record = serde_json::from_slice(&bytes).map_err(|_| storage())?;
            if record.job_id != id
                || record.project_spec.as_ref().is_some_and(|spec| {
                    record.dependency_selection.is_some() != spec.dependency_job_id.is_some()
                        || record
                            .dependency_selection
                            .as_ref()
                            .is_some_and(|scope| !scope.valid_for(spec))
                })
                || record.project_spec.is_none() && record.dependency_selection.is_some()
                || records.insert(id, record).is_some()
            {
                return Err(storage());
            }
        }
        let mut journal = Self {
            dir,
            _lock: lock,
            records,
            cancellations: HashMap::new(),
            failed: false,
        };
        // Accepted records have not been dispatched. Running records may have
        // reached Java; do not assume they were stopped when Rust disappeared.
        let interrupted: Vec<_> = journal
            .records
            .values()
            .filter(|r| !r.state.terminal())
            .cloned()
            .collect();
        for mut record in interrupted {
            let dispatched = record.state == State::Running;
            record.finish(
                if dispatched {
                    State::OutcomeUnknown
                } else {
                    State::Cancelled
                },
                None,
                Some("Analyzer restarted; job was not replayed".into()),
                !dispatched,
            );
            journal.put(record)?;
        }
        Ok(journal)
    }

    fn put(&mut self, record: Record) -> Result<(), EngineError> {
        if self.failed {
            return Err(storage());
        }
        let temp = format!(".job-{}.tmp", Uuid::new_v4());
        let target = format!("{}.json", record.job_id);
        let result = (|| {
            let bytes = serde_json::to_vec(&record).map_err(|_| storage())?;
            if bytes.len() as u64 > MAX_RECORD {
                return Err(storage());
            }
            let mut options = OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use cap_std::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = self.dir.open_with(&temp, &options).map_err(|_| storage())?;
            file.write_all(&bytes).map_err(|_| storage())?;
            file.sync_all().map_err(|_| storage())?;
            self.dir
                .rename(&temp, &self.dir, &target)
                .map_err(|_| storage())?;
            // Synchronize the directory entry, not only the file data.
            sync_directory(&self.dir)
        })();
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
impl DependencySelection {
    fn valid_for(&self, spec: &ProjectAnalysisJob) -> bool {
        let digest = |v: &str| v.len() == 64 && v.bytes().all(|c| c.is_ascii_hexdigit());
        spec.dependency_job_id.as_deref() == Some(&self.source_job_id)
            && Uuid::parse_str(&self.source_job_id).is_ok()
            && self.roots == spec.dependency_roots
            && self.include_conditional_dependencies == spec.include_conditional_dependencies
            && digest(&self.source_journal_sha256)
            && digest(&self.source_scope_sha256)
            && !self.program_paths.is_empty()
            && self.program_paths.len() <= spec.max_programs
            && self
                .program_paths
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                == self.program_paths.len()
            && self
                .roots
                .iter()
                .all(|root| self.program_paths.contains(root))
            && self.program_paths.iter().all(|path| {
                project_analysis::valid_path(path)
                    && path != "/"
                    && (spec.folder == "/" || path.starts_with(&format!("{}/", spec.folder)))
            })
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
        if let Some(source) = &self.source {
            identity["script_source"] = serde_json::to_value(source).map_err(|_| storage())?;
            if let Some(body) = identity["body"].as_object_mut() {
                body.remove("code");
            }
        }
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&identity).map_err(|_| storage())?)
        ))
    }
}

impl Jobs {
    pub fn open(
        root: &Path,
        supervisor: Option<crate::supervisor::Supervisor>,
        scripts: bool,
    ) -> Result<Self, EngineError> {
        Ok(Self {
            journal: Arc::new(Mutex::new(Journal::open(root)?)),
            supervisor,
            scripts,
            script_gate: Arc::new(tokio::sync::Mutex::new(())),
        })
    }
    pub fn scripts_enabled(&self) -> bool {
        self.scripts
    }
    /// Startup is fail-closed for previously dispatched jobs until a different
    /// supervisor generation is proven. The pool must separately verify idle.
    pub fn reconcile_restart(&self) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let pending: Vec<_> = journal
            .records
            .values()
            .filter(|r| r.state == State::OutcomeUnknown && !r.native_termination_confirmed)
            .cloned()
            .collect();
        for mut record in pending {
            let (Some(supervisor), Some(index), Some(old)) =
                (&self.supervisor, record.worker_index, record.worker_pid)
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
            record.native_termination_confirmed = true;
            record.updated_at_ms = now();
            journal.put(record)?;
        }
        Ok(())
    }
    fn unresolved(&self, project: &str) -> Result<bool, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        Ok(journal.records.values().any(|r| {
            r.project_id == project
                && (!r.state.terminal()
                    || r.state == State::OutcomeUnknown && !r.native_termination_confirmed)
        }))
    }
    pub fn status(&self, id: &str) -> Result<Value, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        let record = journal
            .records
            .get(&job_id(id)?)
            .ok_or(EngineError::Invalid("unknown job_id"))?;
        Ok(record.public())
    }
    /// Compute a directed closure from a confirmed native relation job.
    /// No worker allocation and no writes to the project or a graph database.
    pub fn firmware_dependency_closure(
        &self,
        project: &str,
        id: &str,
        roots: &[String],
    ) -> Result<Value, EngineError> {
        if roots.is_empty()
            || roots.len() > project_analysis::MAX_PROGRAMS
            || roots.iter().any(|p| !project_analysis::valid_path(p))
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
        let record = {
            let journal = self.journal.lock().map_err(|_| storage())?;
            journal
                .records
                .get(&job_id(id)?)
                .cloned()
                .ok_or(EngineError::Invalid("unknown job_id"))?
        };
        let spec = record
            .project_spec
            .as_ref()
            .filter(|s| s.link_guid_candidates)
            .ok_or(EngineError::Invalid(
                "A managed native relation job is required",
            ))?;
        if record.project_id != project
            || spec.project_id != project
            || record.state != State::Succeeded
            || !record.native_termination_confirmed
            || record.output_discarded
            || record.output_truncated
        {
            return Err(EngineError::Invalid(
                "Confirmed successful retained relation job for selected project required",
            ));
        }
        if record.output.len() != record.output_bytes
            || format!("{:x}", Sha256::digest(record.output.as_bytes())) != record.output_sha256
        {
            return Err(storage());
        }
        let mut result = crate::project_relations::dependency_closure(
            &record.output,
            record.project_progress.as_ref().ok_or_else(storage)?,
            roots,
            spec.link_service_evidence,
        )?;
        result["job_id"] = json!(id);
        result["project_id"] = json!(project);
        result["journal_sha256"] = json!(record.output_sha256);
        Ok(result)
    }

    /// Revalidate the retained checkpoint and every complete native C artifact
    /// without acquiring a worker or changing the saved project. This is proof
    /// of historical requested-scope coverage, not current native analysis or
    /// the semantic completeness of the firmware container.
    pub async fn verify_project_analysis(
        &self,
        project: &str,
        id: &str,
        transfers: &crate::transfer::Transfers,
    ) -> Result<Value, EngineError> {
        let record = {
            let journal = self.journal.lock().map_err(|_| storage())?;
            journal
                .records
                .get(&job_id(id)?)
                .cloned()
                .ok_or(EngineError::Invalid("unknown job_id"))?
        };
        let spec =
            record
                .project_spec
                .as_ref()
                .filter(|s| s.export_c)
                .ok_or(EngineError::Invalid(
                    "C-export project analysis job required",
                ))?;
        if record.project_id != project || spec.project_id != project {
            return Err(EngineError::Invalid(
                "job does not belong to selected project",
            ));
        }
        if !record.state.terminal()
            || !record.native_termination_confirmed
            || record.output_discarded
            || record.output_truncated
        {
            return Err(EngineError::Invalid(
                "verification requires retained, confirmed terminal job output",
            ));
        }
        if record.output.len() != record.output_bytes
            || format!("{:x}", Sha256::digest(record.output.as_bytes())) != record.output_sha256
        {
            return Err(storage());
        }
        let progress = record.project_progress.as_ref().ok_or_else(storage)?;
        let mut inventory = None;
        let mut firmware_inventory = None;
        let mut firmware_bindings = BTreeMap::new();
        let mut verified = BTreeMap::new();
        let mut summary = None;
        let mut relation_summary = None;
        for line in record.output.lines() {
            let event: Value = serde_json::from_str(line).map_err(|_| storage())?;
            match event["event"].as_str() {
                Some("inventory") if inventory.is_some() => return Err(storage()),
                Some("inventory") => inventory = Some(event),
                Some("firmware_inventory") if firmware_inventory.is_some() => return Err(storage()),
                Some("firmware_inventory") => firmware_inventory = Some(event),
                Some("firmware_section_verified") => {
                    let path = event["path"].as_str().ok_or_else(storage)?.to_owned();
                    if firmware_bindings.insert(path, event).is_some() {
                        return Err(storage());
                    }
                }
                Some("program_verified") => {
                    let path = event["path"].as_str().ok_or_else(storage)?.to_owned();
                    if verified.insert(path, event).is_some() {
                        return Err(storage());
                    }
                }
                Some("guid_candidate_summary") if relation_summary.is_some() => {
                    return Err(storage());
                }
                Some("guid_candidate_summary") => relation_summary = Some(event),
                Some("summary") if summary.is_some() => return Err(storage()),
                Some("summary") => summary = Some(event),
                _ => {}
            }
        }
        let inventory = inventory.ok_or(EngineError::Invalid(
            "job has no confirmed program inventory",
        ))?;
        let programs = inventory["programs"].as_array().ok_or_else(storage)?;
        let mut planned = std::collections::BTreeSet::new();
        for row in programs {
            let path = row["path"]
                .as_str()
                .filter(|p| project_analysis::valid_path(p))
                .ok_or_else(storage)?;
            if !planned.insert(path.to_owned()) {
                return Err(storage());
            }
        }
        if planned.len() > project_analysis::MAX_PROGRAMS
            || planned.len() != progress.total
            || verified.len() != progress.verified
            || verified.keys().any(|p| !planned.contains(p))
            || inventory["inventory_sha256"].as_str() != progress.inventory_sha256.as_deref()
        {
            return Err(storage());
        }
        let mut firmware_verified = spec.firmware_sha256.is_none();
        if let Some(expected) = &spec.firmware_sha256 {
            firmware_verified = false;
            if let Some(inv) = firmware_inventory.as_ref()
                && let Some(rows) = inv["planned"].as_array()
            {
                let source_paths: Option<std::collections::BTreeSet<_>> = rows
                    .iter()
                    .map(|r| r["path"].as_str().map(str::to_owned))
                    .collect();
                firmware_verified = inv["container_sha256"] == *expected
                    && rows.len() == progress.firmware_total
                    && progress.firmware_imported == planned.len()
                    && progress.firmware_failed == 0
                    && source_paths.as_ref() == Some(&planned)
                    && rows.len() == planned.len()
                    && firmware_bindings.len() == planned.len()
                    && rows.iter().all(|r| {
                        let Some(path) = r["path"].as_str() else {
                            return false;
                        };
                        let (Some(binding), Some(program)) =
                            (firmware_bindings.get(path), verified.get(path))
                        else {
                            return false;
                        };
                        let identity = &program["export"]["identity"];
                        binding["section_sha256"] == r["section_sha256"]
                            && identity["source_sha256"] == r["section_sha256"]
                            && identity["domain_file_id"] == binding["domain_file_id"]
                            && identity["language"] == binding["language"]
                            && r["section_sha256"]
                                .as_str()
                                .is_some_and(crate::firmware_job::valid_sha)
                            && binding["native_mapping_verified"] == true
                    });
            }
        }
        let mut artifacts_verified = 0usize;
        let mut functions = 0u64;
        let mut external = 0u64;
        let mut bytes = 0u64;
        let mut problems = Vec::new();
        for path in &planned {
            let problem = match verified.get(path) {
                None => Some("program has no verified checkpoint"),
                Some(row) if row["native_analyzed_flag"] != true => {
                    Some("native analysis not verified")
                }
                Some(row) => {
                    let identity = &row["export"]["identity"];
                    let artifact = &row["export"]["artifact"];
                    if identity["resume_identity_verified"] != true
                        || identity["function_count"] != row["function_count"]
                    {
                        Some("stable native export identity not verified")
                    } else if artifact["coverage"]["complete"] != true {
                        Some("C coverage incomplete")
                    } else {
                        match crate::project_export::verify_complete_export(
                            transfers, path, identity, artifact,
                        )
                        .await
                        {
                            Ok(proof) => {
                                artifacts_verified += 1;
                                functions =
                                    functions.checked_add(proof.functions).ok_or_else(storage)?;
                                external =
                                    external.checked_add(proof.external).ok_or_else(storage)?;
                                bytes = bytes.checked_add(proof.bytes).ok_or_else(storage)?;
                                None
                            }
                            Err(_) => Some(
                                "C artifact missing, altered or inconsistent with recorded inventory",
                            ),
                        }
                    }
                }
            };
            if let Some(reason) = problem
                && problems.len() < 32
            {
                problems.push(json!({"path":path,"reason":reason}));
            }
        }
        let complete_c = artifacts_verified == planned.len()
            && !planned.is_empty()
            && functions == progress.functions_succeeded
            && external == progress.external_without_local_body
            && bytes == progress.export_bytes
            && progress.export_complete == planned.len()
            && progress.functions_failed == 0
            && progress.functions_unknown == 0
            && progress.functions_not_attempted == 0
            && progress.export_incomplete == 0;
        let stages_succeeded = record.state == State::Succeeded
            && summary.as_ref().is_some_and(|s| s["success"] == true)
            && progress.verified == planned.len()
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
            && (!spec.apply_uefi_types
                || (progress.uefi_typing_verified == planned.len()
                    && verified
                        .values()
                        .all(|v| v["uefi_typing"]["complete"] == true)))
            && (!spec.propagate_uefi_tables
                || (progress.uefi_table_verified == planned.len()
                    && verified
                        .values()
                        .all(|v| v["uefi_tables"]["complete"] == true)))
            && (!spec.discover_uefi_guids
                || (progress.guid_discovery_verified == planned.len()
                    && verified
                        .values()
                        .all(|v| v["guid_discovery"]["complete"] == true)))
            && (!(spec.recover_direct_calls || spec.recover_functions)
                || verified
                    .values()
                    .all(|v| v["direct_call_recovery"]["converged"] == true))
            && (!spec.link_guid_candidates
                || relation_summary
                    .as_ref()
                    .is_some_and(|v| v["complete"] == true));
        Ok(
            json!({"job_id":id,"project_id":project,"job_state":record.state,
            "journal_verified":true,"native_termination_confirmed":true,
            "planned_programs":planned.len(),"verified_programs":verified.len(),
            "artifacts_verified":artifacts_verified,"artifacts_unverified":planned.len()-artifacts_verified,
            "functions_verified":functions,"external_without_local_body":external,"export_bytes_verified":bytes,
            "complete_c_coverage":complete_c,"all_requested_stages_succeeded":stages_succeeded,
            "firmware_source_scope_verified":spec.firmware_sha256.as_ref().map(|_|firmware_verified),
            "complete_requested_scope":complete_c && stages_succeeded && firmware_verified,
            "corpus_complete":false,"current_native_state_verified":false,
            "problem_samples":problems,"problem_samples_truncated":planned.len()-artifacts_verified>32,
            "verification":"historical durable checkpoint and native C artifact readback; not current program state or complete semantic recovery"}),
        )
    }

    /// Discard only retained output from a confirmed terminal job. Keep its
    /// identity, original result hash and state so the UUID cannot be replayed.
    pub fn discard_output(&self, id: &str, expected_sha256: &str) -> Result<Value, EngineError> {
        let id = job_id(id)?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal
            .records
            .get(&id)
            .cloned()
            .ok_or(EngineError::Invalid("unknown job_id"))?;
        if !record.state.terminal() || !record.native_termination_confirmed {
            return Err(EngineError::Invalid(
                "job is active or native termination unconfirmed",
            ));
        }
        if record.output_sha256 != expected_sha256 {
            return Err(EngineError::Invalid(
                "output SHA-256 does not match job status",
            ));
        }
        if !record.output_discarded {
            record.output.clear();
            record.output_discarded = true;
            record.durable_export = None;
            record.updated_at_ms = now();
            journal.put(record.clone())?;
        }
        Ok(record.public())
    }

    pub fn list(&self, project: &str, offset: usize, limit: usize) -> Result<Value, EngineError> {
        if limit == 0 || limit > 100 {
            return Err(EngineError::Invalid("limit must be 1..100"));
        }
        let journal = self.journal.lock().map_err(|_| storage())?;
        let mut records: Vec<_> = journal
            .records
            .values()
            .filter(|r| r.project_id == project)
            .collect();
        records.sort_by_key(|r| (std::cmp::Reverse(r.created_at_ms), r.job_id));
        let count = records.len();
        let jobs: Vec<_> = records
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(Record::public)
            .collect();
        Ok(
            json!({"project_id":project,"count":count,"offset":offset,"returned":jobs.len(),"next_offset":if offset.saturating_add(jobs.len())<count{Some(offset+jobs.len())}else{None},"jobs":jobs,
            "retained_record_count":journal.records.values().filter(|r|!r.output_discarded).count(),
            "retained_record_limit":MAX_JOBS,"identity_count":journal.records.len(),"identity_limit":MAX_IDENTITIES,
            "retained_output_budget_reserved_bytes":journal.records.values().map(Record::output_budget).sum::<usize>(),
            "retained_output_budget_limit_bytes":MAX_RETAINED_OUTPUT_BUDGET,
            "project_output_limit_bytes":MAX_PROJECT_OUTPUT}),
        )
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
        if cursor > record.output.len() || !record.output.is_char_boundary(cursor) {
            return Err(EngineError::Invalid("invalid output cursor"));
        }
        let end = char_boundary(&record.output, cursor.saturating_add(max_bytes));
        // Avoid an empty nonterminal chunk on a multi-byte codepoint.
        if end == cursor && cursor < record.output.len() {
            return Err(EngineError::Invalid(
                "max_bytes too small for next UTF-8 character",
            ));
        }
        Ok(
            json!({"job_id":id,"cursor":cursor,"next_cursor":end,"output":&record.output[cursor..end],
            "eof":record.state.terminal()&&end==record.output.len(),"state":record.state,
            "output_truncated":record.output_truncated,"output_discarded":record.output_discarded}),
        )
    }
    pub fn cancel(&self, id: &str) -> Result<Value, EngineError> {
        let id = job_id(id)?;
        let journal = self.journal.lock().map_err(|_| storage())?;
        let record = journal
            .records
            .get(&id)
            .cloned()
            .ok_or(EngineError::Invalid("unknown job_id"))?;
        if record.state.terminal() {
            return Ok(record.public());
        }
        let sender = journal.cancellations.get(&id).ok_or_else(storage)?;
        sender.send(true).map_err(|_| storage())?;
        // Never assert Java has stopped. Status becomes terminal only when
        // the executor has recorded its actual cancellation outcome.
        let mut result = record.public();
        result["cancel_requested"] = json!(true);
        result["native_termination_confirmed"] = json!(false);
        Ok(result)
    }

    pub async fn start_script(
        &self,
        pool: &ProjectPool,
        args: ScriptJob,
    ) -> Result<Value, EngineError> {
        self.start_script_source(pool, args, None).await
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
        if args.args.len() > 4096
            || !(1..=1800).contains(&args.timeout_seconds)
            || args.source_sha256.len() != 64
            || !args
                .source_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(EngineError::Invalid(
                "invalid stored script identity or timeout",
            ));
        }
        let source = crate::scripts::ScriptIdentity {
            script_name: args.script_name,
            source_sha256: args.source_sha256,
        };
        let mut work = Work {
            id: job_id(&args.job_id)?,
            project: args.project_id,
            program: args.program.clone(),
            script: true,
            source: Some(source.clone()),
            project_analysis: None,
            dependency_selection: None,
            transfers: None,
            resume: None,
            request: NativeRequest {
                method: Method::POST,
                path: "/run_script_inline".into(),
                query: BTreeMap::from([("program".into(), args.program)]),
                body: Some(Arguments::from_iter([
                    ("code".into(), json!("")),
                    ("args".into(), json!(args.args)),
                ])),
                timeout: Duration::from_secs(args.timeout_seconds),
            },
        };
        // An identical retry is a journal lookup, even when the workspace
        // source has since changed or disappeared. Never reload/re-execute it.
        {
            let journal = self.journal.lock().map_err(|_| storage())?;
            if journal.failed {
                return Err(storage());
            }
            if let Some(record) = journal.records.get(&work.id) {
                if record.fingerprint != work.fingerprint()? {
                    return Err(EngineError::Invalid(
                        "job_id already belongs to different arguments",
                    ));
                }
                return Ok(record.public());
            }
        }
        let snapshot = transfers.read_script(&work.project, &source.script_name)?;
        if snapshot.identity != source {
            return Err(EngineError::Invalid(
                "stored script source SHA-256 differs from reviewed source",
            ));
        }
        work.request
            .body
            .as_mut()
            .expect("script body")
            .insert("code".into(), json!(snapshot.code));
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
        if args.code.trim().is_empty()
            || args.code.len() > MAX_INPUT
            || args.args.len() > 4096
            || !(1..=1800).contains(&args.timeout_seconds)
        {
            return Err(EngineError::Invalid(
                "invalid script source, args or timeout",
            ));
        }
        let request = NativeRequest {
            method: Method::POST,
            path: "/run_script_inline".into(),
            query: BTreeMap::from([("program".into(), args.program.clone())]),
            body: Some(Arguments::from_iter([
                ("code".into(), json!(args.code)),
                ("args".into(), json!(args.args)),
            ])),
            timeout: Duration::from_secs(args.timeout_seconds),
        };
        self.start(
            pool,
            Work {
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
            },
        )
        .await
    }

    pub async fn start_behavior(
        &self,
        pool: &ProjectPool,
        args: BehaviorJob,
    ) -> Result<Value, EngineError> {
        let count = args
            .actions
            .split(',')
            .filter(|v| !v.trim().is_empty())
            .count() as u64;
        if count == 0
            || args.actions.len() > MAX_INPUT
            || !(1..=1800).contains(&args.timeout_seconds)
        {
            return Err(EngineError::Invalid("invalid action batch or timeout"));
        }
        let budget = count
            .checked_mul(args.timeout_seconds)
            .and_then(|v| v.checked_add(15))
            .filter(|v| *v <= 1815)
            .ok_or(EngineError::Invalid(
                "action batch exceeds managed job budget",
            ))?;
        let request = NativeRequest {
            method: Method::GET,
            path: "/decompile_function".into(),
            query: BTreeMap::from([
                ("program".into(), args.program.clone()),
                ("functions".into(), args.actions),
                ("timeout".into(), args.timeout_seconds.to_string()),
            ]),
            body: None,
            timeout: Duration::from_secs(budget),
        };
        self.start(
            pool,
            Work {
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
            },
        )
        .await
    }

    pub async fn start_project_analysis(
        &self,
        pool: &ProjectPool,
        args: ProjectAnalysisJob,
    ) -> Result<Value, EngineError> {
        self.start_project_analysis_with_export(pool, args, None)
            .await
    }

    pub async fn start_project_analysis_with_export(
        &self,
        pool: &ProjectPool,
        args: ProjectAnalysisJob,
        transfers: Option<crate::transfer::Transfers>,
    ) -> Result<Value, EngineError> {
        args.validate()?;
        if (args.export_c || args.firmware_sha256.is_some()) && transfers.is_none() {
            return Err(EngineError::Invalid(
                "Project C export or firmware import requires a configured Server workspace",
            ));
        }
        let id = job_id(&args.job_id)?;
        if args
            .resume_from
            .as_ref()
            .is_some_and(|p| job_id(p).ok() == Some(id))
        {
            return Err(EngineError::Invalid("Resume requires a new job UUID"));
        }
        let request = NativeRequest {
            method: Method::GET,
            path: "/list_project_files".into(),
            query: BTreeMap::from([("folder".into(), args.folder.clone())]),
            body: None,
            timeout: Duration::from_secs(args.timeout_seconds),
        };
        let mut work = Work {
            id,
            project: args.project_id.clone(),
            program: String::new(),
            request,
            script: false,
            source: None,
            project_analysis: Some(args.clone()),
            dependency_selection: None,
            transfers,
            resume: None,
        };
        // Identical retries remain lookups even if a prior job's output was
        // subsequently discarded.
        {
            let journal = self.journal.lock().map_err(|_| storage())?;
            if journal.failed {
                return Err(storage());
            }
            if let Some(existing) = journal.records.get(&id) {
                if existing.fingerprint != work.fingerprint()? {
                    return Err(EngineError::Invalid(
                        "job_id already belongs to different arguments",
                    ));
                }
                return Ok(existing.public());
            }
            if let Some(prior) = &args.resume_from {
                let previous = journal
                    .records
                    .get(&job_id(prior)?)
                    .ok_or(EngineError::Invalid("Unknown resume job"))?;
                if previous.project_id != args.project_id
                    || !previous.state.terminal()
                    || !previous.native_termination_confirmed
                    || previous.output_discarded
                    || !previous.project_spec.as_ref().is_some_and(|s| {
                        s.export_c
                            && s.folder == args.folder
                            && s.firmware_sha256 == args.firmware_sha256
                            && s.firmware_existing_folder == args.firmware_existing_folder
                            && s.repair_compact_pe_mappings == args.repair_compact_pe_mappings
                            && s.dependency_job_id == args.dependency_job_id
                            && s.dependency_roots == args.dependency_roots
                            && s.include_conditional_dependencies
                                == args.include_conditional_dependencies
                            && previous.dependency_selection.is_some()
                                == args.dependency_job_id.is_some()
                    })
                {
                    return Err(EngineError::Invalid(
                        "Resume requires a confirmed terminal C-export job of the same project and scope",
                    ));
                }
                let mut scope = None;
                let mut programs = BTreeMap::new();
                for line in previous.output.lines() {
                    let event: Value = serde_json::from_str(line).map_err(|_| storage())?;
                    if event["event"] == "inventory" {
                        scope = event["scope_sha256"].as_str().map(str::to_owned);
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
                }
                if let Some(prefix) = &previous.durable_export {
                    let path = prefix["path"].as_str().ok_or_else(storage)?.to_owned();
                    programs
                        .entry(path)
                        .or_insert_with(|| prefix["export"].clone());
                }
                if let Some(selection) = &previous.dependency_selection {
                    if !selection.valid_for(&args) {
                        return Err(EngineError::Invalid("Saved dependency selection differs"));
                    }
                    work.dependency_selection = Some(selection.clone());
                }
                work.resume = Some(ResumePlan {
                    scope_sha256: scope
                        .ok_or(EngineError::Invalid("Resume inventory not available"))?,
                    programs,
                });
            }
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
        if spec.include_conditional_dependencies && closure["service_evidence_included"] != true {
            return Err(EngineError::Invalid(
                "Selected relation job lacks conditional service evidence",
            ));
        }
        let paths = closure[if spec.include_conditional_dependencies {
            "dependency_paths"
        } else {
            "native_import_paths"
        }]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?
        .iter()
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or(EngineError::InvalidResponse)
        })
        .collect::<Result<Vec<_>, _>>()?;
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
        let selected = DependencySelection {
            source_job_id: source.clone(),
            source_journal_sha256: closure["journal_sha256"]
                .as_str()
                .ok_or(EngineError::InvalidResponse)?
                .to_owned(),
            source_scope_sha256: closure["scope_sha256"]
                .as_str()
                .ok_or(EngineError::InvalidResponse)?
                .to_owned(),
            roots: spec.dependency_roots.clone(),
            program_paths: paths,
            include_conditional_dependencies: spec.include_conditional_dependencies,
        };
        if !selected.valid_for(spec) {
            return Err(EngineError::InvalidResponse);
        }
        Ok(selected)
    }

    async fn start(&self, pool: &ProjectPool, work: Work) -> Result<Value, EngineError> {
        if work.project.trim().is_empty()
            || (work.project_analysis.is_none() && work.program.trim().is_empty())
            || work.program.len() > 4096
        {
            return Err(EngineError::Invalid("project_id and program required"));
        }
        let fingerprint = work.fingerprint()?;
        let (sender, receiver) = watch::channel(false);
        let record = {
            let mut journal = self.journal.lock().map_err(|_| storage())?;
            if journal.failed {
                return Err(storage());
            }
            if let Some(existing) = journal.records.get(&work.id) {
                if existing.fingerprint != fingerprint {
                    return Err(EngineError::Invalid(
                        "job_id already belongs to different arguments",
                    ));
                }
                return Ok(existing.public());
            }
            if journal.records.len() >= MAX_IDENTITIES
                || journal
                    .records
                    .values()
                    .filter(|r| !r.output_discarded)
                    .count()
                    >= MAX_JOBS
                || journal
                    .records
                    .values()
                    .map(Record::output_budget)
                    .sum::<usize>()
                    .saturating_add(if work.project_analysis.is_some() {
                        MAX_PROJECT_OUTPUT
                    } else {
                        MAX_OUTPUT
                    })
                    > MAX_RETAINED_OUTPUT_BUDGET
            {
                return Err(EngineError::CallerRejected(
                    "Job journal capacity reached; explicit retention maintenance required".into(),
                ));
            }
            if journal.records.values().any(|r| {
                r.project_id == work.project
                    && (!r.state.terminal()
                        || r.state == State::OutcomeUnknown && !r.native_termination_confirmed)
            }) {
                return Err(EngineError::CallerRejected(
                    "Project has an active or unconfirmed managed job".into(),
                ));
            }
            if work.script
                && journal.records.values().any(|r| {
                    r.operation == "script"
                        && (!r.state.terminal()
                            || r.state == State::OutcomeUnknown && !r.native_termination_confirmed)
                })
            {
                return Err(EngineError::CallerRejected(
                    "Another script job is active or unconfirmed".into(),
                ));
            }
            let record = Record {
                job_id: work.id,
                fingerprint,
                project_id: work.project.clone(),
                program: work.program.clone(),
                operation: if work.project_analysis.is_some() {
                    "project_analysis"
                } else if work.script {
                    "script"
                } else {
                    "behavior"
                }
                .into(),
                state: State::Accepted,
                created_at_ms: now(),
                updated_at_ms: now(),
                worker_index: None,
                worker_pid: None,
                output: String::new(),
                output_bytes: 0,
                output_sha256: String::new(),
                output_truncated: false,
                output_discarded: false,
                script_source: work.source.clone(),
                project_spec: work.project_analysis.clone(),
                dependency_selection: work.dependency_selection.clone(),
                project_progress: work.project_analysis.as_ref().map(|_| Progress {
                    stage: "accepted".into(),
                    ..Default::default()
                }),
                durable_export: None,
                native_termination_confirmed: false,
                error: None,
            };
            journal.put(record.clone())?;
            journal.cancellations.insert(work.id, sender);
            record
        };
        let jobs = self.clone();
        let pool = pool.clone();
        tokio::spawn(async move {
            jobs.execute(pool, work, receiver).await;
        });
        Ok(record.public())
    }

    async fn execute(&self, pool: ProjectPool, work: Work, mut cancel: watch::Receiver<bool>) {
        let result = self.run(&pool, &work, &mut cancel).await;
        let Ok(mut journal) = self.journal.lock() else {
            return;
        };
        let Some(mut record) = journal.records.get(&work.id).cloned() else {
            return;
        };
        let dispatched = record.state == State::Running;
        match result {
            Ok(value) => {
                let failed = value.get("success") == Some(&Value::Bool(false))
                    || value.get("error").is_some()
                    || (work.script && value.get("success") != Some(&Value::Bool(true)));
                let project_job = work.project_analysis.is_some();
                record.finish(
                    if project_job && value["cancelled"] == true {
                        State::Cancelled
                    } else if failed {
                        State::Failed
                    } else {
                        State::Succeeded
                    },
                    if project_job { None } else { Some(value) },
                    None,
                    true,
                );
            }
            Err(error) => {
                let cancelled = *cancel.borrow();
                let ambiguous = dispatched && matches!(error, EngineError::OutcomeUnknown);
                record.finish(
                    if ambiguous {
                        State::OutcomeUnknown
                    } else if cancelled && !dispatched {
                        State::Cancelled
                    } else {
                        State::Failed
                    },
                    None,
                    Some(error.to_string()),
                    !ambiguous,
                );
            }
        }
        if let Some(progress) = record.project_progress.as_mut() {
            if record.state == State::OutcomeUnknown {
                progress.stage = "outcome_unknown".into();
            } else if record.error.is_some() {
                progress.stage = if record.state == State::Cancelled {
                    "cancelled"
                } else {
                    "failed"
                }
                .into();
                if progress.current_program.is_some() {
                    progress.failed += 1;
                }
            }
        }
        // If final journal publication fails, keep the old running record on
        // disk and block new jobs. Never report success only from memory.
        if let Err(error) = journal.put(record) {
            eprintln!("Managed job completion not persisted: {error}");
        }
        journal.cancellations.remove(&work.id);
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
        let _script = if work.script {
            Some(
                self.script_gate
                    .try_lock()
                    .map_err(|_| EngineError::Invalid("script runtime busy"))?,
            )
        } else {
            None
        };
        let mut lease = pool.lease(&work.project).await?;
        if let Some(spec) = &work.project_analysis {
            self.mark_running(work.id, &lease)?;
            let export = if spec.export_c {
                Some(ExportContext {
                    transfers: work.transfers.as_ref().ok_or(EngineError::Configuration)?,
                    job_id: work.id,
                    resume: work.resume.as_ref(),
                    cancel,
                })
            } else {
                None
            };
            let mut selected = spec.clone();
            if let Some(scope) = &work.dependency_selection {
                selected.program_paths = scope.program_paths.clone();
            }
            let result = project_analysis::run(
                &mut lease,
                &selected,
                cancel,
                export,
                work.transfers.as_ref(),
                |progress, event| self.checkpoint(work.id, progress, event),
            )
            .await;
            return if lease.confirmed() {
                result
            } else {
                Err(EngineError::OutcomeUnknown)
            };
        }
        // Verify the exact selected program while holding the same lease.
        let programs = lease
            .request(
                Method::GET,
                "/list_open_programs",
                &BTreeMap::new(),
                None,
                Duration::from_secs(30),
            )
            .await?;
        let list = programs
            .get("programs")
            .and_then(Value::as_array)
            .ok_or(EngineError::InvalidResponse)?;
        let matched = list
            .iter()
            .filter(|p| {
                p["name"].as_str() == Some(&work.program)
                    || p["path"].as_str() == Some(&work.program)
            })
            .count();
        if matched != 1 {
            return Err(EngineError::Invalid("select exactly one open program"));
        }
        if *cancel.borrow() {
            return Err(EngineError::Invalid("job cancelled before dispatch"));
        }
        self.mark_running(work.id, &lease)?;
        // Once the journal says running, even a dropped HTTP future may
        // represent an executing Java operation. ProjectLease quarantines it.
        tokio::select! {
            biased;
            result=lease.job_request(&work.request)=>result,
            _=cancel.changed()=>Err(EngineError::OutcomeUnknown),
        }
    }

    fn mark_running(&self, id: Uuid, lease: &ProjectLease<'_>) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal.records.get(&id).cloned().ok_or_else(storage)?;
        record.worker_index = Some(lease.worker_index());
        record.worker_pid = match &self.supervisor {
            Some(s) => Some(
                s.pid(lease.worker_index())?
                    .ok_or(EngineError::OutcomeUnknown)?,
            ),
            None => None,
        };
        record.state = State::Running;
        record.updated_at_ms = now();
        journal.put(record)
    }

    // Append-only NDJSON: readers may retain a byte cursor across checkpoints.
    // The existing one-shot job output contract remains unchanged.
    fn checkpoint(&self, id: Uuid, progress: &Progress, event: Value) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal.records.get(&id).cloned().ok_or_else(storage)?;
        if event["event"] == "durable_export_prefix" {
            if record.state != State::Running
                || event["path"].as_str() != progress.current_program.as_deref()
            {
                return Err(storage());
            }
            record.durable_export = Some(event);
            record.updated_at_ms = now();
            return journal.put(record);
        }
        if matches!(
            event["event"].as_str(),
            Some("program_verified" | "program_export_checkpoint")
        ) && record
            .durable_export
            .as_ref()
            .is_some_and(|p| p["path"] == event["path"])
        {
            record.durable_export = None;
        }
        record.append_project_event(&event)?;
        record.project_progress = Some(progress.clone());
        record.updated_at_ms = now();
        journal.put(record)
    }

    /// Called only after the existing supervisor proved replacement generation.
    pub fn reconcile_worker(&self, index: usize) -> Result<(), EngineError> {
        let Some(supervisor) = &self.supervisor else {
            return Ok(());
        };
        let pid = supervisor.pid(index)?;
        let stopped = supervisor.stopped(index)?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let records: Vec<_> = journal
            .records
            .values()
            .filter(|r| {
                r.worker_index == Some(index)
                    && r.state == State::OutcomeUnknown
                    && !r.native_termination_confirmed
            })
            .cloned()
            .collect();
        for mut record in records {
            if (stopped && pid.is_none())
                || pid.is_some() && record.worker_pid.is_some() && pid != record.worker_pid
            {
                record.native_termination_confirmed = true;
                record.updated_at_ms = now();
                journal.put(record)?;
            }
        }
        Ok(())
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

    #[test]
    fn corpus_checkpoint_budget_and_cursor_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let mut record: Record = serde_json::from_value(json!({
            "job_id":id, "fingerprint":"fixture", "project_id":"corpus-fixture",
            "program":"", "operation":"project_analysis","state":"succeeded",
            "created_at_ms":0,"updated_at_ms":0,"worker_index":null,"worker_pid":null,
            "output":"","output_bytes":0,"output_sha256":"",
            "output_truncated":false,"output_discarded":false,
            "native_termination_confirmed":true,"error":null,
            "project_spec":{"job_id":id,"project_id":"corpus-fixture","export_c":true}
        }))
        .unwrap();
        assert_eq!(record.output_budget(), MAX_PROJECT_OUTPUT);
        for index in 0..265 {
            // Generated evidence, not a real firmware artifact or a native
            // success claim. Exercise NDJSON escaping and the corpus scale.
            record
                .append_project_event(&json!({
                    "event":"program_analysis_verified","path":format!("/fixture/{index}"),
                    "evidence":"quoted \"GUID\" \\ path; ".repeat(440)
                }))
                .unwrap();
        }
        assert!(record.output.len() > MAX_OUTPUT);
        assert!(record.output.len() < MAX_PROJECT_OUTPUT);
        let expected = record.output.clone();
        let digest = record.output_sha256.clone();
        let too_large = json!({"event":"oversized","evidence":"x".repeat(MAX_PROJECT_OUTPUT)});
        assert!(record.append_project_event(&too_large).is_err());
        assert_eq!(record.output, expected);
        {
            let mut journal = Journal::open(dir.path()).unwrap();
            journal.put(record).unwrap();
        }
        let jobs = Jobs::open(dir.path(), None, false).unwrap();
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
        assert_eq!(collected, expected);
        assert_eq!(
            jobs.status(&id.to_string()).unwrap()["output_sha256"],
            digest
        );
        let capacity = jobs.list("corpus-fixture", 0, 10).unwrap();
        assert_eq!(
            capacity["retained_output_budget_reserved_bytes"],
            MAX_PROJECT_OUTPUT
        );
        jobs.discard_output(&id.to_string(), &digest).unwrap();
        assert_eq!(
            jobs.list("corpus-fixture", 0, 10).unwrap()["retained_output_budget_reserved_bytes"],
            0
        );
    }
}
