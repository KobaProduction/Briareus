//! Private views use the same domain operations as MCP, without an MCP transport.
use crate::mcp::Ghidra;
use crate::{catalog::LocalTool, engine::EngineError};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Map, Value};

impl Ghidra {
    pub fn administration_router(
        &self,
        config: &briareus_hand_core::DiscoveryConfig,
    ) -> anyhow::Result<Router> {
        let cache = self.projects.view_cache(config)?;
        cache.sweep();
        self.projects.attach_view_cache(cache.clone());
        Ok(self
            .owner_reads()
            .merge(self.project_statistics_router(cache.clone()))
            .merge(self.project_index_router(cache.clone()))
            .merge(self.editor_reads_router(cache))
            .merge(self.commands_router()))
    }

    fn owner_reads(&self) -> Router {
        Router::new()
            .route("/internal/ghidra/v1/project-session", post(session))
            .route("/internal/ghidra/v1/project-jobs", post(jobs))
            .route("/internal/ghidra/v1/job-capacity", get(capacity))
            .route("/internal/ghidra/v1/worker-heap", get(heap))
            .with_state(self.clone())
    }
}

type Reply = Result<Json<Value>, StatusCode>;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Session {
    project_id: String,
}

async fn session(State(hand): State<Ghidra>, Json(q): Json<Session>) -> Reply {
    hand.projects
        .session_info(&q.project_id)
        .await
        .map(Json)
        .map_err(|_| StatusCode::NOT_FOUND)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    project_id: String,
    offset: usize,
    limit: usize,
    compact: bool,
}

async fn jobs(State(hand): State<Ghidra>, Json(q): Json<Page>) -> Reply {
    if !q.compact || !(1..=100).contains(&q.limit) || q.project_id.is_empty() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let store = hand.jobs.as_ref().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let repo = hand.projects.repository_identity(&q.project_id).await;
    store
        .list_view(&q.project_id, (q.offset, q.limit), true, repo.as_deref())
        .map(Json)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn capacity(State(hand): State<Ghidra>) -> Reply {
    hand.jobs
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?
        .capacity_settings()
        .map(Json)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Worker {
    worker_index: usize,
}
async fn heap(State(hand): State<Ghidra>, Query(q): Query<Worker>) -> Reply {
    let supervisor = hand
        .supervisor
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    hand.projects
        .worker_heap_settings(supervisor, q.worker_index)
        .await
        .map(Json)
        .map_err(|_| StatusCode::BAD_REQUEST)
}

// A fixed administrative allowlist. Requests never enter the MCP transport or
// agent queue; domain operations retain their existing lease and job fences.
impl Ghidra {
    fn commands_router(&self) -> Router {
        Router::new()
            .route("/internal/ghidra/v1/commands/{action}", post(command))
            .route(
                "/internal/ghidra/v1/native-commands/{action}",
                post(native_command),
            )
            .with_state(self.clone())
    }
}

const ADMIN_ACTIONS: &[(&str, LocalTool)] = &[
    ("create-project", LocalTool::CreateProject),
    ("open-project", LocalTool::OpenProject),
    ("close-project", LocalTool::CloseProject),
    ("delete-project", LocalTool::DeleteProject),
    ("rename-project", LocalTool::RenameProject),
    ("release-session", LocalTool::ReleaseSession),
    ("set-worker-enabled", LocalTool::SetWorkerEnabled),
    ("clear-worker-queue", LocalTool::ClearWorkerQueue),
    ("hard-stop-worker", LocalTool::StopWorker),
    ("start-worker", LocalTool::StartWorker),
    ("recover-worker", LocalTool::RecoverWorker),
    ("set-worker-heap", LocalTool::SetHeap),
    ("set-job-capacity", LocalTool::SetJobCapacity),
    ("cancel-job", LocalTool::JobCancel),
    ("start-project-analysis", LocalTool::StartProjectAnalysisJob),
    ("session-settings", LocalTool::SessionSettings),
    ("set-idle-timeout", LocalTool::SetIdleTimeout),
];

fn command_kind(action: &str) -> Option<LocalTool> {
    ADMIN_ACTIONS
        .iter()
        .find(|(name, _)| *name == action)
        .map(|(_, kind)| *kind)
}

async fn command(
    State(hand): State<Ghidra>,
    Path(action): Path<String>,
    Json(args): Json<Map<String, Value>>,
) -> Reply {
    let kind = command_kind(&action).ok_or(StatusCode::NOT_FOUND)?;
    let catalog = hand.catalog.snapshot().await;
    hand.require_project_available(&crate::catalog::Target::Local(kind), &args)
        .map_err(crate::projects::policy::status)?;
    let value = hand
        .local(kind, args, &catalog)
        .await
        .map_err(command_status)?;
    hand.notify_project_change(&crate::catalog::Target::Local(kind));
    Ok(Json(value))
}

fn command_status(error: EngineError) -> StatusCode {
    match error {
        ref err
            if matches!(
                crate::mcp::failure_category(err),
                "read_only" | "save_failed"
            ) =>
        {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        EngineError::Rejected(_) => StatusCode::CONFLICT,
        other => crate::projects::policy::status(other),
    }
}

// Native editor mutations are selected by a fixed list, not an arbitrary
// descriptor or MCP request. The domain path enforces the same session lease,
// journal fencing, generation and file checks used for agent mutations.
fn editor_mutation(action: &str) -> bool {
    matches!(
        action,
        "open_program"
            | "save_program"
            | "create_label"
            | "set_comment"
            | "rename_function"
            | "set_function_prototype"
            | "set_variable_type"
            | "rename_variables"
            | "annotate_function"
    )
}

async fn native_command(
    State(hand): State<Ghidra>,
    Path(action): Path<String>,
    Json(args): Json<Map<String, Value>>,
) -> Reply {
    validate_command(&action, &args)?;
    hand.invoke(&action, args)
        .await
        .map(Json)
        .map_err(|error| match error {
            EngineError::Rejected(_)
                if !matches!(action.as_str(), "save_program" | "open_program") =>
            {
                StatusCode::CONFLICT
            }
            other => command_status(other),
        })
}

fn validate_command(action: &str, args: &Map<String, Value>) -> Result<(), StatusCode> {
    if !editor_mutation(action) {
        return Err(StatusCode::NOT_FOUND);
    }
    if action == "open_program"
        && args
            .get("session_generation")
            .and_then(Value::as_str)
            .is_none_or(|generation| generation.trim().is_empty())
    {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    Ok(())
}
