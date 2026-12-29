//! Owner-managed Ghidra session policy. No generic forwarding of worker commands.
use crate::{
    admin::{AdminState, ApiError, Input},
    private_http::PrivateHttp,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    revision: u64,
    idle_timeout_seconds: f64,
    policy: Policy,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    autosave_enabled: bool,
    autosave_delay_seconds: u64,
    max_open_projects: u64,
}

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/analysis/project-policy", get(read).put(write))
        .route("/admin/api/analysis/workers/{index}/recover", post(restart))
        .route(
            "/admin/api/analysis/projects/{id}/save-status",
            get(save_status),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restart {
    assignment_token: String,
    project_id: Option<String>,
}

async fn restart(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
    Input(p): Input<Restart>,
) -> Result<Json<Value>, ApiError> {
    let url = s
        .hands
        .ghidra_admin
        .join("restart")
        .map_err(|_| ApiError::unavailable())?;
    let http = PrivateHttp::new(&s.core.token, Duration::from_secs(95))
        .map_err(|_| ApiError::unavailable())?;
    let body = serde_json::json!({"worker_index":index,"assignment_token":p.assignment_token,"project_id":p.project_id});
    let request = http.request(Method::POST, url).json(&body);
    let result = super::object(http.json(request, 16384, rejection).await?)?;
    s.publish(
        "management.events",
        "analysis.worker.recover",
        result.clone(),
    )
    .await;
    Ok(Json(result))
}

// Reading the session does not occupy a worker or extend its idle timeout.
async fn save_status(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    super::valid_id(&id)?;
    let args = serde_json::json!({"operation":"project_session_info","project_id":id});
    let result = super::object(s.hands.call("analysis-g", "project_read", args).await?)?;
    Ok(Json(serde_json::json!({
        "session":result["session"],"session_generation":result["session_generation"],
        "autosave_pending":result["autosave_pending"],"autosave_status":result["autosave_status"]
    })))
}

fn rejection(status: StatusCode) -> ApiError {
    match status.as_u16() {
        409 => ApiError::conflict("Ghidra policy changed or project routing is busy"),
        400 | 422 => ApiError::validation("invalid Ghidra project policy"),
        _ => ApiError::unavailable(),
    }
}

async fn call(s: &AdminState, input: Option<Settings>) -> Result<Value, ApiError> {
    if !s.directory.connected("ghidra").await {
        return Err(ApiError::unavailable());
    }
    let url = s
        .hands
        .ghidra_admin
        .join("project-policy")
        .map_err(|_| ApiError::unavailable())?;
    let http = PrivateHttp::new(&s.core.token, Duration::from_secs(5))
        .map_err(|_| ApiError::unavailable())?;
    let request = match input {
        Some(settings) => http.request(Method::PUT, url).json(&settings),
        None => http.request(Method::GET, url),
    };
    super::object(http.json(request, 16384, rejection).await?)
}

async fn read(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    call(&s, None).await.map(Json)
}

async fn write(
    State(s): State<AdminState>,
    Input(payload): Input<Settings>,
) -> Result<Json<Value>, ApiError> {
    let result = call(&s, Some(payload)).await?;
    s.publish(
        "management.events",
        "analysis.policy.changed",
        result.clone(),
    )
    .await;
    Ok(Json(result))
}
