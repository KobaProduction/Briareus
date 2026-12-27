//! Analysis-G project, worker and coverage administration.
use super::{PublishedMutation, array, change, object, valid_id};
use crate::{
    admin::{AdminState, ApiError},
    snapshots::{self, CoverageParameters, OVERVIEW},
};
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
        .route("/admin/api/analysis/projects/{id}/coverage", get(coverage))
}
fn worker_routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/analysis/projects/{id}/jobs", get(project_jobs))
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
        .route(
            "/admin/api/analysis/workers/{index}/recover",
            post(recover_worker),
        )
}

async fn analysis(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let (overview, meta) = s.snapshots.view(OVERVIEW).await?;
    Ok(Json(json!({"overview":overview,"meta":meta})))
}
fn root() -> String {
    "/".into()
}
#[derive(Deserialize)]
struct Folder {
    #[serde(default = "root")]
    folder: String,
}
fn project_programs(value: Value) -> Result<Value, ApiError> {
    if value.is_array() {
        return Ok(value);
    }
    value
        .get("programs")
        .or_else(|| value.get("open_programs"))
        .filter(|value| value.is_array())
        .cloned()
        .ok_or_else(ApiError::provider)
}

async fn active_project_contents(
    s: &AdminState,
    id: &str,
    folder: &str,
) -> (Value, Value, Vec<&'static str>) {
    // Native operations on a single project worker are dispatched sequentially.
    let (files, file_warning) = read_project_files(s, id, folder).await;
    let (programs, program_warning) = read_active_programs(s, id).await;
    let warnings = [file_warning, program_warning]
        .into_iter()
        .flatten()
        .collect();
    (files, programs, warnings)
}

async fn read_project_files(
    s: &AdminState,
    id: &str,
    folder: &str,
) -> (Value, Option<&'static str>) {
    let result = s
        .hands
        .call(
            "analysis-g",
            "project_read",
            json!({"operation":"list_project_files","project_id":id,"folder":folder}),
        )
        .await;
    match result.ok().and_then(|v| object(v).ok()) {
        Some(value) => (value, None),
        None => (
            json!({"files":[],"folders":[]}),
            Some("project_files_unavailable"),
        ),
    }
}

async fn read_active_programs(s: &AdminState, id: &str) -> (Value, Option<&'static str>) {
    let result = s
        .hands
        .call(
            "analysis-g",
            "program_read",
            json!({"operation":"list_active_programs","project_id":id}),
        )
        .await;
    match result.ok().and_then(|v| project_programs(v).ok()) {
        Some(value) => (value, None),
        None => (json!([]), Some("programs_unavailable")),
    }
}

async fn project_session(s: &AdminState, id: &str) -> Result<Value, ApiError> {
    object(
        s.hands
            .call(
                "analysis-g",
                "project_read",
                json!({"operation":"project_session_info","project_id":id}),
            )
            .await?,
    )
}

async fn project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(q): Query<Folder>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    let session = project_session(&s, &id).await?;
    let (files, programs, warnings) = if session["session"] == "active" {
        active_project_contents(&s, &id, &q.folder).await
    } else {
        (json!({}), json!([]), Vec::new())
    };
    Ok(Json(
        json!({"session":session,"files":files,"programs":programs,"folder":q.folder,"warnings":warnings}),
    ))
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
        "analysis-g",
        "project_create",
        json!({"operation":"create_project","name":p.name,"parent_dir":p.parent_dir}),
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
        "analysis-g",
        "project_session",
        json!({"operation":"open_project","project_id":id}),
        PublishedMutation::new("management.events", "analysis.project.opened"),
    )
    .await
}
async fn release_project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "analysis-g",
        "project_session",
        json!({"operation":"release_project_session","project_id":id,"close_project":true}),
        PublishedMutation::new("management.events", "analysis.project.released"),
    )
    .await
}
async fn delete_project(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "analysis-g",
        "project_delete",
        json!({"operation":"delete_project","project_id":id}),
        PublishedMutation::new("management.events", "analysis.project.deleted"),
    )
    .await
}
async fn job_capacity(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(object(
        s.hands
            .call(
                "analysis-g",
                "job_query",
                json!({"operation":"job_capacity_settings"}),
            )
            .await?,
    )?))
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
        "analysis-g",
        "job_control",
        json!({"operation":"set_job_capacity",
        "retained_record_limit":p.retained_record_limit,
        "identity_limit":p.identity_limit,
        "retained_output_budget_limit_bytes":p.retained_output_budget_limit_bytes}),
        PublishedMutation::new("management.events", "analysis.jobs.capacity_updated"),
    )
    .await
}

async fn workers(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let v = snapshots::overview(&s.hands).await?;
    let workers = array(&v, "workers")?;
    Ok(Json(
        json!({"count":workers.as_array().unwrap().len(),"workers":workers}),
    ))
}
async fn worker_state(s: &AdminState, index: u32) -> Result<Value, ApiError> {
    let v = snapshots::overview(&s.hands).await?;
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
        "analysis-g",
        "worker_control",
        json!({"operation":"set_worker_enabled","worker_index":index,"enabled":p.enabled,"close_project":!p.enabled}),
        PublishedMutation::new("management.events", "analysis.worker.routing_changed"),
    )
    .await
}
async fn heap(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(object(
        s.hands
            .call(
                "analysis-g",
                "worker_read",
                json!({"operation":"worker_heap_settings","worker_index":index}),
            )
            .await?,
    )?))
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
        "analysis-g",
        "worker_control",
        json!({"operation":"set_worker_max_heap_mb","worker_index":index,"max_heap_mb":p.max_heap_mb}),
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
        "analysis-g",
        "worker_control",
        json!({"operation":"hard_stop_worker","worker_index":index}),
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
        "analysis-g",
        "worker_control",
        json!({"operation":"start_worker","worker_index":index}),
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
    let mut args = args;
    args["operation"] = json!(tool);
    let result = object(s.hands.call("analysis-g", "worker_control", args).await?)?;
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
fn recover_timeout() -> f64 {
    4.0
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recover {
    #[serde(default = "recover_timeout")]
    timeout_seconds: f64,
}
async fn recover_worker(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
    crate::admin::Input(p): crate::admin::Input<Recover>,
) -> Result<Json<Value>, ApiError> {
    if !p.timeout_seconds.is_finite() || !(1.0..=30.0).contains(&p.timeout_seconds) {
        return Err(ApiError::validation("invalid recovery timeout"));
    }
    worker_operation(
        &s,
        index,
        "recover",
        "recover_worker",
        json!({"worker_index":index,"timeout_seconds":p.timeout_seconds}),
    )
    .await
}
#[derive(Deserialize)]
struct Coverage {
    program: String,
    #[serde(default)]
    full: bool,
}
async fn enqueue_coverage(s: &AdminState, params: &CoverageParameters) -> Result<String, ApiError> {
    let key = snapshots::coverage_key(params);
    s.snapshots
        .ensure(
            &key,
            "reverse_coverage",
            json!(params),
            if params.full { 1800 } else { 600 },
        )
        .await?;
    s.coverage_wake.notify_one();
    Ok(key)
}

async fn coverage(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    Query(q): Query<Coverage>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    valid_id(&q.program)?;
    let params = CoverageParameters {
        project_id: id,
        program: q.program,
        full: q.full,
    };
    let key = enqueue_coverage(&s, &params).await?;
    let (coverage, meta) = s.snapshots.view(&key).await?;
    Ok(Json(json!({"coverage":coverage,"meta":meta})))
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
    let args = json!({"operation":"job_list","project_id":id,"limit":100,"offset":page.offset,"compact":true});
    Ok(Json(object(
        s.hands.call("analysis-g", "job_query", args).await?,
    )?))
}

async fn cancel_job(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let id = uuid::Uuid::parse_str(&id)
        .map_err(|_| ApiError::bad("invalid job_id"))?
        .to_string();
    let args = json!({"operation":"job_cancel","job_id":id});
    let result = object(s.hands.call("analysis-g", "job_control", args).await?)?;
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
