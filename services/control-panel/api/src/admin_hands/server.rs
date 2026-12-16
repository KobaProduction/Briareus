//! Server-owned terminal, workspace and job administration.
use super::{PublishedMutation, array, change, object, valid_id};
use crate::admin::{AdminState, ApiError};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/terminal", get(terminal))
        .route("/admin/api/terminal/build-cache", get(build_cache))
        .route(
            "/admin/api/terminal/build-cache/prune",
            get(preview_build_cache).post(prune_build_cache),
        )
        .route("/admin/api/terminal/jobs/{id}", get(job).delete(delete_job))
        .route("/admin/api/terminal/jobs/{id}/cancel", post(cancel_job))
        .route("/admin/api/terminal/jobs/cleanup", post(cleanup_jobs))
        .route(
            "/admin/api/terminal/workspaces/{id}",
            axum::routing::delete(delete_workspace),
        )
}

async fn build_cache(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(object(
        s.hands
            .call("server", "build_cache_status", json!({}))
            .await?,
    )?))
}
async fn preview_build_cache(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(object(
        s.hands
            .call("server", "build_cache_prune", json!({"apply":false}))
            .await?,
    )?))
}
async fn prune_build_cache(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "server",
        "build_cache_prune",
        json!({"apply":true}),
        PublishedMutation::new("management.events", "terminal.build-cache.pruned"),
    )
    .await
}
async fn terminal(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let (status, workspaces, jobs) = tokio::try_join!(
        s.hands.call("server", "terminal_status", json!({})),
        s.hands.call("server", "workspace_list", json!({})),
        s.hands.call("server", "job_list", json!({}))
    )?;
    Ok(Json(
        json!({"status":object(status)?,"workspaces":array(&workspaces,"workspaces")?,"jobs":array(&jobs,"jobs")?}),
    ))
}
async fn job(State(s): State<AdminState>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    let job = object(
        s.hands
            .call("server", "job_status", json!({"job_id":id}))
            .await?,
    )?;
    let size = job["output_bytes"]
        .as_u64()
        .ok_or_else(ApiError::provider)?;
    let tail=s.hands.call("server","job_read",json!({"job_id":id,"cursor":size.saturating_sub(16384),"max_bytes":16384,"wait_seconds":0})).await?;
    Ok(Json(json!({"job":job,"tail":object(tail)?})))
}
async fn cancel_job(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "server",
        "job_cancel",
        json!({"job_id":id,"grace_seconds":2}),
        PublishedMutation::new("management.events", "terminal.job.cancelled"),
    )
    .await
}
async fn delete_job(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "server",
        "job_delete",
        json!({"job_id":id}),
        PublishedMutation::new("management.events", "terminal.job.deleted"),
    )
    .await
}
async fn delete_workspace(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    valid_id(&id)?;
    change(
        &s,
        "server",
        "workspace_delete",
        json!({"workspace_id":id,"force":false}),
        PublishedMutation::new("management.events", "terminal.workspace.deleted"),
    )
    .await
}
fn hours() -> i32 {
    168
}
#[derive(Deserialize)]
struct Cleanup {
    #[serde(default = "hours")]
    older_than_hours: i32,
}
async fn cleanup_jobs(
    State(s): State<AdminState>,
    Query(q): Query<Cleanup>,
) -> Result<Json<Value>, ApiError> {
    if !(0..=87600).contains(&q.older_than_hours) {
        return Err(ApiError::validation("invalid cleanup age"));
    }
    change(
        &s,
        "server",
        "job_cleanup",
        json!({"older_than_hours":q.older_than_hours,"dry_run":false,"limit":1000}),
        PublishedMutation::new("management.events", "terminal.jobs.cleaned"),
    )
    .await
}
