//! Stable project identities and exclusive, fail-closed worker ownership.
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
    queued: AtomicUsize,
    clear: tokio::sync::watch::Sender<()>,
    enabled: AtomicBool,
    last_used: std::sync::Mutex<std::time::Instant>,
    pending_control: std::sync::Mutex<Option<PendingControl>>,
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
    workers: Arc<Vec<Worker>>,
    routes: Arc<Mutex<Routes>>,
    allocation: Arc<Mutex<()>>,
    storage: Option<ProjectStorage>,
}

// Keep the same worker reserved for an entire multi-request operation.
pub(crate) struct ProjectLease<'a> {
    engine: &'a Engine,
    features: Option<WorkerFeatures>,
    state: tokio::sync::MutexGuard<'a, Slot>,
    project: Project,
    routes: &'a Mutex<Routes>,
    index: usize,
    last_used: &'a std::sync::Mutex<std::time::Instant>,
}

impl Drop for ProjectLease<'_> {
    fn drop(&mut self) {
        if let Ok(mut last) = self.last_used.lock() {
            *last = std::time::Instant::now();
        }
    }
}

fn restore_record(value: &Value) -> Result<Project, EngineError> {
    Ok(Project {
        name: value
            .get("project")
            .and_then(Value::as_str)
            .ok_or(EngineError::InvalidResponse)?
            .into(),
        path: value
            .get("project_path")
            .and_then(Value::as_str)
            .ok_or(EngineError::InvalidResponse)?
            .into(),
    })
}

fn validated_restore_result(
    value: &Value,
    body: &Arguments,
    record: &Project,
    old_id: &str,
    new_id: &str,
) -> Result<(), EngineError> {
    if value.get("success") != Some(&Value::Bool(true))
        || body.get("project_name").and_then(Value::as_str) != Some(record.name.as_str())
        || new_id == old_id
    {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}

fn restore_failure_is_uncertain(result: &Result<Value, EngineError>) -> bool {
    result.is_err()
        && !matches!(
            result,
            Err(EngineError::Rejected(_) | EngineError::CallerRejected(_) | EngineError::Queue(_))
        )
}

pub use crate::engine::NativeCall as ProjectCall;

impl ProjectLease<'_> {
    async fn finalize_restore(
        &mut self,
        old_id: &str,
        body: &Arguments,
        result: Result<Value, EngineError>,
        info: &Value,
    ) -> Result<Value, EngineError> {
        if info.get("has_project") == Some(&Value::Bool(false)) {
            return self.accept_restored_project(old_id, body, result).await;
        }
        if self.keep_previous_project(info, &result) {
            return result;
        }
        Err(EngineError::OutcomeUnknown)
    }

    fn finalize_job_request(
        &mut self,
        result: Result<Value, EngineError>,
        previous: Slot,
    ) -> Result<Value, EngineError> {
        if result.as_ref().is_ok_and(Value::is_object)
            || matches!(result, Err(EngineError::Queue(_)))
        {
            *self.state = previous;
        } else if result.is_ok() {
            return Err(EngineError::OutcomeUnknown);
        }
        result
    }
}
impl ProjectLease<'_> {
    async fn restore_info(&self) -> Result<Value, EngineError> {
        self.engine
            .request(NativeCall {
                method: Method::GET,
                path: "/get_project_info",
                query: &BTreeMap::new(),
                body: None,
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await
    }

    async fn accept_restored_project(
        &mut self,
        old_id: &str,
        body: &Arguments,
        result: Result<Value, EngineError>,
    ) -> Result<Value, EngineError> {
        let mut routes = self.routes.lock().await;
        if routes.assignments.get(old_id) != Some(&self.index) {
            return Err(EngineError::OutcomeUnknown);
        }
        routes.assignments.remove(old_id);
        *self.state = Slot::Idle;
        let mut value = result?;
        let record = restore_record(&value)?;
        let new_id = record.id()?;
        validated_restore_result(&value, body, &record, old_id, &new_id)?;
        routes.records.insert(new_id.clone(), record);
        value["project_id"] = json!(new_id);
        value["session"] = json!("available");
        Ok(value)
    }

    fn keep_previous_project(&mut self, info: &Value, result: &Result<Value, EngineError>) -> bool {
        if result.is_err()
            && info.get("has_project") == Some(&Value::Bool(true))
            && info.get("project_name").and_then(Value::as_str) == Some(self.project.name.as_str())
        {
            *self.state = Slot::Active(self.project.clone());
            return true;
        }
        false
    }
}
#[derive(Clone, Copy, Default)]
pub(crate) struct WorkerFeatures {
    pub structured_export: bool,
    pub parallel_readback: bool,
}

impl ProjectLease<'_> {
    pub(crate) async fn features(&mut self) -> WorkerFeatures {
        if let Some(features) = self.features {
            return features;
        }
        let mut flags = WorkerFeatures::default();
        if let Ok(schema) = self.engine.probe_schema().await {
            for tool in schema.tools.iter().filter(|t| t.method == "GET") {
                Self::update_features(&mut flags, tool);
            }
        }
        self.features = Some(flags);
        flags
    }

    fn update_features(flags: &mut WorkerFeatures, tool: &crate::engine::NativeTool) {
        let has = |name, kind| {
            tool.params
                .iter()
                .any(|p| p.name == name && p.kind == kind && p.source == "query")
        };
        match tool.path.as_str() {
            "/decompile_function" => {
                flags.structured_export = has("functions", "string") && has("structured", "boolean")
            }
            "/verify_firmware_evidence" => {
                flags.parallel_readback = tool.params.len() == 1 && has("program", "string")
            }
            _ => {}
        }
    }

    pub(crate) fn confirmed(&self) -> bool {
        *self.state != Slot::Uncertain
    }

    pub(crate) async fn request(&mut self, call: ProjectCall<'_>) -> Result<Value, EngineError> {
        if !self.confirmed() {
            return Err(EngineError::OutcomeUnknown);
        }
        let previous = std::mem::replace(&mut *self.state, Slot::Uncertain);
        let result = self.engine.request(call).await;
        if result.is_ok()
            || matches!(
                &result,
                Err(EngineError::Rejected(_)
                    | EngineError::CallerRejected(_)
                    | EngineError::Queue(_))
            )
        {
            *self.state = previous;
        }
        result
    }

    pub(crate) fn worker_index(&self) -> usize {
        self.index
    }

    pub(crate) fn project_id(&self) -> Result<String, EngineError> {
        self.project.id()
    }

    /// Managed job retains native success=false payloads and console output.
    pub(crate) async fn job_request(
        &mut self,
        request: &crate::dispatch::NativeRequest,
    ) -> Result<Value, EngineError> {
        self.job_operation(request, uuid::Uuid::new_v4(), None)
            .await
    }

    pub(crate) async fn job_operation(
        &mut self,
        request: &crate::dispatch::NativeRequest,
        id: uuid::Uuid,
        cancel: Option<&mut tokio::sync::watch::Receiver<bool>>,
    ) -> Result<Value, EngineError> {
        if !matches!(*self.state, Slot::Active(_)) {
            return Err(EngineError::OutcomeUnknown);
        }
        let previous = std::mem::replace(&mut *self.state, Slot::Uncertain);
        let call = NativeCall {
            method: request.method.clone(),
            path: &request.path,
            query: &request.query,
            body: request.body.as_ref(),
            timeout: request.timeout,
        };
        let result = self.engine.tracked_request(call, id, cancel).await;
        self.finalize_job_request(result, previous)
    }
    pub(crate) async fn post(
        &mut self,
        path: &str,
        body: Arguments,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        let query = BTreeMap::new();
        self.request(ProjectCall {
            method: Method::POST,
            path,
            query: &query,
            body: Some(&body),
            timeout,
        })
        .await
    }

    fn require_active_restore(&self) -> Result<(), EngineError> {
        if !matches!(*self.state, Slot::Active(_)) {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    async fn dispatch_restore(
        &mut self,
        body: &Arguments,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        *self.state = Slot::Uncertain;
        self.engine
            .request(NativeCall {
                method: Method::POST,
                path: "/restore_project",
                query: &BTreeMap::new(),
                body: Some(body),
                timeout,
            })
            .await
    }

    /// Native restore closes the previous project and leaves the new one on disk.
    pub(crate) async fn restore(
        &mut self,
        body: Arguments,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        self.require_active_restore()?;
        let old_id = self.project.id()?;
        let result = self.dispatch_restore(&body, timeout).await;
        if restore_failure_is_uncertain(&result) {
            return result;
        }
        let info = self.restore_info().await?;
        self.finalize_restore(&old_id, &body, result, &info).await
    }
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
    match spec.action {
        "recover" if before.is_some() && !stopped => Ok(Command::Restart),
        "stop" if before.is_some() && !stopped => Ok(Command::Stop),
        "start" if before.is_none() && stopped => Ok(Command::Start),
        "heap"
            if before.is_some()
                && !stopped
                && spec.heap.is_some_and(|size| (128..=32768).contains(&size)) =>
        {
            Ok(Command::Heap(spec.heap.ok_or(EngineError::Invalid(
                "invalid worker state or control argument",
            ))?))
        }
        _ => Err(EngineError::Invalid(
            "invalid worker state or control argument",
        )),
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
impl ProjectPool {
    /// Read descriptor metadata from every configured worker. No project
    /// lease or native mutation; publish a catalog only after all agree.
    pub(crate) async fn probe_schemas(
        &self,
    ) -> Result<Vec<crate::engine::NativeSchema>, EngineError> {
        let mut probes = tokio::task::JoinSet::new();
        for worker in self.workers.iter() {
            if worker.engine.has_pending_operation()? {
                continue;
            }
            let engine = worker.engine.clone();
            probes.spawn(async move { engine.probe_schema().await });
        }
        if probes.is_empty() {
            return Err(EngineError::Rejected(
                "No verified Ghidra worker is available".into(),
            ));
        }
        let mut schemas = Vec::with_capacity(probes.len());
        while let Some(result) = probes.join_next().await {
            schemas.push(result.map_err(|_| EngineError::InvalidResponse)??);
        }
        Ok(schemas)
    }

    pub async fn connect(engines: Vec<Engine>) -> Result<Self, EngineError> {
        Self::connect_with_storage(engines, None).await
    }

    pub async fn connect_with_storage(
        engines: Vec<Engine>,
        storage: Option<ProjectStorage>,
    ) -> Result<Self, EngineError> {
        validate_engines(&engines)?;
        let pool = Self {
            workers: Arc::new(engines.into_iter().map(idle_worker).collect()),
            allocation: Arc::new(Mutex::new(())),
            storage,
            routes: Arc::new(Mutex::new(Routes {
                assignments: BTreeMap::new(),
                records: BTreeMap::new(),
            })),
        };
        pool.verify_idle_workers().await?;
        Ok(pool)
    }

    async fn idle_metadata(worker: &Worker) -> Result<Value, EngineError> {
        worker
            .engine
            .request(NativeCall {
                method: Method::GET,
                path: "/get_project_info",
                query: &BTreeMap::new(),
                body: None,
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await
    }

    async fn check_storage_identity(&self, worker: &Worker) -> Result<(), EngineError> {
        if let Some(storage) = &self.storage {
            let info = worker
                .engine
                .request(NativeCall {
                    method: Method::GET,
                    path: "/get_storage_info",
                    query: &BTreeMap::new(),
                    body: None,
                    timeout: MANAGEMENT_TIMEOUT,
                })
                .await?;
            storage.matches_engine(&info)?;
        }
        Ok(())
    }

    async fn verified_idle_worker(&self, worker: &Worker) -> Result<(), EngineError> {
        let state = worker.state.lock().await;
        if *state != Slot::Idle {
            return Err(EngineError::CallerRejected(
                "Worker pool is not idle".into(),
            ));
        }
        let info = Self::idle_metadata(worker).await?;
        self.check_storage_identity(worker).await?;
        if info.get("has_project") != Some(&Value::Bool(false)) {
            return Err(EngineError::Rejected(
                "Existing engine session must be released before starting the direct router".into(),
            ));
        }
        Ok(())
    }

    async fn verify_idle_workers(&self) -> Result<(), EngineError> {
        let _allocation = self.allocation.lock().await;
        let mut available = 0;
        for (index, worker) in self.workers.iter().enumerate() {
            if self.pending_worker_fenced(index, worker).await? {
                continue;
            }
            self.verified_idle_worker(worker).await?;
            available += 1;
        }
        if available == 0 {
            return Err(EngineError::Rejected(
                "No verified Ghidra worker is available".into(),
            ));
        }
        Ok(())
    }

    async fn pending_worker_fenced(
        &self,
        index: usize,
        worker: &Worker,
    ) -> Result<bool, EngineError> {
        if !worker.engine.has_pending_operation()? {
            return Ok(false);
        }
        *worker.state.lock().await = Slot::Uncertain;
        eprintln!("Ghidra worker {index} quarantined: unresolved durable operation");
        Ok(true)
    }

    async fn checked_read(
        worker: &Worker,
        state: &mut Slot,
        path: &str,
        query: &BTreeMap<String, String>,
    ) -> Result<Value, EngineError> {
        let previous = std::mem::replace(state, Slot::Uncertain);
        let result = worker
            .engine
            .request(NativeCall::get(path, query, MANAGEMENT_TIMEOUT))
            .await;
        if result.is_ok()
            || matches!(
                &result,
                Err(EngineError::Rejected(_)
                    | EngineError::CallerRejected(_)
                    | EngineError::Queue(_))
            )
        {
            *state = previous;
        }
        result
    }

    async fn fenced_inventory_busy(
        &self,
        index: usize,
        worker: &Worker,
    ) -> Result<bool, EngineError> {
        let assigned = self
            .routes
            .lock()
            .await
            .assignments
            .values()
            .any(|slot| *slot == index);
        let pending = worker
            .pending_control
            .lock()
            .map_err(|_| EngineError::OutcomeUnknown)?
            .is_some();
        Ok(assigned || pending)
    }

    async fn fenced_probe(
        &self,
        index: usize,
        query: &BTreeMap<String, String>,
    ) -> Result<Option<Vec<Project>>, EngineError> {
        let worker = &self.workers[index];
        tokio::time::timeout(
            Duration::from_secs(5),
            worker
                .engine
                .idle_inventory(query, self.storage.as_ref(), Duration::from_secs(5)),
        )
        .await
        .map_err(|_| EngineError::OutcomeUnknown)?
    }

    async fn fenced_inventory(
        &self,
        index: usize,
        state: &mut Slot,
        query: &BTreeMap<String, String>,
    ) -> Result<Vec<Project>, EngineError> {
        let worker = &self.workers[index];
        if self.fenced_inventory_busy(index, worker).await? {
            *state = Slot::Uncertain;
            return Err(EngineError::OutcomeUnknown);
        }
        *state = Slot::IdleUnavailable;
        match self.fenced_probe(index, query).await? {
            Some(records) => {
                *state = Slot::Idle;
                Ok(records)
            }
            None => {
                *state = Slot::Uncertain;
                Err(EngineError::Rejected(
                    "An engine worker has an unknown session".into(),
                ))
            }
        }
    }

    async fn inventory(
        &self,
        index: usize,
        state: &mut Slot,
        search_dir: &str,
    ) -> Result<Vec<Project>, EngineError> {
        let worker = &self.workers[index];
        let query = inventory_query(search_dir);
        if matches!(state, Slot::Idle | Slot::IdleUnavailable) && worker.engine.has_worker_fence() {
            return self.fenced_inventory(index, state, &query).await;
        }
        let value = Self::checked_read(worker, state, "/list_projects", &query).await?;
        native_projects(value)
    }

    async fn gather_projects(&self, search_dir: &str) -> Result<ProjectListing, EngineError> {
        let mut listing = ProjectListing::new();
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut state) = worker.state.try_lock() else {
                listing.complete = false;
                continue;
            };
            if *state == Slot::Uncertain {
                listing.complete = false;
                continue;
            }
            match self.inventory(index, &mut state, search_dir).await {
                Ok(items) => listing.extend(items)?,
                Err(_) => listing.complete = false,
            }
        }
        Ok(listing)
    }

    fn project_session(&self, routes: &Routes, id: &str) -> (Option<usize>, &'static str) {
        let index = routes.assignments.get(id).copied();
        let session = match index {
            None => "available",
            Some(index) => match self.workers[index].state.try_lock() {
                Ok(state) if matches!(*state, Slot::Active(_)) => "active",
                Ok(_) => "uncertain",
                Err(_) => "busy",
            },
        };
        (index, session)
    }

    fn project_listing_items(
        &self,
        routes: &Routes,
        listing: ProjectListing,
        query: &str,
    ) -> Value {
        let needle = query.to_lowercase();
        let mut items = Vec::new();
        for (id, project) in listing.records {
            if !matches_project_query(&id, &project, &needle) {
                continue;
            }
            let (index, session) = self.project_session(routes, &id);
            items.push(json!({"project_id":id,"name":project.name,
                "path":project.path,"session":session,"worker_index":index}));
        }
        json!({"count":items.len(),"projects":items,
            "worker_count":self.workers.len(),"complete":listing.complete,
            "workers":self.worker_status(routes)})
    }

    pub async fn list_projects(&self, query: &str, search_dir: &str) -> Result<Value, EngineError> {
        let mut listing = self.gather_projects(search_dir).await?;
        let mut routes = self.routes.lock().await;
        listing.reconcile(&mut routes, search_dir)?;
        Ok(self.project_listing_items(&routes, listing, query))
    }

    fn require_worker_enabled(worker: &Worker) -> Result<(), EngineError> {
        if !worker.enabled.load(Ordering::Acquire) {
            return Err(EngineError::CallerRejected(
                "Project worker is disabled".into(),
            ));
        }
        Ok(())
    }

    async fn existing_project(&self, id: &str, index: usize) -> Result<Value, EngineError> {
        let worker = &self.workers[index];
        Self::require_worker_enabled(worker)?;
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Project is busy".into()))?;
        if let Err(error) = worker.engine.ensure_worker_ready() {
            *state = Slot::Uncertain;
            return Err(error);
        }
        if let Slot::Active(project) = &*state {
            touch_worker(worker);
            return Ok(session_receipt(id, index, project));
        }
        Err(EngineError::Rejected(
            "Project worker outcome is uncertain; recover explicitly".into(),
        ))
    }

    async fn require_no_open_project(
        candidate: &OpenCandidate<'_>,
        state: &mut Slot,
    ) -> Result<(), EngineError> {
        let info = Self::checked_read(
            candidate.worker,
            state,
            "/get_project_info",
            &BTreeMap::new(),
        )
        .await?;
        if info.get("has_project") != Some(&Value::Bool(false)) {
            *state = Slot::Uncertain;
            return Err(EngineError::Rejected(
                "An engine worker has an unknown session".into(),
            ));
        }
        Ok(())
    }

    async fn reserve_open(&self, candidate: &OpenCandidate<'_>) {
        let mut routes = self.routes.lock().await;
        routes
            .assignments
            .insert(candidate.id.into(), candidate.index);
        routes
            .records
            .insert(candidate.id.into(), candidate.project.clone());
    }

    async fn rejected_open(
        &self,
        candidate: &OpenCandidate<'_>,
        state: &mut Slot,
        error: EngineError,
    ) -> Result<Value, EngineError> {
        if matches!(error, EngineError::Queue(_)) || Self::native_idle(candidate.worker).await? {
            self.routes.lock().await.assignments.remove(candidate.id);
            *state = Slot::Idle;
        }
        Err(error)
    }

    async fn dispatch_open(
        &self,
        candidate: &OpenCandidate<'_>,
        state: &mut Slot,
    ) -> Result<Value, EngineError> {
        let body = Arguments::from_iter([("path".into(), json!(candidate.project.path))]);
        match Self::management_post(candidate.worker, "/open_project", &body).await {
            Err(
                error @ (EngineError::Rejected(_)
                | EngineError::CallerRejected(_)
                | EngineError::Queue(_)),
            ) => self.rejected_open(candidate, state, error).await,
            result => result,
        }
    }

    async fn confirm_open(
        candidate: &OpenCandidate<'_>,
        opened: &Value,
    ) -> Result<(), EngineError> {
        if !confirmed_open_result(opened, &candidate.project) {
            return Err(EngineError::OutcomeUnknown);
        }
        let info = candidate
            .worker
            .engine
            .request(NativeCall {
                method: Method::GET,
                path: "/get_project_info",
                query: &BTreeMap::new(),
                body: None,
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await?;
        if !confirmed_open_session(&info, &candidate.project) {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    async fn open_candidate(
        &self,
        candidate: OpenCandidate<'_>,
        state: &mut Slot,
    ) -> Result<Value, EngineError> {
        Self::require_no_open_project(&candidate, state).await?;
        *state = Slot::Uncertain;
        self.reserve_open(&candidate).await;
        let opened = self.dispatch_open(&candidate, state).await?;
        Self::confirm_open(&candidate, &opened).await?;
        *state = Slot::Active(candidate.project.clone());
        touch_worker(candidate.worker);
        Ok(session_receipt(
            candidate.id,
            candidate.index,
            &candidate.project,
        ))
    }

    fn worker_can_open(worker: &Worker, state: &Slot) -> bool {
        matches!(state, Slot::Idle | Slot::IdleUnavailable)
            && worker.enabled.load(Ordering::Acquire)
    }

    async fn inventory_open_target(
        &self,
        id: &str,
        index: usize,
        state: &mut Slot,
    ) -> Option<Project> {
        let projects = self.inventory(index, state, "").await.ok()?;
        projects
            .into_iter()
            .find(|project| project.id().is_ok_and(|value| value == id))
    }

    async fn open_on_worker(
        &self,
        id: &str,
        index: usize,
        worker: &Worker,
    ) -> Option<Result<Value, EngineError>> {
        let Ok(mut state) = worker.state.try_lock() else {
            return None;
        };
        if !Self::worker_can_open(worker, &state) {
            return None;
        }
        let project = self.inventory_open_target(id, index, &mut state).await?;
        let candidate = OpenCandidate {
            id,
            index,
            worker,
            project,
        };
        Some(self.open_candidate(candidate, &mut state).await)
    }

    pub async fn open_project(&self, id: &str) -> Result<Value, EngineError> {
        let _allocation = self
            .allocation
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Project routing is busy".into()))?;
        let existing = self.routes.lock().await.assignments.get(id).copied();
        if let Some(index) = existing {
            return self.existing_project(id, index).await;
        }
        for (index, worker) in self.workers.iter().enumerate() {
            if let Some(result) = self.open_on_worker(id, index, worker).await {
                return result;
            }
        }
        Err(EngineError::Rejected(
            "No idle eligible worker could open this project; call list_projects and inspect workers[].error_code, recovery_required, and pending_operation. Do not retry an unresolved native operation.".into(),
        ))
    }

    pub(crate) async fn assigned_worker(&self, id: &str) -> Result<usize, EngineError> {
        self.routes
            .lock()
            .await
            .assignments
            .get(id)
            .copied()
            .ok_or_else(|| {
                EngineError::CallerRejected("Project is not open; call open_project first".into())
            })
    }

    fn confirmed_lease_project(
        worker: &Worker,
        state: &mut Slot,
        id: &str,
    ) -> Result<Project, EngineError> {
        Self::require_worker_enabled(worker)?;
        if let Err(error) = worker.engine.ensure_worker_ready() {
            *state = Slot::Uncertain;
            return Err(error);
        }
        let Slot::Active(project) = state else {
            return Err(EngineError::Rejected(
                "Project worker outcome is uncertain; recover explicitly".into(),
            ));
        };
        if project.id()? != id {
            return Err(EngineError::CallerRejected(
                "Project assignment changed".into(),
            ));
        }
        Ok(project.clone())
    }

    fn session_state(&self, index: Option<usize>) -> (&'static str, bool) {
        match index {
            None => ("available", false),
            Some(index) => match self.workers[index].state.try_lock() {
                Ok(state) if matches!(*state, Slot::Active(_)) => ("active", false),
                Ok(_) => ("uncertain", false),
                Err(_) => ("active", true),
            },
        }
    }

    fn operation_id(value: &Value) -> Option<uuid::Uuid> {
        value.as_str().and_then(|v| uuid::Uuid::parse_str(v).ok())
    }
    pub(crate) async fn attach_native_status(&self, job: &mut Value) {
        if !matches!(job["state"].as_str(), Some("running" | "outcome_unknown"))
            || !matches!(job["operation"].as_str(), Some("behavior" | "script"))
        {
            return;
        }
        let Some(worker) = job["worker_index"]
            .as_u64()
            .and_then(|i| self.workers.get(i as usize))
        else {
            return;
        };
        let Some(id) = Self::operation_id(&job["native_operation_id"]) else {
            return;
        };
        if let Ok(status) = worker.engine.operation_status(id, false).await {
            job["native_operation"] = status;
        }
    }

    pub(crate) async fn cancel_pending_native(&self, index: usize) -> Result<usize, EngineError> {
        let worker = self
            .workers
            .get(index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let Some(pending) = worker.engine.pending_diagnostic()? else {
            return Ok(0);
        };
        let Some(id) = Self::operation_id(&pending["operation_id"]) else {
            return Ok(0);
        };
        let status = worker.engine.operation_status(id, false).await;
        if !status.is_ok_and(|s| s["state"] == "queued") {
            return Ok(0);
        }
        let receipt = worker.engine.operation_status(id, true).await?;
        Ok(usize::from(receipt["state"] == "cancelled"))
    }

    pub(crate) fn clear_waiters(&self, index: usize) -> Result<usize, EngineError> {
        let worker = self
            .workers
            .get(index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let count = worker.clear.receiver_count();
        worker.clear.send_replace(());
        Ok(count)
    }

    pub(crate) async fn lease(&self, id: &str) -> Result<ProjectLease<'_>, EngineError> {
        self.lease_for(id, false).await
    }

    pub(crate) async fn lease_for(
        &self,
        id: &str,
        managed: bool,
    ) -> Result<ProjectLease<'_>, EngineError> {
        let index = self.assigned_worker(id).await?;
        let worker = &self.workers[index];
        let mut state = Self::wait_worker(worker, managed).await?;
        let project = Self::confirmed_lease_project(worker, &mut state, id)?;
        Ok(ProjectLease {
            engine: &worker.engine,
            features: None,
            state,
            project,
            routes: &self.routes,
            index,
            last_used: &worker.last_used,
        })
    }

    async fn wait_worker(
        worker: &Worker,
        managed: bool,
    ) -> Result<tokio::sync::MutexGuard<'_, Slot>, EngineError> {
        // Direct operations wait for the project's exclusive worker; cancellation
        // while waiting drops the future without dispatching a native request.

        let _waiting = Waiting::new(&worker.queued)?;
        let mut clear = (!managed).then(|| worker.clear.subscribe());

        tokio::select! {
            biased;
            _ = async { if let Some(rx) = clear.as_mut() { let _ = rx.changed().await; } }, if !managed => Err(EngineError::Queue("cancelled")),
            result = tokio::time::timeout(Duration::from_secs(30), worker.state.lock()) => result.map_err(|_| EngineError::Queue("queue_timeout")),
        }
    }
    pub async fn call(&self, id: &str, request: ProjectCall<'_>) -> Result<Value, EngineError> {
        self.lease(id).await?.request(request).await
    }

    pub async fn session_info(&self, id: &str) -> Result<Value, EngineError> {
        let routes = self.routes.lock().await;
        let project = routes
            .records
            .get(id)
            .ok_or_else(|| EngineError::CallerRejected("Unknown project_id".into()))?;
        let index = routes.assignments.get(id).copied();
        let (session, running) = self.session_state(index);
        Ok(
            json!({"project_id":id,"name":project.name,"path":project.path,
            "session":session,"worker_index":index,"running":running,
            "in_flight":usize::from(running),"queued":index.map(|i| self.workers[i].queued.load(Ordering::Acquire)).unwrap_or(0)}),
        )
    }

    pub(crate) fn lifecycle(&self) -> Result<tokio::sync::MutexGuard<'_, ()>, EngineError> {
        self.allocation
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Project routing is busy".into()))
    }

    async fn native_idle(worker: &Worker) -> Result<bool, EngineError> {
        let info = worker
            .engine
            .request(NativeCall {
                method: Method::GET,
                path: "/get_project_info",
                query: &BTreeMap::new(),
                body: None,
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await?;
        info.get("has_project")
            .and_then(Value::as_bool)
            .map(|value| !value)
            .ok_or(EngineError::InvalidResponse)
    }

    fn worker_status(&self, routes: &Routes) -> Vec<Value> {
        self.workers
            .iter()
            .enumerate()
            .map(|(index, worker)| self.worker_status_entry(routes, index, worker))
            .collect()
    }

    fn worker_status_entry(&self, routes: &Routes, index: usize, worker: &Worker) -> Value {
        let project_id = routes
            .assignments
            .iter()
            .find_map(|(id, slot)| (*slot == index).then_some(id));
        let (session, running) = Self::worker_session(worker);
        let pending = worker.engine.pending_diagnostic();
        let recovery_required = !running && pending.as_ref().is_ok_and(Option::is_some);
        let diagnostic = Self::worker_diagnostic((recovery_required, pending.is_err()), session);
        json!({"worker_index":index,"project_id":project_id,"project_name":project_id.and_then(|id|routes.records.get(id)).map(|p|&p.name),
            "state":session,"enabled":worker.enabled.load(Ordering::Acquire),"healthy":if session=="uncertain"{Some(false)}else{None},
            "recovery_required":recovery_required,"error_code":diagnostic,
            "pending_operation":pending.ok().flatten(),
            "operator_action":if recovery_required {Some("Inspect the native save/job outcome; use explicit supervisor recovery only after preserving unsaved analysis. Do not retry the native operation.")} else {None},
            "running":running,"in_flight":usize::from(running),"queued":worker.queued.load(Ordering::Acquire)})
    }

    fn worker_session(worker: &Worker) -> (&'static str, bool) {
        match worker.state.try_lock() {
            Ok(state) => match &*state {
                Slot::Idle => ("idle", false),
                Slot::Active(_) => ("active", false),
                Slot::Uncertain | Slot::IdleUnavailable => ("uncertain", false),
            },
            Err(_) => ("busy", true),
        }
    }

    fn worker_diagnostic(
        (recovery, unreadable): (bool, bool),
        session: &str,
    ) -> Option<&'static str> {
        if recovery {
            Some("unresolved_durable_operation")
        } else if unreadable {
            Some("worker_journal_unreadable")
        } else if session == "uncertain" {
            Some("worker_session_uncertain")
        } else {
            None
        }
    }

    async fn release_idle_worker(&self, index: usize, worker: &Worker, timeout: Duration) -> bool {
        let Ok(mut state) = worker.state.try_lock() else {
            return false;
        };
        let Some(id) = unused_active_project(worker, &state, timeout) else {
            return false;
        };
        self.save_and_close(index, &mut state, &id).await.is_ok()
    }

    /// Reap only confirmed, unused active sessions.
    pub async fn release_idle(&self, timeout: Duration) -> usize {
        if timeout.is_zero() {
            return 0;
        }
        let Ok(_allocation) = self.lifecycle() else {
            return 0;
        };
        let mut released = 0;
        for (index, worker) in self.workers.iter().enumerate() {
            if self.release_idle_worker(index, worker, timeout).await {
                released += 1;
            }
        }
        released
    }

    fn saved_result(
        result: Result<Value, EngineError>,
        state: &mut Slot,
        previous: Slot,
    ) -> Result<(), EngineError> {
        if matches!(
            result,
            Ok(_)
                | Err(EngineError::Rejected(_)
                    | EngineError::CallerRejected(_)
                    | EngineError::Queue(_))
        ) {
            *state = previous;
        }
        if result?["success"] != true {
            return Err(EngineError::Rejected(
                "Native save did not succeed; project remains open".into(),
            ));
        }
        Ok(())
    }

    async fn save_verified_project(worker: &Worker, state: &mut Slot) -> Result<(), EngineError> {
        let previous = std::mem::replace(state, Slot::Uncertain);
        let result = worker
            .engine
            .request(NativeCall {
                method: Method::GET,
                path: "/save_all_programs",
                query: &BTreeMap::new(),
                body: None,
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await;
        Self::saved_result(result, state, previous)
    }

    async fn save_and_close(
        &self,
        index: usize,
        state: &mut Slot,
        id: &str,
    ) -> Result<(), EngineError> {
        Self::save_verified_project(&self.workers[index], state).await?;
        self.close_locked(index, state, id).await?;
        Ok(())
    }

    async fn shutdown_worker(
        &self,
        index: usize,
        worker: &Worker,
    ) -> Result<Option<usize>, String> {
        let Ok(mut state) = worker.state.try_lock() else {
            return Err("busy".into());
        };
        match &*state {
            Slot::Idle => Ok(None),
            Slot::Uncertain | Slot::IdleUnavailable => Err("uncertain".into()),
            Slot::Active(project) => {
                let result = match project.id() {
                    Ok(id) => self.save_and_close(index, &mut state, &id).await,
                    Err(error) => Err(error),
                };
                result
                    .map(|_| Some(index))
                    .map_err(|error| error.to_string())
            }
        }
    }

    fn session_shutdown_result(closed: Vec<usize>, incomplete: Vec<Value>) -> Value {
        json!({"complete":incomplete.is_empty(),"closed_workers":closed,
            "incomplete":incomplete})
    }

    /// Shutdown never claims a timed-out save succeeded. A cancelled native
    /// request retains its durable fence for explicit operator reconciliation.
    pub async fn shutdown_sessions(&self) -> Value {
        self.shutdown_sessions_until(tokio::time::Instant::now() + Duration::from_secs(165))
            .await
    }

    pub async fn shutdown_sessions_until(&self, deadline: tokio::time::Instant) -> Value {
        let Ok(_allocation) = self.lifecycle() else {
            return json!({"complete":false,"reason":"routing busy"});
        };
        let mut closed = Vec::new();
        let mut incomplete = Vec::new();
        for (index, worker) in self.workers.iter().enumerate() {
            match self.shutdown_before(index, worker, deadline).await {
                Ok(Some(index)) => closed.push(index),
                Ok(None) => {}
                Err(reason) => incomplete.push(json!({"worker_index":index,"reason":reason})),
            }
        }
        Self::session_shutdown_result(closed, incomplete)
    }

    async fn shutdown_before(
        &self,
        index: usize,
        worker: &Worker,
        deadline: tokio::time::Instant,
    ) -> Result<Option<usize>, String> {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("shutdown_deadline_exceeded".into());
        }
        match tokio::time::timeout(remaining, self.shutdown_worker(index, worker)).await {
            Ok(result) => result,
            Err(_) => Err("shutdown_deadline_exceeded".into()),
        }
    }

    pub async fn workers(&self) -> Value {
        let routes = self.routes.lock().await;
        let workers = self.worker_status(&routes);
        let recovery_required = workers
            .iter()
            .filter(|worker| worker["recovery_required"] == true)
            .count();
        let uncertain = workers
            .iter()
            .filter(|worker| worker["state"] == "uncertain")
            .count();
        json!({"workers":workers,"worker_count":self.workers.len(),
            "degraded":uncertain > 0,"uncertain_workers":uncertain,
            "recovery_required_workers":recovery_required})
    }

    async fn reconcile_idle_slots(&self) -> Result<(), EngineError> {
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut state) = worker.state.try_lock() else {
                return Err(EngineError::CallerRejected("Worker pool is busy".into()));
            };
            if worker.engine.has_worker_fence()
                && matches!(*state, Slot::Idle | Slot::IdleUnavailable)
                && worker.enabled.load(Ordering::Acquire)
            {
                self.inventory(index, &mut state, "").await?;
            }
        }
        Ok(())
    }

    fn require_quiescent(&self) -> Result<(), EngineError> {
        // A cancelled create/restore may still change storage. Never execute
        // another destructive lifecycle operation while any slot is uncertain.
        for worker in self.workers.iter() {
            let slot = worker
                .state
                .try_lock()
                .map_err(|_| EngineError::CallerRejected("Worker pool is busy".into()))?;
            if matches!(*slot, Slot::Uncertain | Slot::IdleUnavailable) {
                return Err(EngineError::Rejected(
                    "Recover uncertain worker before changing project storage".into(),
                ));
            }
        }
        Ok(())
    }

    async fn management_post(
        worker: &Worker,
        path: &str,
        body: &Arguments,
    ) -> Result<Value, EngineError> {
        worker
            .engine
            .request(NativeCall {
                method: Method::POST,
                path,
                query: &BTreeMap::new(),
                body: Some(body),
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await
    }
    async fn confirmed_native_close(worker: &Worker, state: &mut Slot) -> Result<(), EngineError> {
        let previous = std::mem::replace(state, Slot::Uncertain);
        let result = Self::management_post(worker, "/close_project", &Arguments::new())
            .await
            .inspect_err(|error| {
                if matches!(error, EngineError::Queue(_)) {
                    *state = previous;
                }
            })?;
        if result.get("success") != Some(&Value::Bool(true)) || !Self::native_idle(worker).await? {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    async fn close_locked(
        &self,
        index: usize,
        state: &mut Slot,
        id: &str,
    ) -> Result<Value, EngineError> {
        if !confirmed_lease_close(state, id) {
            return Err(EngineError::Rejected(
                "Project worker outcome is uncertain; recover explicitly".into(),
            ));
        }
        Self::confirmed_native_close(&self.workers[index], state).await?;
        self.routes.lock().await.assignments.remove(id);
        *state = Slot::Idle;
        Ok(json!({"project_id":id,"released":true,"closed":true}))
    }

    pub async fn close_project(&self, id: &str) -> Result<Value, EngineError> {
        let _allocation = self.lifecycle()?;
        let existing = self.routes.lock().await.assignments.get(id).copied();
        let Some(index) = existing else {
            return Ok(json!({"project_id":id,"released":false,"reason":"not_active"}));
        };
        let mut state = self.workers[index]
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Project is busy".into()))?;
        self.close_locked(index, &mut state, id).await
    }

    fn require_recoverable_worker(state: &Slot) -> Result<(), EngineError> {
        if matches!(state, Slot::Uncertain | Slot::IdleUnavailable) {
            return Err(EngineError::Rejected(
                "Worker requires explicit recovery".into(),
            ));
        }
        Ok(())
    }

    async fn close_when_disabling(
        &self,
        index: usize,
        state: &mut Slot,
        policy: WorkerPolicy,
    ) -> Result<(), EngineError> {
        if !policy.enabled
            && policy.close
            && let Slot::Active(project) = state
        {
            let id = project.id()?;
            self.close_locked(index, state, &id).await?;
        }
        Ok(())
    }

    pub async fn set_worker_enabled(
        &self,
        index: usize,
        policy: WorkerPolicy,
    ) -> Result<Value, EngineError> {
        let _allocation = self.lifecycle()?;
        let worker = self
            .workers
            .get(index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Worker is busy".into()))?;
        Self::require_recoverable_worker(&state)?;
        self.close_when_disabling(index, &mut state, policy).await?;
        worker.enabled.store(policy.enabled, Ordering::Release);
        drop(state);
        let routes = self.routes.lock().await;
        let mut status = self.worker_status(&routes).swap_remove(index);
        status["changed"] = json!(true);
        Ok(status)
    }

    async fn created_response(
        worker: &Worker,
        target: &CreateTarget<'_>,
        result: &Value,
    ) -> Result<(), EngineError> {
        let info = Self::idle_metadata(worker).await?;
        if result["success"] != true
            || result["project_path"].as_str() != Some(&target.record.path)
            || info["has_project"] != true
            || info["project_name"].as_str() != Some(target.name)
            || target.storage.presence(&target.record)? != (true, true)
        {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    async fn reject_create(
        &self,
        worker: &Worker,
        state: &mut Slot,
        target: &CreateTarget<'_>,
        error: EngineError,
    ) -> Result<Value, EngineError> {
        if matches!(error, EngineError::Queue(_))
            || (Self::native_idle(worker).await?
                && target.storage.presence(&target.record)? == (false, false))
        {
            let mut routes = self.routes.lock().await;
            routes.assignments.remove(&target.id);
            routes.records.remove(&target.id);
            *state = Slot::Idle;
        }
        Err(error)
    }

    async fn send_create(
        &self,
        worker: &Worker,
        state: &mut Slot,
        target: &CreateTarget<'_>,
    ) -> Result<Value, EngineError> {
        let body = target.request()?;
        match Self::management_post(worker, "/create_project", &body).await {
            Err(
                error @ (EngineError::Rejected(_)
                | EngineError::CallerRejected(_)
                | EngineError::Queue(_)),
            ) => self.reject_create(worker, state, target, error).await,
            result => result,
        }
    }

    async fn create_candidate(
        &self,
        worker: &Worker,
        index: usize,
        state: &mut Slot,
        target: &CreateTarget<'_>,
    ) -> Result<Value, EngineError> {
        if !Self::native_idle(worker).await? {
            *state = Slot::Uncertain;
            return Err(EngineError::OutcomeUnknown);
        }
        target.canonical_parent()?;
        target.storage.require_absent(&target.record)?;
        *state = Slot::Uncertain;
        self.reserve_create(index, target).await;
        let result = self.send_create(worker, state, target).await?;
        Self::created_response(worker, target, &result).await?;
        *state = Slot::Active(target.record.clone());
        touch_worker(worker);
        Ok(target.receipt(index))
    }

    async fn reserve_create(&self, index: usize, target: &CreateTarget<'_>) {
        let mut routes = self.routes.lock().await;
        routes.assignments.insert(target.id.clone(), index);
        routes
            .records
            .insert(target.id.clone(), target.record.clone());
    }

    async fn choose_create_worker(&self, target: &CreateTarget<'_>) -> Result<Value, EngineError> {
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut state) = worker.state.try_lock() else {
                continue;
            };
            if *state != Slot::Idle || !worker.enabled.load(Ordering::Acquire) {
                continue;
            }
            return self
                .create_candidate(worker, index, &mut state, target)
                .await;
        }
        Err(EngineError::Rejected("No idle eligible worker".into()))
    }

    pub async fn create_project(&self, name: &str, parent: &str) -> Result<Value, EngineError> {
        let storage = self.storage.as_ref().ok_or(EngineError::Invalid(
            "read-only project storage not configured",
        ))?;
        let _allocation = self.lifecycle()?;
        self.reconcile_idle_slots().await?;
        self.require_quiescent()?;
        let record = storage.destination(name, parent)?;
        storage.require_absent(&record)?;
        let id = record.id()?;
        self.choose_create_worker(&CreateTarget {
            storage,
            record,
            id,
            name,
        })
        .await
    }

    async fn storage_target<'a>(
        &self,
        id: &'a str,
        storage: &'a ProjectStorage,
    ) -> Result<StorageTarget<'a>, EngineError> {
        let routes = self.routes.lock().await;
        let record = routes.records.get(id).cloned().ok_or(EngineError::Invalid(
            "Unknown project_id; call list_projects first",
        ))?;
        let assigned = routes.assignments.get(id).copied();
        if storage.presence(&record)? != (true, true) {
            return Err(EngineError::Rejected(
                "Project storage is incomplete; manual inspection required".into(),
            ));
        }
        Ok(StorageTarget {
            storage,
            record,
            id,
            assigned,
        })
    }

    fn idle_storage_worker(&self) -> Result<usize, EngineError> {
        self.workers
            .iter()
            .enumerate()
            .find_map(|(index, worker)| {
                (worker.enabled.load(Ordering::Acquire)
                    && worker
                        .state
                        .try_lock()
                        .is_ok_and(|state| *state == Slot::Idle))
                .then_some(index)
            })
            .ok_or_else(|| EngineError::Rejected("No idle eligible worker".into()))
    }

    async fn checked_storage_worker(
        &self,
        target: &StorageTarget<'_>,
        index: usize,
        state: &mut Slot,
    ) -> Result<(), EngineError> {
        if target.assigned.is_some() {
            self.close_locked(index, state, target.id).await?;
        }
        if *state != Slot::Idle || !Self::native_idle(&self.workers[index]).await? {
            *state = Slot::Uncertain;
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    async fn send_delete(
        &self,
        target: &StorageTarget<'_>,
        index: usize,
        state: &mut Slot,
    ) -> Result<(), EngineError> {
        let worker = &self.workers[index];
        let result = Self::management_post(worker, "/delete_project", &target.request()).await;
        let result = self
            .release_on_queue_rejection(target.id, state, result)
            .await?;
        if result["success"] != true
            || target.storage.presence(&target.record)? != (false, false)
            || !Self::native_idle(worker).await?
        {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    // Only the original dispatch can prove that no mutation took place.
    async fn release_on_queue_rejection(
        &self,
        id: &str,
        state: &mut Slot,
        result: Result<Value, EngineError>,
    ) -> Result<Value, EngineError> {
        if matches!(result, Err(EngineError::Queue(_))) {
            self.routes.lock().await.assignments.remove(id);
            *state = Slot::Idle;
        }
        result
    }

    async fn finish_delete(&self, target: &StorageTarget<'_>, state: &mut Slot) -> Value {
        let mut routes = self.routes.lock().await;
        routes.assignments.remove(target.id);
        routes.records.remove(target.id);
        *state = Slot::Idle;
        target.receipt()
    }

    async fn delete_candidate(
        &self,
        target: &StorageTarget<'_>,
        index: usize,
    ) -> Result<Value, EngineError> {
        let worker = &self.workers[index];
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Worker is busy".into()))?;
        self.checked_storage_worker(target, index, &mut state)
            .await?;
        *state = Slot::Uncertain;
        self.routes
            .lock()
            .await
            .assignments
            .insert(target.id.into(), index);
        self.send_delete(target, index, &mut state).await?;
        Ok(self.finish_delete(target, &mut state).await)
    }

    /// A rename changes the path-derived ID. Hold the lifecycle gate until both
    /// filesystem postconditions and the replacement route have been verified.
    pub async fn rename_project(&self, id: &str, name: &str) -> Result<Value, EngineError> {
        let storage = self.storage.as_ref().ok_or(EngineError::Invalid(
            "read-only project storage not configured",
        ))?;
        let _allocation = self.lifecycle()?;
        self.reconcile_idle_slots().await?;
        self.require_quiescent()?;
        let source = self.storage_target(id, storage).await?;
        if source.assigned.is_some() {
            return Err(EngineError::CallerRejected(
                "Close the project before renaming it".into(),
            ));
        }
        let dest = self.rename_destination(&source, storage, name).await?;
        self.rename_closed(&source, &dest, dest.id()?).await
    }

    async fn rename_destination(
        &self,
        source: &StorageTarget<'_>,
        storage: &ProjectStorage,
        name: &str,
    ) -> Result<Project, EngineError> {
        let parent = std::path::Path::new(&source.record.path)
            .parent()
            .and_then(std::path::Path::to_str)
            .ok_or(EngineError::InvalidResponse)?;
        let dest = storage.destination(name, parent)?;
        storage.require_absent(&dest)?;
        if self
            .routes
            .lock()
            .await
            .assignments
            .contains_key(&dest.id()?)
        {
            return Err(EngineError::CallerRejected("Destination is in use".into()));
        }
        Ok(dest)
    }

    async fn rename_closed(
        &self,
        source: &StorageTarget<'_>,
        dest: &Project,
        new_id: String,
    ) -> Result<Value, EngineError> {
        let index = self.idle_storage_worker()?;
        let worker = &self.workers[index];
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Worker is busy".into()))?;
        self.checked_storage_worker(source, index, &mut state)
            .await?;
        self.dispatch_rename(&mut state, (worker, source, dest, new_id))
            .await
    }

    async fn dispatch_rename(
        &self,
        state: &mut Slot,
        (worker, source, dest, new_id): RenameInputs<'_, '_, '_, '_>,
    ) -> Result<Value, EngineError> {
        let mut body = source.request();
        body.insert("newName".into(), json!(dest.name));
        self.routes
            .lock()
            .await
            .assignments
            .insert(source.id.into(), self.worker_index(worker)?);
        *state = Slot::Uncertain;
        let reply = self.send_rename(worker, &body).await;
        if matches!(reply, Err(EngineError::Queue(_))) {
            return self
                .release_on_queue_rejection(source.id, state, reply)
                .await;
        }
        self.finish_rename(state, (worker, source, dest, new_id), reply)
            .await
    }

    async fn send_rename(
        &self,
        worker: &Worker,
        body: &crate::engine::Arguments,
    ) -> Result<Value, EngineError> {
        worker
            .engine
            .request(NativeCall {
                method: Method::POST,
                path: "/rename_project",
                query: &BTreeMap::new(),
                body: Some(body),
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await
    }

    fn worker_index(&self, worker: &Worker) -> Result<usize, EngineError> {
        self.workers
            .iter()
            .position(|candidate| std::ptr::eq(candidate, worker))
            .ok_or(EngineError::InvalidResponse)
    }

    async fn finish_rename(
        &self,
        state: &mut Slot,
        (worker, source, dest, new_id): RenameInputs<'_, '_, '_, '_>,
        reply: Result<Value, EngineError>,
    ) -> Result<Value, EngineError> {
        let old = source.storage.presence(&source.record)?;
        let new = source.storage.presence(dest)?;
        if !Self::native_idle(worker).await? {
            return Err(EngineError::OutcomeUnknown);
        }
        let mut routes = self.routes.lock().await;
        Self::confirm_rename_reply((&mut routes, state, source, dest), reply, (old, new))?;
        routes.assignments.remove(source.id);
        routes.records.remove(source.id);
        routes.records.insert(new_id.clone(), dest.clone());
        *state = Slot::Idle;
        Ok(
            json!({"renamed":true,"previous_project_id":source.id,"previous_name":source.record.name,
            "project_id":new_id,"name":dest.name,"path":dest.path,"session":"available"}),
        )
    }

    fn confirm_rename_reply(
        (routes, state, source, dest): (&mut Routes, &mut Slot, &StorageTarget<'_>, &Project),
        reply: Result<Value, EngineError>,
        (old, new): ((bool, bool), (bool, bool)),
    ) -> Result<(), EngineError> {
        match reply {
            Ok(value) if Self::rename_succeeded(&value, dest, old, new) => Ok(()),
            Err(error @ EngineError::Rejected(_))
                if old == (true, true) && new == (false, false) =>
            {
                routes.assignments.remove(source.id);
                *state = Slot::Idle;
                Err(error)
            }
            _ => Err(EngineError::OutcomeUnknown),
        }
    }

    fn rename_succeeded(
        value: &Value,
        dest: &Project,
        old: (bool, bool),
        new: (bool, bool),
    ) -> bool {
        value["success"] == true
            && value["project_path"] == dest.path
            && value["name"] == dest.name
            && old == (false, false)
            && new == (true, true)
    }

    pub async fn delete_project(&self, id: &str) -> Result<Value, EngineError> {
        let storage = self.storage.as_ref().ok_or(EngineError::Invalid(
            "read-only project storage not configured",
        ))?;
        let _allocation = self.lifecycle()?;
        self.reconcile_idle_slots().await?;
        self.require_quiescent()?;
        let target = self.storage_target(id, storage).await?;
        let index = match target.assigned {
            Some(index) => index,
            None => self.idle_storage_worker()?,
        };
        self.delete_candidate(&target, index).await
    }

    fn save_pending(
        worker: &Worker,
        state: &mut Slot,
        spec: &WorkerControl<'_>,
        before: Option<u32>,
    ) -> Result<PendingControl, EngineError> {
        let was_enabled = worker.enabled.swap(false, Ordering::AcqRel);
        *state = Slot::Uncertain;
        let pending = PendingControl {
            action: spec.action.into(),
            heap: spec.heap,
            before,
            was_enabled,
        };
        *worker
            .pending_control
            .lock()
            .map_err(|_| EngineError::OutcomeUnknown)? = Some(pending.clone());
        Ok(pending)
    }

    fn initial_control(
        &self,
        worker: &Worker,
        state: &mut Slot,
        spec: &WorkerControl<'_>,
    ) -> Result<PendingControl, EngineError> {
        let before = spec.supervisor.pid(spec.index)?;
        let stopped = spec.supervisor.stopped(spec.index)?;
        let command = supervisor_command(spec, before, stopped)?;
        let pending = Self::save_pending(worker, state, spec, before)?;
        let send = worker
            .engine
            .prepare_control(spec.action, spec.heap, before)?;
        if send {
            spec.supervisor.send(spec.index, command)?;
        }
        Ok(pending)
    }

    fn choose_control(
        &self,
        worker: &Worker,
        state: &mut Slot,
        spec: &WorkerControl<'_>,
    ) -> Result<PendingControl, EngineError> {
        let pending = worker
            .pending_control
            .lock()
            .map_err(|_| EngineError::OutcomeUnknown)?
            .clone();
        if let Some(pending) = pending {
            control_matches_pending(&pending, spec)?;
            return Ok(pending);
        }
        self.initial_control(worker, state, spec)
    }

    async fn observe_control(
        worker: &Worker,
        spec: &WorkerControl<'_>,
        pending: &PendingControl,
        deadline: tokio::time::Instant,
    ) -> Result<(Option<u32>, bool), EngineError> {
        let pid = spec.supervisor.pid(spec.index)?;
        let marker = spec.supervisor.stopped(spec.index)?;
        if spec.action == "stop" {
            return Ok((pid, marker && pid.is_none()));
        }
        let generation = pid.is_some() && pid != pending.before && !marker;
        let heap_ok = spec.action != "heap" || spec.supervisor.heap(spec.index)? == spec.heap;
        if !generation || !heap_ok {
            return Ok((pid, false));
        }
        let budget = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(Duration::from_secs(2));
        Ok((
            pid,
            !budget.is_zero() && worker.engine.recovery_idle(budget).await,
        ))
    }

    async fn released_worker_assignment(&self, index: usize) -> Option<String> {
        let mut routes = self.routes.lock().await;
        let previous = routes
            .assignments
            .iter()
            .find_map(|(id, slot)| (*slot == index).then_some(id.clone()));
        if let Some(id) = &previous {
            routes.assignments.remove(id);
        }
        previous
    }

    fn worker_control_receipt(
        outcome: &ControlOutcome<'_>,
        previous: Option<String>,
        enabled: bool,
    ) -> Result<Value, EngineError> {
        let spec = outcome.spec;
        Ok(
            json!({"worker_index":spec.index,"previous_project_id":previous,
            "previous_pid":outcome.pending.before,"pid":outcome.pid,
            "enabled":enabled,"recovered":spec.action=="recover",
            "stopped":spec.action=="stop","started":spec.action=="start",
            "configured_max_heap_mb":spec.supervisor.heap(spec.index)?,
            "persisted":spec.action=="heap","restart_method":"native-supervisor",
            "queued":0,"running":false}),
        )
    }

    async fn finish_control(
        &self,
        worker: &Worker,
        state: &mut Slot,
        outcome: ControlOutcome<'_>,
    ) -> Result<Value, EngineError> {
        worker.engine.complete_control(outcome.pid)?;
        let previous = self.released_worker_assignment(outcome.spec.index).await;
        *state = Slot::Idle;
        *worker
            .pending_control
            .lock()
            .map_err(|_| EngineError::OutcomeUnknown)? = None;
        let enabled = outcome.spec.action == "start"
            || (outcome.spec.action != "stop" && outcome.pending.was_enabled);
        worker.enabled.store(enabled, Ordering::Release);
        Self::worker_control_receipt(&outcome, previous, enabled)
    }

    async fn wait_control(
        &self,
        worker: &Worker,
        state: &mut Slot,
        spec: &WorkerControl<'_>,
        pending: &PendingControl,
    ) -> Result<Value, EngineError> {
        let deadline = tokio::time::Instant::now() + spec.timeout;
        loop {
            let (pid, ready) = Self::observe_control(worker, spec, pending, deadline).await?;
            if ready {
                return self
                    .finish_control(worker, state, ControlOutcome { spec, pending, pid })
                    .await;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineError::OutcomeUnknown);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Reconcile the existing supervisor's observed process generation.
    /// A busy worker is not forcibly interrupted by an ordinary control call.
    pub async fn control_worker(&self, spec: WorkerControl<'_>) -> Result<Value, EngineError> {
        let _allocation = self.lifecycle()?;
        let worker = self
            .workers
            .get(spec.index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let mut state = worker.state.try_lock().map_err(|_| {
            EngineError::CallerRejected(
                "Worker is busy; cancel or finish the active operation first".into(),
            )
        })?;
        let pending = self.choose_control(worker, &mut state, &spec)?;
        self.wait_control(worker, &mut state, &spec, &pending).await
    }

    pub async fn worker_heap_settings(
        &self,
        supervisor: &crate::supervisor::Supervisor,
        index: usize,
    ) -> Result<Value, EngineError> {
        self.workers
            .get(index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let value = supervisor.heap(index)?;
        Ok(
            json!({"worker_index":index,"configured_max_heap_mb":value,"override_present":value.is_some(),
            "note":"Persisted JVM heap ceiling, not measured process RSS."}),
        )
    }
}
