//! Durable registry and serialized per-project sessions. No replay of mutations.
use crate::{
    config::{Project, Rejected, Settings, validate_id},
    engine::{Engine, health, resolve_folder},
};
use anyhow::{Context, Result, ensure};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData, MetaObject,
    Tool,
};
use rmcp::service::ServiceError;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

pub(crate) const INTERNAL_OUTCOME_KEY: &str = "briareus.serena.outcome";
pub(crate) const INTERNAL_STAGE_KEY: &str = "briareus.serena.stage";
pub(crate) const INTERNAL_CATEGORY_KEY: &str = "briareus.serena.category";

fn internal_error_result(
    message: impl Into<String>,
    outcome: &'static str,
    stage: &'static str,
    category: &'static str,
) -> CallToolResult {
    let mut reply = CallToolResult::error(vec![ContentBlock::text(message)]);
    let mut meta = MetaObject::new();
    meta.0
        .insert(INTERNAL_OUTCOME_KEY.into(), serde_json::json!(outcome));
    meta.0
        .insert(INTERNAL_STAGE_KEY.into(), serde_json::json!(stage));
    meta.0
        .insert(INTERNAL_CATEGORY_KEY.into(), serde_json::json!(category));
    reply.meta = Some(meta);
    reply
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    #[serde(default = "default_sweep", alias = "SERENA_REAP_INTERVAL_SECONDS")]
    reap_interval_seconds: u64,
    #[serde(default)]
    projects: Vec<Project>,
}
fn default_sweep() -> u64 {
    15
}

#[derive(Serialize)]
pub struct Status {
    project: Project,
    state: &'static str,
    active_calls: usize,
    idle_seconds: f64,
}
struct Session {
    engine: Mutex<Option<Engine>>,
    folder: std::path::PathBuf,
    running: std::sync::atomic::AtomicBool,
    active: AtomicUsize,
    last_used: std::sync::Mutex<Instant>,
}
impl Session {
    fn idle(&self) -> std::time::Duration {
        self.last_used.lock().unwrap().elapsed()
    }
    fn count(&self) -> usize {
        self.active.load(Ordering::Acquire)
    }
}
struct Lease(Arc<Session>);
impl Drop for Lease {
    fn drop(&mut self) {
        *self.0.last_used.lock().unwrap() = Instant::now();
        self.0.active.fetch_sub(1, Ordering::AcqRel);
    }
}
struct State {
    projects: BTreeMap<String, Project>,
    sessions: HashMap<String, Arc<Session>>,
    closed: bool,
}
pub struct Manager {
    pub settings: Settings,
    state: Mutex<State>,
    catalog: Mutex<Option<(String, Vec<Tool>)>>,
    shutdown: CancellationToken,
}
fn read_registry(path: &Path) -> Result<Registry> {
    let registry: Registry = match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data).context("invalid Serena registry")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Registry {
            reap_interval_seconds: default_sweep(),
            projects: Vec::new(),
        },
        Err(e) => return Err(e.into()),
    };
    ensure!(
        (1..=3600).contains(&registry.reap_interval_seconds),
        "invalid registry sweep interval"
    );
    Ok(registry)
}

fn load_projects(settings: &Settings) -> Result<BTreeMap<String, Project>> {
    let registry = read_registry(&settings.state.join("projects.json"))?;
    let mut projects = BTreeMap::new();
    for p in registry
        .projects
        .into_iter()
        .chain(settings.projects.iter().cloned())
    {
        validate_id(&p.project_id)?;
        ensure!(!p.folder.as_os_str().is_empty(), "empty project folder");
        projects.insert(p.project_id.clone(), p);
    }
    Ok(projects)
}

fn write_registry(temp: &Path, path: &Path, registry: &Registry) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(temp)?;
    file.write_all(&serde_json::to_vec_pretty(registry)?)?;
    file.sync_all()?;
    fs::rename(temp, path)?;
    Ok(())
}

fn session_usable(session: &Session, instance: Option<&str>) -> bool {
    session.running.load(Ordering::Acquire)
        && session.engine.try_lock().is_ok_and(|engine| {
            engine
                .as_ref()
                .is_some_and(|engine| engine.usable() && instance == Some(engine.instance()))
        })
}

fn describe_session(
    session: Option<&Arc<Session>>,
    active: usize,
    instance: Option<&str>,
) -> &'static str {
    if active > 0 {
        "busy"
    } else if session.is_some_and(|s| session_usable(s, instance)) {
        "running"
    } else {
        "stopped"
    }
}

fn new_session(folder: PathBuf) -> Arc<Session> {
    Arc::new(Session {
        engine: Mutex::new(None),
        folder,
        running: std::sync::atomic::AtomicBool::new(false),
        active: AtomicUsize::new(0),
        last_used: std::sync::Mutex::new(Instant::now()),
    })
}

fn new_state(projects: BTreeMap<String, Project>) -> Mutex<State> {
    Mutex::new(State {
        projects,
        sessions: HashMap::new(),
        closed: false,
    })
}

impl Manager {
    pub fn new(mut settings: Settings) -> Result<Self> {
        settings.workspace = settings.workspace.canonicalize()?;
        fs::create_dir_all(&settings.state)?;
        settings.state = settings.state.canonicalize()?;
        let projects = load_projects(&settings)?;
        Ok(Self {
            settings,
            state: new_state(projects),
            catalog: Mutex::new(None),
            shutdown: CancellationToken::new(),
        })
    }

    fn save(&self, projects: &BTreeMap<String, Project>) -> Result<()> {
        let path = self.settings.state.join("projects.json");
        let temp = self
            .settings
            .state
            .join(format!(".projects-{}.tmp", uuid::Uuid::new_v4()));
        let registry = Registry {
            reap_interval_seconds: default_sweep(),
            projects: projects.values().cloned().collect(),
        };
        let result = write_registry(&temp, &path, &registry);
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    fn status(state: &State, p: &Project, instance: Option<&str>) -> Status {
        let session = state.sessions.get(&p.project_id);
        let active = session.map_or(0, |s| s.count());
        Status {
            project: p.clone(),
            state: describe_session(session, active, instance),
            active_calls: active,
            idle_seconds: session.map_or(0.0, |s| s.idle().as_secs_f64()),
        }
    }

    fn validate_unique_folder(&self, state: &State, project: &Project) -> Result<()> {
        for other in state
            .projects
            .values()
            .filter(|p| p.project_id != project.project_id)
        {
            let folder = resolve_folder(&self.settings.workspace, &other.folder).ok();
            ensure!(
                folder.as_ref() != Some(&project.folder),
                Rejected("This Server folder is already registered under another project")
            );
        }
        Ok(())
    }

    pub async fn register(&self, mut project: Project) -> Result<Status> {
        validate_id(&project.project_id)?;
        project.folder = resolve_folder(&self.settings.workspace, &project.folder)?;
        let instance = health(&self.settings).await.ok();
        let mut state = self.state.lock().await;
        ensure!(!state.closed, Rejected("Serena is shutting down"));
        self.validate_unique_folder(&state, &project)?;
        ensure!(
            !state.sessions.contains_key(&project.project_id)
                || state.projects.get(&project.project_id) == Some(&project),
            Rejected("Close the project's process before changing its folder")
        );
        let mut next = state.projects.clone();
        next.insert(project.project_id.clone(), project.clone());
        self.save(&next)?;
        state.projects = next;
        Ok(Self::status(&state, &project, instance.as_deref()))
    }
    pub async fn list(&self) -> Vec<Status> {
        let instance = health(&self.settings).await.ok();
        let state = self.state.lock().await;
        state
            .projects
            .values()
            .map(|p| Self::status(&state, p, instance.as_deref()))
            .collect()
    }
    async fn stop_locked(state: &mut State, id: &str) -> Result<()> {
        if let Some(session) = state.sessions.get(id) {
            ensure!(
                session.count() == 0,
                Rejected("Project has active operations; it cannot be stopped")
            );
            {
                let mut slot = session.engine.lock().await;
                if let Some(engine) = slot.as_mut() {
                    engine.stop().await?;
                }
                *slot = None;
                session.running.store(false, Ordering::Release);
            }
            state.sessions.remove(id);
        }
        Ok(())
    }
    pub async fn stop(self: &Arc<Self>, id: &str, unregister: bool) -> Result<()> {
        let manager = self.clone();
        let id = id.to_owned();
        tokio::spawn(async move { manager.stop_owned(&id, unregister).await }).await?
    }
    async fn stop_owned(&self, id: &str, unregister: bool) -> Result<()> {
        validate_id(id)?;
        let mut state = self.state.lock().await;
        Self::stop_locked(&mut state, id).await?;
        if unregister {
            let mut next = state.projects.clone();
            next.remove(id);
            self.save(&next)?;
            state.projects = next;
        }
        Ok(())
    }
    async fn refresh_catalog(&self) -> Result<(String, Vec<Tool>)> {
        let mut engine = self.start_engine(None).await?;
        let result = tokio::select! {
            _ = self.shutdown.cancelled() => { engine.stop().await?; anyhow::bail!(Rejected("Serena is shutting down")); },
            result = tokio::time::timeout(Duration::from_secs(60), engine.client().list_all_tools()) => result,
        };
        let instance = engine.instance().to_owned();
        engine.stop().await?;
        Ok((instance, result??))
    }

    pub async fn catalog(&self) -> Result<Vec<Tool>> {
        let mut cache = self.catalog.lock().await;
        let instance = health(&self.settings).await?;
        if let Some((cached, tools)) = cache.as_ref()
            && cached == &instance
        {
            return Ok(tools.clone());
        }
        let (instance, tools) = self.refresh_catalog().await?;
        *cache = Some((instance, tools.clone()));
        Ok(tools)
    }

    fn project_for_lease(&self, state: &State, id: &str) -> Result<Project> {
        let mut project = state
            .projects
            .get(id)
            .ok_or(Rejected(
                "Register the Server project folder before calling Serena tools",
            ))?
            .clone();
        project.folder = resolve_folder(&self.settings.workspace, &project.folder)?;
        self.validate_unique_folder(state, &project)?;
        Ok(project)
    }

    async fn ensure_process_capacity(&self, state: &mut State) -> Result<()> {
        let limit = self.settings.max_processes;
        if limit == 0 || state.sessions.len() < limit {
            return Ok(());
        }
        let victim = state
            .sessions
            .iter()
            .filter(|(_, s)| s.count() == 0)
            .max_by_key(|(_, s)| s.idle())
            .map(|(key, _)| key.clone())
            .ok_or(Rejected(
                "Serena project process limit reached; all processes are busy",
            ))?;
        Self::stop_locked(state, &victim).await
    }

    async fn lease(&self, id: &str) -> Result<Lease> {
        validate_id(id)?;
        let mut state = self.state.lock().await;
        ensure!(!state.closed, Rejected("Serena is shutting down"));
        let project = self.project_for_lease(&state, id)?;
        if !state.sessions.contains_key(id) {
            self.ensure_process_capacity(&mut state).await?;
            state
                .sessions
                .insert(id.to_owned(), new_session(project.folder.clone()));
        }
        let session = state.sessions[id].clone();
        ensure!(
            session.folder == project.folder,
            Rejected("Project folder changed; stop and register it again")
        );
        session.active.fetch_add(1, Ordering::AcqRel);
        Ok(Lease(session))
    }

    async fn start_engine(&self, project: Option<&Project>) -> Result<Engine> {
        tokio::select! {
            _ = self.shutdown.cancelled() => anyhow::bail!(Rejected("Serena is shutting down")),
            result = Engine::start(&self.settings, project) => result,
        }
    }

    async fn prepare_engine(
        &self,
        session: &Session,
        slot: &mut Option<Engine>,
        id: String,
    ) -> Result<()> {
        ensure!(
            !self.shutdown.is_cancelled(),
            Rejected("Serena is shutting down")
        );
        let instance = health(&self.settings).await?;
        self.retire_stale_engine(session, slot, &instance).await?;
        if slot.is_none() {
            let project = Project {
                project_id: id,
                folder: session.folder.clone(),
            };
            *slot = Some(self.start_engine(Some(&project)).await?);
            session.running.store(true, Ordering::Release);
        }
        Ok(())
    }

    async fn retire_stale_engine(
        &self,
        session: &Session,
        slot: &mut Option<Engine>,
        instance: &str,
    ) -> Result<()> {
        if let Some(engine) = slot.as_mut()
            && (!engine.usable() || engine.instance() != instance)
        {
            engine.stop().await?;
            *slot = None;
            session.running.store(false, Ordering::Release);
        }
        Ok(())
    }

    async fn call_owned(
        &self,
        id: String,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult> {
        let lease = self.lease(&id).await?;
        let mut slot = lease.0.engine.lock().await;
        self.prepare_engine(&lease.0, &mut slot, id).await?;
        let engine = slot.as_mut().unwrap();
        let response = tokio::select! {
            _ = self.shutdown.cancelled() => None,
            result = tokio::time::timeout(Duration::from_secs(300), engine.client().call_tool_once(request)) => Some(result),
        };
        match response {
            Some(Ok(Ok(CallToolResponse::Complete(result)))) => Ok(result),
            Some(Ok(Err(ServiceError::McpError(error)))) => Ok(protocol_error_result(error)),
            _ => Ok(interrupted_operation_result(&lease.0, &mut slot).await),
        }
    }

    pub async fn call(
        self: &Arc<Self>,
        id: String,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult> {
        // A caller disconnect must not cause an edit to be replayed or its child
        // to be evicted while the operation may still be executing.
        let manager = self.clone();
        tokio::spawn(async move { manager.call_owned(id, request).await }).await?
    }
    pub fn begin_shutdown(&self) {
        self.shutdown.cancel();
    }
    pub async fn reap(&self) {
        let mut state = self.state.lock().await;
        let idle: Vec<_> = state
            .sessions
            .iter()
            .filter(|(_, s)| s.count() == 0 && s.idle() >= self.settings.idle)
            .map(|(k, _)| k.clone())
            .collect();
        for id in idle {
            if Self::stop_locked(&mut state, &id).await.is_err() {
                eprintln!("Serena idle process cleanup failed");
            }
        }
    }
    pub async fn close(&self) {
        self.begin_shutdown();
        let mut state = self.state.lock().await;
        state.closed = true;
        let sessions = std::mem::take(&mut state.sessions);
        drop(state);
        let mut cleanup = tokio::task::JoinSet::new();
        for (_, session) in sessions {
            cleanup.spawn(async move {
                let mut slot = session.engine.lock().await;
                if let Some(engine) = slot.as_mut()
                    && engine.stop().await.is_err()
                {
                    eprintln!("Serena child cleanup failed");
                }
            });
        }
        while cleanup.join_next().await.is_some() {}
    }
}

fn protocol_error_result(error: ErrorData) -> CallToolResult {
    // A protocol error is a definite upstream rejection, not a lost transport.
    let (outcome, category) = if matches!(error.code.0, -32600 | -32602) {
        ("caller_rejected", "caller_rejected")
    } else {
        ("runtime_error", "protocol_error")
    };
    internal_error_result(error.message.into_owned(), outcome, "protocol", category)
}

async fn interrupted_operation_result(
    session: &Session,
    slot: &mut Option<Engine>,
) -> CallToolResult {
    session.running.store(false, Ordering::Release);
    let cleanup = slot.as_mut().unwrap().stop().await;
    let (message, category) = if cleanup.is_ok() {
        *slot = None;
        (
            "Serena operation interrupted; outcome may be unknown; no retry was attempted",
            "operation_interrupted",
        )
    } else {
        (
            "Serena operation interrupted and child cleanup failed; outcome may be unknown; no retry was attempted",
            "child_cleanup_failed",
        )
    };
    internal_error_result(message, "transport_error", "operation", category)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registry_preserves_persisted_contract() {
        for field in ["reap_interval_seconds", "SERENA_REAP_INTERVAL_SECONDS"] {
            let input = serde_json::json!({field:25,"projects":[{"project_id":"alpha","folder":"projects/alpha"}]});
            let record: Registry = serde_json::from_value(input).unwrap();
            assert_eq!(record.reap_interval_seconds, 25);
            assert_eq!(record.projects[0].project_id, "alpha");
            let restored: Registry =
                serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
            assert_eq!(restored.projects, record.projects);
        }
        assert!(serde_json::from_str::<Registry>(r#"{"unknown":15,"projects":[]}"#).is_err());
    }
    fn registry_fixture(root: &Path) -> Manager {
        let workspace = root.join("workspace");
        let state = root.join("state");
        fs::create_dir_all(workspace.join("alpha")).unwrap();
        Manager::new(Settings {
            workspace,
            state,
            max_processes: 0,
            idle: Duration::from_secs(30),
            sweep: Duration::from_secs(1),
            projects: Vec::new(),
        })
        .unwrap()
    }

    #[tokio::test]
    async fn failed_registry_write_does_not_publish_new_project() {
        let root = tempfile::tempdir().unwrap();
        let manager = registry_fixture(root.path());
        fs::create_dir(root.path().join("state/projects.json")).unwrap();
        let project = Project {
            project_id: "alpha".into(),
            folder: "alpha".into(),
        };
        assert!(manager.register(project).await.is_err());
        assert!(manager.list().await.is_empty());
    }
}
