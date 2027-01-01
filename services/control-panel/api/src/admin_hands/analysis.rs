//! Ghidra project, worker and coverage administration.
use super::{PublishedMutation, array, change, ghidra_reads, valid_id};
use crate::admin::{AdminState, ApiError};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn routes() -> Router<AdminState> {
    project_routes().merge(worker_routes())
}
fn project_routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/analysis", get(analysis))
        .route("/admin/api/analysis/projects", post(create_project))
        .route(
            "/admin/api/analysis/projects/{id}",
            get(project).delete(delete_project),
        )
        .route("/admin/api/analysis/projects/{id}/open", post(open_project))
        .route(
            "/admin/api/analysis/projects/{id}/release",
            post(release_project),
        )
}
fn worker_routes() -> Router<AdminState> {
    let jobs = get(project_jobs).post(super::analysis_jobs::start);
    Router::new()
        .route("/admin/api/analysis/projects/{id}/jobs", jobs)
        .route("/admin/api/analysis/jobs/{id}/cancel", post(cancel_job))
        .route(
            "/admin/api/analysis/jobs/capacity",
            get(job_capacity).put(set_job_capacity),
        )
        .route("/admin/api/analysis/workers", get(workers))
        .route(
            "/admin/api/analysis/workers/{index}",
            get(worker).put(set_worker),
        )
        .route(
            "/admin/api/analysis/workers/{index}/heap",
            get(heap).put(set_heap),
        )
        .merge(worker_action_routes())
}

fn worker_action_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/analysis/workers/{index}/hard-stop",
            post(hard_stop),
        )
        .route(
            "/admin/api/analysis/workers/{index}/start",
            post(start_worker),
        )
        .route(
            "/admin/api/analysis/workers/{index}/clear-queue",
            post(clear_queue),
        )
}

#[derive(Deserialize, Default)]
struct OverviewRefresh {
    #[serde(default)]
    refresh: bool,
}

async fn analysis(
    State(s): State<AdminState>,
    Query(query): Query<OverviewRefresh>,
) -> Result<Json<Value>, ApiError> {
    // The Hand owns the catalog and coalesces scans. Read it directly even
    // when the dashboard has no snapshot yet (for example after startup).
    let overview = ghidra_reads::overview(&s, query.refresh).await?;
    if query.refresh {
        // Only the reconciler can complete an overview claim. Writing here
        // would hide this change from subscribers in other tabs.
        crate::runtime_reconciliation::OVERVIEW_CHANGED.notify_one();
    }
    Ok(Json(
        json!({"overview":overview,"meta":{"status":"ready","stale":false}}),
    ))
}
fn root() -> String {
    "/".into()
}
#[derive(Deserialize)]
struct Folder {
    #[serde(default = "root")]
    folder: String,
}
async fn project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(q): Query<Folder>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    Ok(Json(ghidra_reads::project(&s, &id, &q.folder).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateProject {
    name: String,
    #[serde(default)]
    parent_dir: String,
}
async fn create_project(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<CreateProject>,
) -> Result<Json<Value>, ApiError> {
    if p.name.is_empty() || p.name.chars().count() > 255 {
        return Err(ApiError::validation("invalid project name"));
    }
    change(
        &s,
        "ghidra",
        "create_project",
        json!({"name":p.name,"parent_dir":p.parent_dir}),
        PublishedMutation::new("management.events", "analysis.project.created"),
    )
    .await
}
async fn open_project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "ghidra",
        "open_project",
        json!({"project_id":id}),
        PublishedMutation::new("management.events", "analysis.project.opened"),
    )
    .await
}
mod guarded;
use guarded::{delete_project, release_project};
async fn job_capacity(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(ghidra_reads::capacity(&s).await?))
}
#[derive(Deserialize)]
struct JobCapacityInput {
    retained_record_limit: Option<usize>,
    identity_limit: usize,
    retained_output_budget_limit_bytes: usize,
}
async fn set_job_capacity(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<JobCapacityInput>,
) -> Result<Json<Value>, ApiError> {
    if p.retained_record_limit == Some(0)
        || !(1..=16384).contains(&p.identity_limit)
        || !(32 * 1024 * 1024..=1024_usize * 1024 * 1024 * 1024)
            .contains(&p.retained_output_budget_limit_bytes)
    {
        return Err(ApiError::validation("invalid job capacity"));
    }
    change(
        &s,
        "ghidra",
        "set_job_capacity",
        json!({
        "retained_record_limit":p.retained_record_limit,
        "identity_limit":p.identity_limit,
        "retained_output_budget_limit_bytes":p.retained_output_budget_limit_bytes}),
        PublishedMutation::new("management.events", "analysis.jobs.capacity_updated"),
    )
    .await
}

async fn workers(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let v = super::project_policy::assignments(&s).await?;
    let workers = array(&v, "workers")?;
    Ok(Json(
        json!({"count":workers.as_array().unwrap().len(),"workers":workers}),
    ))
}
async fn worker_state(s: &AdminState, index: u32) -> Result<Value, ApiError> {
    let v = super::project_policy::assignments(s).await?;
    v["workers"]
        .as_array()
        .and_then(|v| {
            v.iter()
                .find(|w| w["worker_index"].as_u64() == Some(u64::from(index)))
        })
        .cloned()
        .ok_or_else(|| ApiError::not_found("worker not found"))
}
async fn worker(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(worker_state(&s, index).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enabled {
    enabled: bool,
}
async fn set_worker(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
    crate::admin::Input(p): crate::admin::Input<Enabled>,
) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "ghidra",
        "set_worker_enabled",
        json!({"worker_index":index,"enabled":p.enabled,"close_project":!p.enabled}),
        PublishedMutation::new("management.events", "analysis.worker.routing_changed"),
    )
    .await
}
async fn heap(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(ghidra_reads::heap(&s, index).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Heap {
    max_heap_mb: u32,
}
async fn set_heap(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
    crate::admin::Input(p): crate::admin::Input<Heap>,
) -> Result<Json<Value>, ApiError> {
    if !(128..=32768).contains(&p.max_heap_mb) {
        return Err(ApiError::validation("invalid heap size"));
    }
    change(
        &s,
        "ghidra",
        "set_worker_max_heap_mb",
        json!({"worker_index":index,"max_heap_mb":p.max_heap_mb}),
        PublishedMutation::new("management.events", "analysis.worker.heap_updated"),
    )
    .await
}
async fn hard_stop(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "ghidra",
        "hard_stop_worker",
        json!({"worker_index":index}),
        PublishedMutation::new("management.events", "analysis.worker.hard_stopped"),
    )
    .await
}
async fn start_worker(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "ghidra",
        "start_worker",
        json!({"worker_index":index}),
        PublishedMutation::new("management.events", "analysis.worker.started"),
    )
    .await
}
async fn worker_operation(
    s: &AdminState,
    index: u32,
    op: &str,
    tool: &str,
    args: Value,
) -> Result<Json<Value>, ApiError> {
    let result = ghidra_reads::command(s, tool, args).await?;
    let worker = worker_state(s, index).await?;
    let response = json!({"operation":op,"result":result,"worker":worker});
    s.publish(
        "management.events",
        &format!("analysis.worker.{op}"),
        response.clone(),
    )
    .await;
    Ok(Json(response))
}
async fn clear_queue(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    worker_operation(
        &s,
        index,
        "clear_queue",
        "clear_worker_queue",
        json!({"worker_index":index}),
    )
    .await
}
#[derive(Deserialize)]
struct JobPage {
    #[serde(default)]
    offset: usize,
}

async fn project_jobs(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(page): Query<JobPage>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    let args = json!({"project_id":id,"limit":100,"offset":page.offset,"compact":true});
    let result = ghidra_reads::jobs(&s, args).await?;
    if result["project_id"] != id
        || !result["jobs"].is_array()
        || !result["journal_healthy"].is_boolean()
    {
        return Err(ApiError::provider());
    }
    Ok(Json(result))
}

async fn cancel_job(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = uuid::Uuid::parse_str(&id)
        .map_err(|_| ApiError::bad("invalid job_id"))?
        .to_string();
    let args = json!({"job_id":id});
    let result = ghidra_reads::command(&s, "job_cancel", args).await?;
    validate_cancel(&id, &result)?;
    s.publish(
        "management.events",
        "analysis.jobs.changed",
        json!({"job_id":id}),
    )
    .await;
    Ok(Json(
        json!({"job_id":id,"state":result["state"],"cancel_requested":result["cancel_requested"]}),
    ))
}

fn validate_cancel(id: &str, result: &Value) -> Result<(), ApiError> {
    if result["job_id"] != id
        || !result["state"].is_string()
        || !result["cancel_requested"].is_boolean()
    {
        return Err(ApiError::provider());
    }
    Ok(())
}
