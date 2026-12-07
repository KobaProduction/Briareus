//! Stable project identities and exclusive, fail-closed worker ownership.
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::{
    engine::{Arguments, Engine, EngineError},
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

struct Worker {
    engine: Engine,
    state: Mutex<Slot>,
    enabled: AtomicBool,
    last_used: std::sync::Mutex<std::time::Instant>,
    pending_control: std::sync::Mutex<Option<PendingControl>>,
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

impl ProjectLease<'_> {
    pub(crate) fn confirmed(&self) -> bool {
        *self.state != Slot::Uncertain
    }

    pub(crate) async fn request(
        &mut self,
        method: Method,
        path: &str,
        query: &BTreeMap<String, String>,
        body: Option<&Arguments>,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        if !self.confirmed() {
            return Err(EngineError::OutcomeUnknown);
        }
        let previous = std::mem::replace(&mut *self.state, Slot::Uncertain);
        let result = self
            .engine
            .request(method, path, query, body, timeout)
            .await;
        if result.is_ok()
            || matches!(
                &result,
                Err(EngineError::Rejected(_) | EngineError::CallerRejected(_))
            )
        {
            *self.state = previous;
        }
        result
    }

    pub(crate) fn worker_index(&self) -> usize {
        self.index
    }

    /// Managed job retains native success=false payloads and console output.
    pub(crate) async fn job_request(
        &mut self,
        request: &crate::dispatch::NativeRequest,
    ) -> Result<Value, EngineError> {
        if !matches!(*self.state, Slot::Active(_)) {
            return Err(EngineError::OutcomeUnknown);
        }
        let previous = std::mem::replace(&mut *self.state, Slot::Uncertain);
        let result = self
            .engine
            .request_value(
                request.method.clone(),
                &request.path,
                &request.query,
                request.body.as_ref(),
                request.timeout,
            )
            .await;
        // A non-JSON script response does not prove execution completed.
        if result.as_ref().is_ok_and(Value::is_object) {
            *self.state = previous;
        } else if result.is_ok() {
            return Err(EngineError::OutcomeUnknown);
        }
        result
    }
    pub(crate) async fn post(
        &mut self,
        path: &str,
        body: Arguments,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        self.request(Method::POST, path, &BTreeMap::new(), Some(&body), timeout)
            .await
    }
    /// The native restore closes the previous project and leaves the new one
    /// on disk, unopened. Reconcile this lifecycle operation before releasing
    /// the lease, including native failures that occur after the close.
    pub(crate) async fn restore(
        &mut self,
        body: Arguments,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        if !matches!(*self.state, Slot::Active(_)) {
            return Err(EngineError::OutcomeUnknown);
        }
        let old_id = self.project.id()?;
        *self.state = Slot::Uncertain;
        let result = self
            .engine
            .request(
                Method::POST,
                "/restore_project",
                &BTreeMap::new(),
                Some(&body),
                timeout,
            )
            .await;
        if result.is_err()
            && !matches!(
                &result,
                Err(EngineError::Rejected(_) | EngineError::CallerRejected(_))
            )
        {
            return result;
        }
        let info = self
            .engine
            .request(
                Method::GET,
                "/get_project_info",
                &BTreeMap::new(),
                None,
                MANAGEMENT_TIMEOUT,
            )
            .await?;
        if info.get("has_project") == Some(&Value::Bool(false)) {
            let mut routes = self.routes.lock().await;
            if routes.assignments.get(&old_id) != Some(&self.index) {
                return Err(EngineError::OutcomeUnknown);
            }
            routes.assignments.remove(&old_id);
            *self.state = Slot::Idle;
            let mut value = result?;
            let record = Project {
                name: value
                    .get("project")
                    .and_then(Value::as_str)
                    .ok_or(EngineError::InvalidResponse)?
                    .to_owned(),
                path: value
                    .get("project_path")
                    .and_then(Value::as_str)
                    .ok_or(EngineError::InvalidResponse)?
                    .to_owned(),
            };
            let new_id = record.id()?;
            if value.get("success") != Some(&Value::Bool(true))
                || body.get("project_name").and_then(Value::as_str) != Some(record.name.as_str())
                || new_id == old_id
            {
                return Err(EngineError::InvalidResponse);
            }
            routes.records.insert(new_id.clone(), record);
            value["project_id"] = json!(new_id);
            value["session"] = json!("available");
            return Ok(value);
        }
        // The reviewed native restore implementation never opens a new
        // project. A rejection before closing the original may preserve it.
        if result.is_err()
            && info.get("has_project") == Some(&Value::Bool(true))
            && info.get("project_name").and_then(Value::as_str) == Some(self.project.name.as_str())
        {
            *self.state = Slot::Active(self.project.clone());
            return result;
        }
        Err(EngineError::OutcomeUnknown)
    }
}

impl ProjectPool {
    /// Read descriptor metadata from every configured worker. No project
    /// lease or native mutation; publish a catalog only after all agree.
    pub(crate) async fn probe_schemas(
        &self,
    ) -> Result<Vec<crate::engine::NativeSchema>, EngineError> {
        let mut probes = tokio::task::JoinSet::new();
        for worker in self.workers.iter() {
            let engine = worker.engine.clone();
            probes.spawn(async move { engine.probe_schema().await });
        }
        let mut schemas = Vec::with_capacity(self.workers.len());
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
        let pool = Self {
            workers: Arc::new(
                engines
                    .into_iter()
                    .map(|engine| Worker {
                        engine,
                        state: Mutex::new(Slot::Idle),
                        enabled: AtomicBool::new(true),
                        last_used: std::sync::Mutex::new(std::time::Instant::now()),
                        pending_control: std::sync::Mutex::new(None),
                    })
                    .collect(),
            ),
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

    async fn verify_idle_workers(&self) -> Result<(), EngineError> {
        let _allocation = self.allocation.lock().await;
        for worker in self.workers.iter() {
            let state = worker.state.lock().await;
            if *state != Slot::Idle {
                return Err(EngineError::CallerRejected(
                    "Worker pool is not idle".into(),
                ));
            }
            let info = worker
                .engine
                .request(
                    Method::GET,
                    "/get_project_info",
                    &BTreeMap::new(),
                    None,
                    MANAGEMENT_TIMEOUT,
                )
                .await?;
            if let Some(storage) = &self.storage {
                let info = worker
                    .engine
                    .request(
                        Method::GET,
                        "/get_storage_info",
                        &BTreeMap::new(),
                        None,
                        MANAGEMENT_TIMEOUT,
                    )
                    .await?;
                storage.matches_engine(&info)?;
            }
            if info.get("has_project") != Some(&Value::Bool(false)) {
                return Err(EngineError::Rejected(
                    "Existing engine session must be released before starting the direct router"
                        .into(),
                ));
            }
        }
        Ok(())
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
            .request(Method::GET, path, query, None, MANAGEMENT_TIMEOUT)
            .await;
        if result.is_ok()
            || matches!(
                &result,
                Err(EngineError::Rejected(_) | EngineError::CallerRejected(_))
            )
        {
            *state = previous;
        }
        result
    }

    async fn inventory(
        &self,
        index: usize,
        state: &mut Slot,
        search_dir: &str,
    ) -> Result<Vec<Project>, EngineError> {
        let worker = &self.workers[index];
        let mut query = BTreeMap::new();
        if !search_dir.is_empty() {
            query.insert("searchDir".into(), search_dir.into());
        }
        if matches!(state, Slot::Idle | Slot::IdleUnavailable) && worker.engine.has_worker_fence() {
            if self
                .routes
                .lock()
                .await
                .assignments
                .values()
                .any(|slot| *slot == index)
                || worker
                    .pending_control
                    .lock()
                    .map_err(|_| EngineError::OutcomeUnknown)?
                    .is_some()
            {
                *state = Slot::Uncertain;
                return Err(EngineError::OutcomeUnknown);
            }
            // Set the retryable state before awaiting: cancellation of a
            // read-only probe is not an unknown mutation.
            *state = Slot::IdleUnavailable;
            let probe = tokio::time::timeout(
                Duration::from_secs(5),
                worker
                    .engine
                    .idle_inventory(&query, self.storage.as_ref(), Duration::from_secs(5)),
            )
            .await
            .map_err(|_| EngineError::OutcomeUnknown)??;
            match probe {
                Some(records) => {
                    *state = Slot::Idle;
                    return Ok(records);
                }
                None => {
                    *state = Slot::Uncertain;
                    return Err(EngineError::Rejected(
                        "An engine worker has an unknown session".into(),
                    ));
                }
            }
        }
        let value = Self::checked_read(worker, state, "/list_projects", &query).await?;
        let records = value.get("projects").cloned().unwrap_or(value);
        serde_json::from_value(records).map_err(|_| EngineError::InvalidResponse)
    }

    pub async fn list_projects(&self, query: &str, search_dir: &str) -> Result<Value, EngineError> {
        let mut records = BTreeMap::new();
        let mut complete = true;
        let mut reached = false;
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut slot) = worker.state.try_lock() else {
                complete = false;
                continue;
            };
            if *slot == Slot::Uncertain {
                complete = false;
                continue;
            }
            match self.inventory(index, &mut slot, search_dir).await {
                Ok(items) => {
                    reached = true;
                    for project in items {
                        records.insert(project.id()?, project);
                    }
                }
                Err(_) => complete = false,
            }
        }
        let mut routes = self.routes.lock().await;
        if !reached && routes.records.is_empty() {
            return Err(EngineError::Rejected(
                "No worker could list projects".into(),
            ));
        }
        if !complete && search_dir.is_empty() {
            for (id, record) in &routes.records {
                records.entry(id.clone()).or_insert_with(|| record.clone());
            }
        }
        routes.records.extend(records.clone());
        let needle = query.to_lowercase();
        let mut items = Vec::new();
        for (id, project) in records {
            if !needle.is_empty()
                && !project.name.to_lowercase().contains(&needle)
                && !project.path.to_lowercase().contains(&needle)
                && !id.contains(&needle)
            {
                continue;
            }
            let index = routes.assignments.get(&id).copied();
            let session = match index {
                None => "available",
                Some(index) => match self.workers[index].state.try_lock() {
                    Ok(state) if matches!(*state, Slot::Active(_)) => "active",
                    Ok(_) => "uncertain",
                    Err(_) => "busy",
                },
            };
            items.push(
                json!({"project_id":id,"name":project.name,"path":project.path,
                "session":session,"worker_index":index}),
            );
        }
        Ok(
            json!({"count":items.len(),"projects":items,"worker_count":self.workers.len(),"complete":complete,
                "workers":self.worker_status(&routes)}),
        )
    }

    pub async fn open_project(&self, id: &str) -> Result<Value, EngineError> {
        // Serialize only routing changes, not independent analysis calls.
        let _allocation = self
            .allocation
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Project routing is busy".into()))?;
        let existing = self.routes.lock().await.assignments.get(id).copied();
        if let Some(index) = existing {
            if !self.workers[index].enabled.load(Ordering::Acquire) {
                return Err(EngineError::CallerRejected(
                    "Project worker is disabled".into(),
                ));
            }
            let mut state = self.workers[index]
                .state
                .try_lock()
                .map_err(|_| EngineError::CallerRejected("Project is busy".into()))?;
            if let Err(error) = self.workers[index].engine.ensure_worker_ready() {
                *state = Slot::Uncertain;
                return Err(error);
            }
            if let Slot::Active(project) = &*state {
                if let Ok(mut last) = self.workers[index].last_used.lock() {
                    *last = std::time::Instant::now();
                }
                return Ok(
                    json!({"project_id":id,"name":project.name,"path":project.path,
                    "session":"active","worker_index":index,"in_flight":0}),
                );
            }
            return Err(EngineError::Rejected(
                "Project worker outcome is uncertain; recover explicitly".into(),
            ));
        }
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut state) = worker.state.try_lock() else {
                continue;
            };
            if !matches!(*state, Slot::Idle | Slot::IdleUnavailable)
                || !worker.enabled.load(Ordering::Acquire)
            {
                continue;
            }
            let Ok(records) = self.inventory(index, &mut state, "").await else {
                continue;
            };
            let Some(project) = records
                .into_iter()
                .find(|p| p.id().is_ok_and(|value| value == id))
            else {
                continue;
            };
            let info =
                Self::checked_read(worker, &mut state, "/get_project_info", &BTreeMap::new())
                    .await?;
            // Never adopt an existing session by name: same names may refer to different projects.
            if info.get("has_project") != Some(&Value::Bool(false)) {
                *state = Slot::Uncertain;
                return Err(EngineError::Rejected(
                    "An engine worker has an unknown session".into(),
                ));
            }
            *state = Slot::Uncertain;
            {
                let mut routes = self.routes.lock().await;
                routes.assignments.insert(id.into(), index);
                routes.records.insert(id.into(), project.clone());
            }
            let body = Arguments::from_iter([("path".into(), json!(project.path))]);
            let opened = worker
                .engine
                .request(
                    Method::POST,
                    "/open_project",
                    &BTreeMap::new(),
                    Some(&body),
                    MANAGEMENT_TIMEOUT,
                )
                .await;
            let opened = match opened {
                Ok(value) => value,
                Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_))) => {
                    if Self::native_idle(worker).await? {
                        self.routes.lock().await.assignments.remove(id);
                        *state = Slot::Idle;
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
            if opened.get("success") != Some(&Value::Bool(true))
                || opened.get("project").and_then(Value::as_str) != Some(project.name.as_str())
            {
                return Err(EngineError::OutcomeUnknown);
            }
            let info = worker
                .engine
                .request(
                    Method::GET,
                    "/get_project_info",
                    &BTreeMap::new(),
                    None,
                    MANAGEMENT_TIMEOUT,
                )
                .await?;
            if info.get("has_project") != Some(&Value::Bool(true))
                || info.get("project_name").and_then(Value::as_str) != Some(project.name.as_str())
            {
                return Err(EngineError::OutcomeUnknown);
            }
            *state = Slot::Active(project.clone());
            if let Ok(mut last) = worker.last_used.lock() {
                *last = std::time::Instant::now();
            }
            return Ok(
                json!({"project_id":id,"name":project.name,"path":project.path,
                "session":"active","worker_index":index,"in_flight":0}),
            );
        }
        Err(EngineError::Rejected(
            "No idle eligible worker could open this project; call list_projects first".into(),
        ))
    }

    async fn assigned_worker(&self, id: &str) -> Result<usize, EngineError> {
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

    pub(crate) async fn lease(&self, id: &str) -> Result<ProjectLease<'_>, EngineError> {
        let index = self.assigned_worker(id).await?;
        let worker = &self.workers[index];
        let mut state = worker.state.try_lock().map_err(|_| {
            EngineError::CallerRejected("Project is busy; no request queued".into())
        })?;
        if !worker.enabled.load(Ordering::Acquire) {
            return Err(EngineError::CallerRejected(
                "Project worker is disabled".into(),
            ));
        }
        if let Err(error) = worker.engine.ensure_worker_ready() {
            *state = Slot::Uncertain;
            return Err(error);
        }
        let Slot::Active(project) = &*state else {
            return Err(EngineError::Rejected(
                "Project worker outcome is uncertain; recover explicitly".into(),
            ));
        };
        if project.id()? != id {
            return Err(EngineError::CallerRejected(
                "Project assignment changed".into(),
            ));
        }
        let project = project.clone();
        Ok(ProjectLease {
            engine: &worker.engine,
            state,
            project,
            routes: &self.routes,
            index,
            last_used: &worker.last_used,
        })
    }

    pub async fn call(
        &self,
        id: &str,
        method: Method,
        path: &str,
        query: &BTreeMap<String, String>,
        body: Option<&Arguments>,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        self.lease(id)
            .await?
            .request(method, path, query, body, timeout)
            .await
    }

    pub async fn session_info(&self, id: &str) -> Result<Value, EngineError> {
        let routes = self.routes.lock().await;
        let project = routes
            .records
            .get(id)
            .ok_or_else(|| EngineError::CallerRejected("Unknown project_id".into()))?;
        let index = routes.assignments.get(id).copied();
        let (session, running) = match index {
            None => ("available", false),
            Some(index) => match self.workers[index].state.try_lock() {
                Ok(state) if matches!(*state, Slot::Active(_)) => ("active", false),
                Ok(_) => ("uncertain", false),
                Err(_) => ("active", true),
            },
        };
        Ok(
            json!({"project_id":id,"name":project.name,"path":project.path,
            "session":session,"worker_index":index,"running":running,
            "in_flight":usize::from(running),"queued":0}),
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
            .request(
                Method::GET,
                "/get_project_info",
                &BTreeMap::new(),
                None,
                MANAGEMENT_TIMEOUT,
            )
            .await?;
        info.get("has_project")
            .and_then(Value::as_bool)
            .map(|value| !value)
            .ok_or(EngineError::InvalidResponse)
    }

    fn worker_status(&self, routes: &Routes) -> Vec<Value> {
        self.workers.iter().enumerate().map(|(index,worker)|{
            let project_id=routes.assignments.iter().find_map(|(id,slot)|(*slot==index).then_some(id));
            let (session,running)=match worker.state.try_lock(){
                Ok(state)=>match &*state{Slot::Idle=>("idle",false),Slot::Active(_)=>("active",false),Slot::Uncertain|Slot::IdleUnavailable=>("uncertain",false)},
                Err(_)=>("busy",true),
            };
            json!({"worker_index":index,"project_id":project_id,"project_name":project_id.and_then(|id|routes.records.get(id)).map(|p|&p.name),
                "state":session,"enabled":worker.enabled.load(Ordering::Acquire),"healthy":if session=="uncertain"{Some(false)}else{None},
                "running":running,"in_flight":usize::from(running),"queued":0})
        }).collect()
    }

    /// Reap only confirmed, unused active sessions. A failed save or close
    /// leaves the project attached/quarantined rather than discarding edits.
    pub async fn release_idle(&self, timeout: Duration) -> usize {
        if timeout.is_zero() {
            return 0;
        }
        let Ok(_allocation) = self.lifecycle() else {
            return 0;
        };
        let mut released = 0;
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut state) = worker.state.try_lock() else {
                continue;
            };
            let Slot::Active(project) = &*state else {
                continue;
            };
            if !worker.enabled.load(Ordering::Acquire)
                || !worker
                    .last_used
                    .lock()
                    .is_ok_and(|last| last.elapsed() >= timeout)
            {
                continue;
            }
            let Ok(id) = project.id() else {
                continue;
            };
            if self.save_and_close(index, &mut state, &id).await.is_ok() {
                released += 1;
            }
        }
        released
    }

    async fn save_and_close(
        &self,
        index: usize,
        state: &mut Slot,
        id: &str,
    ) -> Result<(), EngineError> {
        let worker = &self.workers[index];
        let previous = std::mem::replace(state, Slot::Uncertain);
        let result = worker
            .engine
            .request(
                Method::GET,
                "/save_all_programs",
                &BTreeMap::new(),
                None,
                MANAGEMENT_TIMEOUT,
            )
            .await;
        match result {
            Ok(value) => {
                *state = previous;
                if value["success"] != true {
                    return Err(EngineError::Rejected(
                        "Native save did not succeed; project remains open".into(),
                    ));
                }
            }
            Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_))) => {
                *state = previous;
                return Err(error);
            }
            Err(error) => return Err(error),
        }
        self.close_locked(index, state, id).await?;
        Ok(())
    }

    /// Shutdown never forcibly interrupts jobs or uncertain requests. Save and
    /// close only known, unleased sessions; leave incomplete work recoverable.
    pub async fn shutdown_sessions(&self) -> Value {
        let Ok(_allocation) = self.lifecycle() else {
            return json!({"complete":false,"reason":"routing busy"});
        };
        let mut closed = Vec::new();
        let mut incomplete = Vec::new();
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut state) = worker.state.try_lock() else {
                incomplete.push(json!({"worker_index":index,"reason":"busy"}));
                continue;
            };
            match &*state {
                Slot::Idle => {}
                Slot::Uncertain | Slot::IdleUnavailable => {
                    incomplete.push(json!({"worker_index":index,"reason":"uncertain"}))
                }
                Slot::Active(project) => {
                    let result = match project.id() {
                        Ok(id) => self.save_and_close(index, &mut state, &id).await,
                        Err(error) => Err(error),
                    };
                    match result {
                        Ok(()) => closed.push(index),
                        Err(error) => incomplete
                            .push(json!({"worker_index":index,"reason":error.to_string()})),
                    }
                }
            }
        }
        json!({"complete":incomplete.is_empty(),"closed_workers":closed,"incomplete":incomplete})
    }

    pub async fn workers(&self) -> Value {
        let routes = self.routes.lock().await;
        json!({"workers":self.worker_status(&routes),"worker_count":self.workers.len()})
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

    async fn close_locked(
        &self,
        index: usize,
        state: &mut Slot,
        id: &str,
    ) -> Result<Value, EngineError> {
        if !matches!(state,Slot::Active(project) if project.id().is_ok_and(|value|value==id)) {
            return Err(EngineError::Rejected(
                "Project worker outcome is uncertain; recover explicitly".into(),
            ));
        }
        *state = Slot::Uncertain;
        let worker = &self.workers[index];
        let response = worker
            .engine
            .request(
                Method::POST,
                "/close_project",
                &BTreeMap::new(),
                Some(&Arguments::new()),
                MANAGEMENT_TIMEOUT,
            )
            .await?;
        if response.get("success") != Some(&Value::Bool(true)) || !Self::native_idle(worker).await?
        {
            return Err(EngineError::OutcomeUnknown);
        }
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

    pub async fn set_worker_enabled(
        &self,
        index: usize,
        enabled: bool,
        close: bool,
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
        if matches!(*state, Slot::Uncertain | Slot::IdleUnavailable) {
            return Err(EngineError::Rejected(
                "Worker requires explicit recovery".into(),
            ));
        }
        if !enabled
            && close
            && let Slot::Active(project) = &*state
        {
            let id = project.id()?;
            self.close_locked(index, &mut state, &id).await?;
        }
        worker.enabled.store(enabled, Ordering::Release);
        drop(state);
        let routes = self.routes.lock().await;
        let mut status = self.worker_status(&routes).swap_remove(index);
        status["changed"] = json!(true);
        Ok(status)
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
        for (index, worker) in self.workers.iter().enumerate() {
            let Ok(mut state) = worker.state.try_lock() else {
                continue;
            };
            if *state != Slot::Idle || !worker.enabled.load(Ordering::Acquire) {
                continue;
            }
            if !Self::native_idle(worker).await? {
                *state = Slot::Uncertain;
                return Err(EngineError::OutcomeUnknown);
            }
            let parent = std::path::Path::new(&record.path)
                .parent()
                .and_then(|path| path.to_str())
                .ok_or(EngineError::InvalidResponse)?;
            storage.require_absent(&record)?;
            *state = Slot::Uncertain;
            {
                let mut routes = self.routes.lock().await;
                routes.assignments.insert(id.clone(), index);
                routes.records.insert(id.clone(), record.clone());
            }
            let body = Arguments::from_iter([
                ("name".into(), json!(name)),
                ("parentDir".into(), json!(parent)),
            ]);
            let created = worker
                .engine
                .request(
                    Method::POST,
                    "/create_project",
                    &BTreeMap::new(),
                    Some(&body),
                    MANAGEMENT_TIMEOUT,
                )
                .await;
            let result = match created {
                Ok(value) => value,
                Err(error @ (EngineError::Rejected(_) | EngineError::CallerRejected(_))) => {
                    if Self::native_idle(worker).await?
                        && storage.presence(&record)? == (false, false)
                    {
                        let mut routes = self.routes.lock().await;
                        routes.assignments.remove(&id);
                        routes.records.remove(&id);
                        *state = Slot::Idle;
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
            let info = worker
                .engine
                .request(
                    Method::GET,
                    "/get_project_info",
                    &BTreeMap::new(),
                    None,
                    MANAGEMENT_TIMEOUT,
                )
                .await?;
            if result["success"] != true
                || result["project_path"].as_str() != Some(&record.path)
                || info["has_project"] != true
                || info["project_name"].as_str() != Some(name)
                || storage.presence(&record)? != (true, true)
            {
                return Err(EngineError::OutcomeUnknown);
            }
            *state = Slot::Active(record.clone());
            if let Ok(mut last) = worker.last_used.lock() {
                *last = std::time::Instant::now();
            }
            return Ok(
                json!({"project_id":id,"name":record.name,"path":record.path,"session":"active","worker_index":index}),
            );
        }
        Err(EngineError::Rejected("No idle eligible worker".into()))
    }

    pub async fn delete_project(&self, id: &str) -> Result<Value, EngineError> {
        let storage = self.storage.as_ref().ok_or(EngineError::Invalid(
            "read-only project storage not configured",
        ))?;
        let _allocation = self.lifecycle()?;
        self.reconcile_idle_slots().await?;
        self.require_quiescent()?;
        let (record, assigned) = {
            let routes = self.routes.lock().await;
            (
                routes.records.get(id).cloned().ok_or(EngineError::Invalid(
                    "Unknown project_id; call list_projects first",
                ))?,
                routes.assignments.get(id).copied(),
            )
        };
        if storage.presence(&record)? != (true, true) {
            return Err(EngineError::Rejected(
                "Project storage is incomplete; manual inspection required".into(),
            ));
        }
        let index = match assigned {
            Some(index) => index,
            None => self
                .workers
                .iter()
                .enumerate()
                .find_map(|(index, worker)| {
                    (worker.enabled.load(Ordering::Acquire)
                        && worker
                            .state
                            .try_lock()
                            .is_ok_and(|slot| *slot == Slot::Idle))
                    .then_some(index)
                })
                .ok_or_else(|| EngineError::Rejected("No idle eligible worker".into()))?,
        };
        let worker = &self.workers[index];
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Worker is busy".into()))?;
        if assigned.is_some() {
            self.close_locked(index, &mut state, id).await?;
        }
        if *state != Slot::Idle || !Self::native_idle(worker).await? {
            *state = Slot::Uncertain;
            return Err(EngineError::OutcomeUnknown);
        }
        *state = Slot::Uncertain;
        self.routes
            .lock()
            .await
            .assignments
            .insert(id.into(), index);
        let body = Arguments::from_iter([("projectPath".into(), json!(record.path))]);
        let result = worker
            .engine
            .request(
                Method::POST,
                "/delete_project",
                &BTreeMap::new(),
                Some(&body),
                MANAGEMENT_TIMEOUT,
            )
            .await?;
        if result["success"] != true
            || storage.presence(&record)? != (false, false)
            || !Self::native_idle(worker).await?
        {
            return Err(EngineError::OutcomeUnknown);
        }
        let mut routes = self.routes.lock().await;
        routes.assignments.remove(id);
        routes.records.remove(id);
        *state = Slot::Idle;
        Ok(json!({"project_id":id,"name":record.name,"path":record.path,"deleted":true}))
    }
    /// Reconcile the existing supervisor's observed process generation.
    /// A busy worker is not forcibly interrupted by an ordinary control call.
    pub async fn control_worker(
        &self,
        supervisor: &crate::supervisor::Supervisor,
        index: usize,
        action: &str,
        heap: Option<u32>,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        use crate::supervisor::Command;
        let _allocation = self.lifecycle()?;
        let worker = self
            .workers
            .get(index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let mut state = worker.state.try_lock().map_err(|_| {
            EngineError::CallerRejected(
                "Worker is busy; cancel or finish the active operation first".into(),
            )
        })?;
        let pending = worker
            .pending_control
            .lock()
            .map_err(|_| EngineError::OutcomeUnknown)?
            .clone();
        let pending = if let Some(pending) = pending {
            if pending.action != action || pending.heap != heap {
                return Err(EngineError::Rejected(
                    "A previous supervisor command is unconfirmed; reconcile that command first"
                        .into(),
                ));
            }
            // An explicit retry observes the original operation, never sends it twice.
            pending
        } else {
            let before = supervisor.pid(index)?;
            let stopped = supervisor.stopped(index)?;
            let command = match action {
                "recover" if before.is_some() && !stopped => Command::Restart,
                "stop" if before.is_some() && !stopped => Command::Stop,
                "start" if before.is_none() && stopped => Command::Start,
                "heap"
                    if before.is_some()
                        && !stopped
                        && heap.is_some_and(|v| (128..=32768).contains(&v)) =>
                {
                    Command::Heap(heap.unwrap())
                }
                _ => {
                    return Err(EngineError::Invalid(
                        "invalid worker state or control argument",
                    ));
                }
            };
            let was_enabled = worker.enabled.swap(false, Ordering::AcqRel);
            *state = Slot::Uncertain;
            let pending = PendingControl {
                action: action.into(),
                heap,
                before,
                was_enabled,
            };
            *worker
                .pending_control
                .lock()
                .map_err(|_| EngineError::OutcomeUnknown)? = Some(pending.clone());
            let send = worker.engine.prepare_control(action, heap, before)?;
            if send {
                supervisor.send(index, command)?;
            }
            pending
        };
        let before = pending.before;
        let was_enabled = pending.was_enabled;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let pid = supervisor.pid(index)?;
            let marker = supervisor.stopped(index)?;
            let ready = if action == "stop" {
                marker && pid.is_none()
            } else {
                let generation = pid.is_some() && pid != before && !marker;
                let heap_ok = action != "heap" || supervisor.heap(index)? == heap;
                if generation && heap_ok {
                    let budget = deadline
                        .saturating_duration_since(tokio::time::Instant::now())
                        .min(Duration::from_secs(2));
                    !budget.is_zero() && worker.engine.recovery_idle(budget).await
                } else {
                    false
                }
            };
            if ready {
                worker.engine.complete_control(pid)?;
                let mut routes = self.routes.lock().await;
                let previous = routes
                    .assignments
                    .iter()
                    .find_map(|(id, slot)| (*slot == index).then_some(id.clone()));
                if let Some(id) = &previous {
                    routes.assignments.remove(id);
                }
                *state = Slot::Idle;
                *worker
                    .pending_control
                    .lock()
                    .map_err(|_| EngineError::OutcomeUnknown)? = None;
                let enabled = action == "start" || (action != "stop" && was_enabled);
                worker.enabled.store(enabled, Ordering::Release);
                return Ok(json!({"worker_index":index,"previous_project_id":previous,
                    "previous_pid":before,"pid":pid,"enabled":enabled,
                    "recovered":action=="recover","stopped":action=="stop","started":action=="start",
                    "configured_max_heap_mb":supervisor.heap(index)?,"persisted":action=="heap",
                    "restart_method":"native-supervisor","queued":0,"running":false}));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineError::OutcomeUnknown);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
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
