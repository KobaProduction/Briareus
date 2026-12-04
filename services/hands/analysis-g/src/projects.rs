//! Stable project identities and exclusive, fail-closed worker ownership.
use std::{collections::BTreeMap, sync::Arc, time::Duration};

use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::engine::{Arguments, Engine, EngineError};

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
    Active(Project),
    // A request may have been dispatched, even if its caller was cancelled.
    Uncertain,
}

struct Worker {
    engine: Engine,
    state: Mutex<Slot>,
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
}

// Keep the same worker reserved for an entire multi-request operation.
pub(crate) struct ProjectLease<'a> {
    engine: &'a Engine,
    state: tokio::sync::MutexGuard<'a, Slot>,
    project: Project,
    routes: &'a Mutex<Routes>,
    index: usize,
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
        if result.is_ok() || matches!(&result, Err(EngineError::Rejected(_))) {
            *self.state = previous;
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
        if result.is_err() && !matches!(&result, Err(EngineError::Rejected(_))) {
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
    pub async fn connect(engines: Vec<Engine>) -> Result<Self, EngineError> {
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
                    })
                    .collect(),
            ),
            allocation: Arc::new(Mutex::new(())),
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
                return Err(EngineError::Rejected("Worker pool is not idle".into()));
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
        if result.is_ok() || matches!(&result, Err(EngineError::Rejected(_))) {
            *state = previous;
        }
        result
    }

    async fn inventory(
        worker: &Worker,
        state: &mut Slot,
        search_dir: &str,
    ) -> Result<Vec<Project>, EngineError> {
        let mut query = BTreeMap::new();
        if !search_dir.is_empty() {
            query.insert("searchDir".into(), search_dir.into());
        }
        let value = Self::checked_read(worker, state, "/list_projects", &query).await?;
        let records = value.get("projects").cloned().unwrap_or(value);
        serde_json::from_value(records).map_err(|_| EngineError::InvalidResponse)
    }

    pub async fn list_projects(&self, query: &str, search_dir: &str) -> Result<Value, EngineError> {
        let mut records = BTreeMap::new();
        let mut complete = true;
        let mut reached = false;
        for worker in self.workers.iter() {
            let Ok(mut slot) = worker.state.try_lock() else {
                complete = false;
                continue;
            };
            if *slot == Slot::Uncertain {
                complete = false;
                continue;
            }
            match Self::inventory(worker, &mut slot, search_dir).await {
                Ok(items) => {
                    reached = true;
                    for project in items {
                        records.insert(project.id()?, project);
                    }
                }
                Err(_) => complete = false,
            }
        }
        if !reached {
            return Err(EngineError::Rejected(
                "No worker could list projects".into(),
            ));
        }
        let mut routes = self.routes.lock().await;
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
            json!({"count":items.len(),"projects":items,"worker_count":self.workers.len(),"complete":complete}),
        )
    }

    pub async fn open_project(&self, id: &str) -> Result<Value, EngineError> {
        // Serialize only routing changes, not independent analysis calls.
        let _allocation = self
            .allocation
            .try_lock()
            .map_err(|_| EngineError::Rejected("Project routing is busy".into()))?;
        let existing = self.routes.lock().await.assignments.get(id).copied();
        if let Some(index) = existing {
            let state = self.workers[index]
                .state
                .try_lock()
                .map_err(|_| EngineError::Rejected("Project is busy".into()))?;
            if let Slot::Active(project) = &*state {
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
            if *state != Slot::Idle {
                continue;
            }
            let Ok(records) = Self::inventory(worker, &mut state, "").await else {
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
                .await?;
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
                EngineError::Rejected("Project is not open; call open_project first".into())
            })
    }

    pub(crate) async fn lease(&self, id: &str) -> Result<ProjectLease<'_>, EngineError> {
        let index = self.assigned_worker(id).await?;
        let worker = &self.workers[index];
        let state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::Rejected("Project is busy; no request queued".into()))?;
        let Slot::Active(project) = &*state else {
            return Err(EngineError::Rejected(
                "Project worker outcome is uncertain; recover explicitly".into(),
            ));
        };
        if project.id()? != id {
            return Err(EngineError::Rejected("Project assignment changed".into()));
        }
        let project = project.clone();
        Ok(ProjectLease {
            engine: &worker.engine,
            state,
            project,
            routes: &self.routes,
            index,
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
            .ok_or_else(|| EngineError::Rejected("Unknown project_id".into()))?;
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

    pub async fn close_project(&self, id: &str) -> Result<Value, EngineError> {
        let _allocation = self
            .allocation
            .try_lock()
            .map_err(|_| EngineError::Rejected("Project routing is busy".into()))?;
        let existing = self.routes.lock().await.assignments.get(id).copied();
        let Some(index) = existing else {
            return Ok(json!({"project_id":id,"released":false,"reason":"not_active"}));
        };
        let worker = &self.workers[index];
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::Rejected("Project is busy".into()))?;
        if !matches!(&*state, Slot::Active(project) if project.id().is_ok_and(|value| value == id))
        {
            return Err(EngineError::Rejected(
                "Project worker outcome is uncertain; recover explicitly".into(),
            ));
        }
        *state = Slot::Uncertain;
        let body = Arguments::new();
        let response = worker
            .engine
            .request(
                Method::POST,
                "/close_project",
                &BTreeMap::new(),
                Some(&body),
                MANAGEMENT_TIMEOUT,
            )
            .await?;
        if response.get("success") != Some(&Value::Bool(true)) {
            return Err(EngineError::OutcomeUnknown);
        }
        *state = Slot::Idle;
        self.routes.lock().await.assignments.remove(id);
        Ok(json!({"project_id":id,"released":true,"closed":true}))
    }
}
