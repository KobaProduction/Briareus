//! Stable project identities and exclusive, fail-closed worker ownership.
mod autosave;
pub(crate) use autosave::job_call as native_call;
pub(crate) use autosave::{receipt_errors, saved};
#[cfg(test)]
mod autosave_tests;
mod coverage_events;
pub(crate) use coverage_events::Paths as CoveragePaths;
mod creation;
mod idle;
mod inventory;
mod lease;
mod management;
mod open;
pub(crate) mod policy;
mod recent;
mod release;
mod restart;
#[cfg(test)]
mod statistics_tests;
mod storage;
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::{
    engine::{Arguments, Engine, EngineError, NativeCall},
    project_storage::ProjectStorage,
};

const MANAGEMENT_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Project {
    pub name: String,
    pub path: String,
}

impl Project {
    pub fn id(&self) -> Result<String, EngineError> {
        // Java lists absolute project paths. Match the old stable POSIX identity;
        // never resolve a provider path against the Analyzer's local filesystem.
        if !self.path.starts_with('/') || self.name.is_empty() {
            return Err(EngineError::InvalidResponse);
        }
        let mut parts = Vec::new();
        for part in self.path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                _ => parts.push(part),
            }
        }
        let normalized = format!("/{}", parts.join("/"));
        let hash = format!("{:x}", Sha256::digest(normalized.as_bytes()));
        Ok(format!("ghp_{}", &hash[..24]))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Slot {
    Idle,
    // Only an unassigned, read-only idle inventory probe was inconclusive.
    // Retry inspection on demand, never adopt an unknown active session.
    IdleUnavailable,
    Active(Project),
    // A request may have been dispatched, even if its caller was cancelled.
    Uncertain,
}

#[derive(Clone)]
struct PendingControl {
    action: String,
    heap: Option<u32>,
    before: Option<u32>,
    was_enabled: bool,
}

type RenameInputs<'a, 'b, 'c, 'd> = (&'a Worker, &'b StorageTarget<'d>, &'c Project, String);

struct Worker {
    engine: Engine,
    state: Mutex<Slot>,
    // Set only during operations scoped to a verified open project.
    project_leased: AtomicBool,
    released: tokio::sync::watch::Sender<()>,
    releasing: Arc<Mutex<()>>,
    assignment: std::sync::Mutex<uuid::Uuid>,
    save_revision: AtomicUsize,
    queued: AtomicUsize,
    clear: tokio::sync::watch::Sender<()>,
    enabled: AtomicBool,
    last_used: std::sync::Mutex<std::time::Instant>,
    pending_control: std::sync::Mutex<Option<PendingControl>>,
}

impl Worker {
    fn idle_elapsed(&self) -> Duration {
        self.last_used
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
    }
}

struct Waiting<'a>(&'a AtomicUsize);
impl Waiting<'_> {
    fn new(count: &AtomicUsize) -> Result<Waiting<'_>, EngineError> {
        count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < 32).then_some(n + 1)
            })
            .map_err(|_| EngineError::Queue("queue_full"))?;
        Ok(Waiting(count))
    }
}
impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Routes {
    // Includes uncertain assignments to prevent opening the same project elsewhere.
    assignments: BTreeMap<String, usize>,
    records: BTreeMap<String, Project>,
}

#[derive(Clone)]
pub struct ProjectPool {
    coverage: coverage_events::CoverageEvents,
    recent: recent::Recent,
    pub activity: briareus_scheduler::Activity,
    pub(crate) saves: briareus_scheduler::Activity,
    pub(crate) schedule: Arc<std::sync::OnceLock<briareus_scheduler::Queue>>,
    pub(crate) settings: Arc<std::sync::OnceLock<crate::session_settings::SessionSettings>>,
    workers: Arc<Vec<Worker>>,
    routes: Arc<Mutex<Routes>>,
    allocation: Arc<Mutex<()>>,
    storage: Option<ProjectStorage>,
}

// Keep the same worker reserved for an entire multi-request operation.
pub(crate) struct ProjectLease<'a> {
    pool: &'a ProjectPool,
    worker: &'a Worker,
    _operation: ProjectOperation<'a>,
    pub(crate) passive: bool,
    features: Option<WorkerFeatures>,
    state: tokio::sync::MutexGuard<'a, Slot>,
    project: Project,
    index: usize,
}

impl Drop for ProjectLease<'_> {
    fn drop(&mut self) {
        if self.passive {
            return;
        }
        if matches!(&*self.state, Slot::Active(_))
            && let Ok(id) = self.project.id()
        {
            self.pool.activity.touch(&id);
            self.pool.recent.used(&id);
        }
        touch_worker(self.worker);
    }
}

struct ProjectOperation<'a>(&'a Worker);
impl<'a> ProjectOperation<'a> {
    fn new(worker: &'a Worker) -> Self {
        worker.project_leased.store(true, Ordering::Release);
        Self(worker)
    }
}
impl Drop for ProjectOperation<'_> {
    fn drop(&mut self) {
        self.0.project_leased.store(false, Ordering::Release);
        self.0.released.send_replace(());
    }
}

impl ProjectPool {
    /// The provider verifies the marker path and pins its project lifetime per
    /// page. Do not acquire the mutable worker slot for closed-file reads.
    pub(crate) async fn statistics_reader(
        &self,
        id: &str,
        generation: &str,
    ) -> Result<(Engine, String), EngineError> {
        let routes = self.routes.lock().await;
        let index = *routes
            .assignments
            .get(id)
            .ok_or(EngineError::InvalidResponse)?;
        let project = routes.records.get(id).ok_or(EngineError::InvalidResponse)?;
        let worker = &self.workers[index];
        Self::require_worker_enabled(worker)?;
        if self.activity.generation(id).as_deref() != Some(generation) || project.id()? != id {
            return Err(EngineError::InvalidResponse);
        }
        if let Ok(state) = worker.state.try_lock()
            && !matches!(&*state, Slot::Active(current) if current == project)
        {
            return Err(EngineError::InvalidResponse);
        }
        Ok((worker.engine.clone(), project.path.clone()))
    }

    /// Subscribe before testing occupancy. A release racing the check will
    /// either be visible in the flag or wake this receiver.
    pub(crate) async fn statistics_waiter(
        &self,
        id: &str,
    ) -> Option<tokio::sync::watch::Receiver<()>> {
        let worker = &self.workers[self.assigned_worker(id).await.ok()?];
        let signal = worker.released.subscribe();
        worker
            .project_leased
            .load(Ordering::Acquire)
            .then_some(signal)
    }
}

pub use crate::engine::NativeCall as ProjectCall;

#[derive(Clone, Copy, Default)]
pub(crate) struct WorkerFeatures {
    pub structured_export: bool,
    pub parallel_readback: bool,
}

struct ProjectListing {
    records: BTreeMap<String, Project>,
    complete: bool,
    reached: bool,
}

impl ProjectListing {
    fn new() -> Self {
        Self {
            records: BTreeMap::new(),
            complete: true,
            reached: false,
        }
    }

    fn extend(&mut self, projects: Vec<Project>) -> Result<(), EngineError> {
        self.reached = true;
        for project in projects {
            self.records.insert(project.id()?, project);
        }
        Ok(())
    }

    fn reconcile(&mut self, routes: &mut Routes, search_dir: &str) -> Result<(), EngineError> {
        if !self.reached && routes.records.is_empty() {
            return Err(EngineError::Rejected(
                "No worker could list projects".into(),
            ));
        }
        if !self.complete && search_dir.is_empty() {
            for (id, record) in &routes.records {
                self.records
                    .entry(id.clone())
                    .or_insert_with(|| record.clone());
            }
        }
        routes.records.extend(self.records.clone());
        Ok(())
    }
}

fn matches_project_query(id: &str, project: &Project, query: &str) -> bool {
    query.is_empty()
        || project.name.to_lowercase().contains(query)
        || project.path.to_lowercase().contains(query)
        || id.contains(query)
}

struct OpenCandidate<'a> {
    id: &'a str,
    index: usize,
    worker: &'a Worker,
    project: Project,
}

fn session_receipt(id: &str, index: usize, project: &Project) -> Value {
    json!({"project_id":id,"name":project.name,"path":project.path,
        "session":"active","worker_index":index,"in_flight":0})
}

fn touch_worker(worker: &Worker) {
    if let Ok(mut last) = worker.last_used.lock() {
        *last = std::time::Instant::now();
    }
}

fn confirmed_open_result(opened: &Value, project: &Project) -> bool {
    opened["success"] == true && opened["project"].as_str() == Some(project.name.as_str())
}

fn confirmed_open_session(info: &Value, project: &Project) -> bool {
    info["has_project"] == true && info["project_name"].as_str() == Some(project.name.as_str())
}

pub struct WorkerControl<'a> {
    pub supervisor: &'a crate::supervisor::Supervisor,
    pub index: usize,
    pub action: &'a str,
    pub heap: Option<u32>,
    pub timeout: Duration,
}

fn supervisor_command(
    spec: &WorkerControl<'_>,
    before: Option<u32>,
    stopped: bool,
) -> Result<crate::supervisor::Command, EngineError> {
    use crate::supervisor::Command;
    let invalid = EngineError::Invalid("invalid worker state or control argument");
    match (spec.action, before.is_some(), stopped) {
        ("recover", true, false) => Ok(Command::Restart),
        ("stop", true, false) => Ok(Command::Stop),
        ("start", false, true) => Ok(Command::Start),
        ("heap", true, false) => spec
            .heap
            .filter(|size| (128..=32768).contains(size))
            .map(Command::Heap)
            .ok_or(invalid),
        _ => Err(invalid),
    }
}

fn control_matches_pending(
    pending: &PendingControl,
    spec: &WorkerControl<'_>,
) -> Result<(), EngineError> {
    if pending.action != spec.action || pending.heap != spec.heap {
        return Err(EngineError::Rejected(
            "A previous supervisor command is unconfirmed; reconcile that command first".into(),
        ));
    }
    Ok(())
}

struct ControlOutcome<'a> {
    spec: &'a WorkerControl<'a>,
    pending: &'a PendingControl,
    pid: Option<u32>,
}

struct CreateTarget<'a> {
    storage: &'a ProjectStorage,
    record: Project,
    id: String,
    name: &'a str,
}

impl CreateTarget<'_> {
    fn canonical_parent(&self) -> Result<&str, EngineError> {
        std::path::Path::new(&self.record.path)
            .parent()
            .and_then(|path| path.to_str())
            .ok_or(EngineError::InvalidResponse)
    }

    fn request(&self) -> Result<Arguments, EngineError> {
        let parent = self.canonical_parent()?;
        Ok(Arguments::from_iter([
            ("name".into(), json!(self.name)),
            ("parentDir".into(), json!(parent)),
        ]))
    }

    fn receipt(&self, index: usize) -> Value {
        json!({"project_id":self.id,"name":self.record.name,
            "path":self.record.path,"session":"active","worker_index":index})
    }
}

struct StorageTarget<'a> {
    storage: &'a ProjectStorage,
    record: Project,
    id: &'a str,
    assigned: Option<usize>,
}

impl StorageTarget<'_> {
    fn receipt(&self) -> Value {
        json!({"project_id":self.id,"name":self.record.name,
            "path":self.record.path,"deleted":true})
    }

    fn request(&self) -> Arguments {
        Arguments::from_iter([("projectPath".into(), json!(self.record.path))])
    }
}

fn inventory_query(search_dir: &str) -> BTreeMap<String, String> {
    let mut query = BTreeMap::new();
    if !search_dir.is_empty() {
        query.insert("searchDir".into(), search_dir.into());
    }
    query
}

fn native_projects(value: Value) -> Result<Vec<Project>, EngineError> {
    let records = value.get("projects").cloned().unwrap_or(value);
    serde_json::from_value(records).map_err(|_| EngineError::InvalidResponse)
}

fn validate_engines(engines: &[Engine]) -> Result<(), EngineError> {
    if engines.is_empty() || engines.len() > 64 {
        return Err(EngineError::Configuration);
    }
    for (index, engine) in engines.iter().enumerate() {
        if engines[..index]
            .iter()
            .any(|other| other.origin() == engine.origin())
        {
            return Err(EngineError::Configuration);
        }
    }
    Ok(())
}

fn idle_worker(engine: Engine) -> Worker {
    Worker {
        engine,
        state: Mutex::new(Slot::Idle),
        project_leased: AtomicBool::new(false),
        released: tokio::sync::watch::channel(()).0,
        releasing: Arc::new(Mutex::new(())),
        assignment: std::sync::Mutex::new(uuid::Uuid::new_v4()),
        save_revision: AtomicUsize::new(0),
        queued: AtomicUsize::new(0),
        clear: tokio::sync::watch::channel(()).0,
        enabled: AtomicBool::new(true),
        last_used: std::sync::Mutex::new(std::time::Instant::now()),
        pending_control: std::sync::Mutex::new(None),
    }
}

fn unused_active_project(worker: &Worker, state: &Slot, timeout: Duration) -> Option<String> {
    let Slot::Active(project) = state else {
        return None;
    };
    if !worker.enabled.load(Ordering::Acquire)
        || !worker
            .last_used
            .lock()
            .is_ok_and(|last| last.elapsed() >= timeout)
    {
        return None;
    }
    project.id().ok()
}

fn confirmed_lease_close(state: &Slot, id: &str) -> bool {
    matches!(state,Slot::Active(project) if project.id().is_ok_and(|value|value==id))
}

#[derive(Clone, Copy)]
pub struct WorkerPolicy {
    pub enabled: bool,
    pub close: bool,
}
