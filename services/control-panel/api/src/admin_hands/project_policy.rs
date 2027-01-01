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
            "/admin/api/analysis/workers/{index}/emergency-recovery",
            post(emergency_recovery),
        )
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
    #[serde(default)]
    reopen_project: bool,
}

async fn restart(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
    Input(p): Input<Restart>,
) -> Result<Json<Value>, ApiError> {
    if p.reopen_project {
        super::valid_id(p.project_id.as_deref().unwrap_or_default())?;
    }
    // A browser disconnect must not strand the JVM between restart and readback.
    tokio::spawn(finish_restart(s, index, p))
        .await
        .map_err(|_| ApiError::provider())?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmergencyRecovery {
    operation_id: Option<String>,
    assignment_token: String,
    project_id: Option<String>,
    discard_unsaved: bool,
}

async fn emergency_recovery(
    State(s): State<AdminState>,
    Path(index): Path<u32>,
    Input(p): Input<EmergencyRecovery>,
) -> Result<Json<Value>, ApiError> {
    if !p.discard_unsaved || p.assignment_token.is_empty() {
        return Err(ApiError::validation(
            "Explicit discard-unsaved confirmation required",
        ));
    }
    if let Some(id) = &p.operation_id {
        uuid::Uuid::parse_str(id).map_err(|_| ApiError::validation("Invalid operation ID"))?;
    }
    tokio::spawn(finish_emergency_recovery(s, index, p))
        .await
        .map_err(|_| ApiError::provider())?
}

async fn finish_emergency_recovery(
    s: AdminState,
    index: u32,
    p: EmergencyRecovery,
) -> Result<Json<Value>, ApiError> {
    let reply = send_emergency_recovery(&s, index, p).await;
    crate::runtime_reconciliation::OVERVIEW_CHANGED.notify_one();
    let result = reply?;
    s.publish(
        "management.events",
        "analysis.worker.emergency-recovery",
        result.clone(),
    )
    .await;
    Ok(Json(result))
}

async fn send_emergency_recovery(
    s: &AdminState,
    index: u32,
    p: EmergencyRecovery,
) -> Result<Value, ApiError> {
    let url = s
        .hands
        .ghidra_admin
        .join("emergency-recovery")
        .map_err(|_| ApiError::unavailable())?;
    let http = PrivateHttp::new(
        s.hands.ghidra_token(&s.core.token),
        Duration::from_secs(110),
    )
    .map_err(|_| ApiError::unavailable())?;
    let request = http.request(Method::POST, url).json(&serde_json::json!({
        "worker_index": index,
        "assignment_token": p.assignment_token,
        "project_id": p.project_id,
        "discard_unsaved": true,
        "operation_id": p.operation_id,
    }));
    super::object(http.json(request, 16384, rejection).await?)
}

async fn finish_restart(s: AdminState, index: u32, p: Restart) -> Result<Json<Value>, ApiError> {
    let reply = recover(&s, index, &p).await;
    // Listing the projects also takes the idle worker lock. Refresh only after
    // the requested reopen, including when a response was lost.
    crate::runtime_reconciliation::OVERVIEW_CHANGED.notify_one();
    let result = reply?;
    let event = "analysis.worker.recover";
    s.publish("management.events", event, result.clone()).await;
    Ok(Json(result))
}

async fn recover(s: &AdminState, index: u32, p: &Restart) -> Result<Value, ApiError> {
    let url = s
        .hands
        .ghidra_admin
        .join("restart")
        .map_err(|_| ApiError::unavailable())?;
    let http = PrivateHttp::new(
        s.hands.ghidra_token(&s.core.token),
        Duration::from_secs(155),
    )
    .map_err(|_| ApiError::unavailable())?;
    let body = serde_json::json!({"worker_index":index,"assignment_token":p.assignment_token,"project_id":p.project_id});
    let request = http.request(Method::POST, url).json(&body);
    let mut result = super::object(http.json(request, 16384, rejection).await?)?;
    if p.reopen_project {
        reopen(s, &mut result, index, p).await?;
    }
    Ok(result)
}

async fn reopen(
    s: &AdminState,
    receipt: &mut Value,
    index: u32,
    p: &Restart,
) -> Result<(), ApiError> {
    let id = p.project_id.as_deref().ok_or_else(ApiError::provider)?;
    if receipt["recovered"] != true
        || receipt["worker_index"] != index
        || receipt["previous_project_id"] != id
    {
        return Err(ApiError::provider());
    }
    let args = serde_json::json!({"project_id":id});
    let opened = super::ghidra_reads::command(s, "open_project", args).await;
    let confirmed = opened.is_ok_and(|v| v["project_id"] == id && v["session"] == "active");
    receipt["reopened"] = Value::Bool(confirmed);
    Ok(())
}

// Reading the session does not occupy a worker or extend its idle timeout.
async fn save_status(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    super::valid_id(&id)?;
    let result = super::ghidra_reads::session(&s, &id).await?;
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

pub(super) async fn assignments(s: &AdminState) -> Result<Value, ApiError> {
    let url = s
        .hands
        .ghidra_admin
        .join("assignments")
        .map_err(|_| ApiError::unavailable())?;
    let http = PrivateHttp::new(s.hands.ghidra_token(&s.core.token), Duration::from_secs(5))
        .map_err(|_| ApiError::unavailable())?;
    super::object(
        http.json(http.request(Method::GET, url), 1024 * 1024, rejection)
            .await?,
    )
}

async fn call(s: &AdminState, input: Option<Settings>) -> Result<Value, ApiError> {
    let url = s
        .hands
        .ghidra_admin
        .join("project-policy")
        .map_err(|_| ApiError::unavailable())?;
    let http = PrivateHttp::new(s.hands.ghidra_token(&s.core.token), Duration::from_secs(5))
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
