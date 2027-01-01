//! Durable one-shot analysis operations. A lost client never authorizes replay.
//! Java has no generic interrupt endpoint; cancellation stops waiting only
//! after dispatch and requires explicit worker recovery for uncertain results.
mod admission;
mod checkpoint;
mod completion;
mod copy;
#[cfg(test)]
mod corpus_journal_tests;
mod execution;
mod journal;
mod management;
mod recovery;
mod resume;
mod scripts;
mod selection;
mod verification;

use admission::{active_job, record_has_conflicting_project, validate_work, work_operation};
use checkpoint::{ArtifactAudit, ProjectCheckpoint};
use completion::{durable_prefix_event, finished_record, partial_analysis};
use copy::validate_copy_spec;
use journal::{
    durable_record_bytes, journal_record_options, journal_write_options, serialize_project_event,
};
use recovery::{confirm_termination, restart_record_confirmed, unresolved_record};
use resume::{
    analysis_export_context, analysis_work, checkpoint_record, confirmed_discard, discarded_record,
    failed_progress, identical_job, prior_resume_data, validate_analysis_request,
    worker_pending_records,
};
use scripts::{
    apply_script_code, behavior_work, confirmed_script_code, script_work, stored_script_source,
    stored_script_work, validate_script,
};
use selection::{
    checked_program_for_job, confirmed_c_export_job, confirmed_closure_paths,
    confirmed_output_digest, confirmed_relation_job, frozen_dependency_selection, relation_result,
    selected_analysis, unique_dependency_roots, validate_closure_paths,
};
use verification::{
    VerificationReport, closure_field, confirmed_export_state, confirmed_lease_result,
    confirmed_prior_scope, confirmed_relation_state,
};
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

pub(crate) type JobNotifier = Box<dyn Fn(&str) + Send + Sync>;

struct Journal {
    notify: Option<JobNotifier>,
    sequence: u64,
    dir: Dir,
    // Keep an exclusive OS lock for the lifetime of the router.
    _lock: std::fs::File,
    records: HashMap<Uuid, Record>,
    limits: crate::job_capacity::Limits,
    cancellations: HashMap<Uuid, watch::Sender<bool>>,
    closing: std::collections::HashSet<String>,
    stopping: bool,
    failed: bool,
}

/// Held across native save/close. Never hold the journal mutex across network I/O.
pub struct CloseReservation {
    journal: Arc<Mutex<Journal>>,
    project: String,
}

impl Drop for CloseReservation {
    fn drop(&mut self) {
        if let Ok(mut journal) = self.journal.lock() {
            journal.closing.remove(&self.project);
        }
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
    expected_generation: Option<String>,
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

enum Admission {
    Existing(Value),
    New(Box<Record>),
}
