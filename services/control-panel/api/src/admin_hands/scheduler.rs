use crate::{
    admin::{AdminState, ApiError, Input},
    private_http::PrivateHttp,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use reqwest::{Method, StatusCode, Url};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/scheduler", get(list))
        .route(
            "/admin/api/scheduler/{owner}/{id}",
            get(history).post(change),
        )
}

fn target(owner: &str, id: Option<Uuid>) -> Result<Url, ApiError> {
    let origin = match owner {
        "playwright" => "http://playwright-mcp-hand:8000",
        "ghidra" => "http://ghidra-mcp-hand:8000",
        "serena" => "http://serena-mcp-hand:8000",
        _ => return Err(ApiError::not_found("unknown scheduler")),
    };
    let suffix = id.map(|v| format!("/{v}")).unwrap_or_default();
    Url::parse(&format!("{origin}/internal/scheduler/jobs{suffix}"))
        .map_err(|_| ApiError::unavailable())
}

fn rejection(status: StatusCode) -> ApiError {
    match status.as_u16() {
        409 => ApiError::conflict("schedule changed or action unavailable"),
        400 | 422 => ApiError::validation("invalid schedule"),
        _ => ApiError::unavailable(),
    }
}

async fn call(
    s: &AdminState,
    owner: &str,
    id: Option<Uuid>,
    body: Option<Value>,
) -> Result<Value, ApiError> {
    let url = target(owner, id)?;
    if !s.directory.connected(owner).await {
        return Err(ApiError::unavailable());
    }
    let http = PrivateHttp::new(&s.core.token, Duration::from_secs(5))
        .map_err(|_| ApiError::unavailable())?;
    let request = match body {
        Some(value) => http.request(Method::POST, url).json(&value),
        None => http.request(Method::GET, url),
    };
    http.json(request, 4 * 1024 * 1024, rejection).await
}

fn job_rows(result: Result<Value, ApiError>) -> Option<Vec<Value>> {
    result
        .ok()
        .and_then(|mut data| data["jobs"].take().as_array().cloned())
}

async fn list(State(s): State<AdminState>) -> Json<Value> {
    let (p, g, r) = tokio::join!(
        call(&s, "playwright", None, None),
        call(&s, "ghidra", None, None),
        call(&s, "serena", None, None)
    );
    let mut jobs = Vec::new();
    let mut unavailable = Vec::new();
    for (owner, result) in [("playwright", p), ("ghidra", g), ("serena", r)] {
        match job_rows(result) {
            Some(rows) => jobs.extend(rows.into_iter().map(|mut row| {
                row["owner"] = json!(owner);
                row
            })),
            None => unavailable.push(owner),
        }
    }
    Json(json!({"jobs":jobs,"unavailable":unavailable}))
}

async fn history(
    State(s): State<AdminState>,
    Path((owner, id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let id = Uuid::parse_str(&id).map_err(|_| ApiError::validation("invalid job"))?;
    call(&s, &owner, Some(id), None).await.map(Json)
}

async fn change(
    State(s): State<AdminState>,
    Path((owner, id)): Path<(String, String)>,
    Input(body): Input<Value>,
) -> Result<Json<Value>, ApiError> {
    let id = Uuid::parse_str(&id).map_err(|_| ApiError::validation("invalid job"))?;
    let result = call(&s, &owner, Some(id), Some(body)).await?;
    if owner == "ghidra" {
        s.publish("management.events", "analysis.scheduler.changed", json!({}))
            .await;
    }
    Ok(Json(result))
}
