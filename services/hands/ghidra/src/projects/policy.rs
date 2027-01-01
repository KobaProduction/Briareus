use super::*;
use crate::session_settings::{ProjectPolicy, SessionSettings};
use axum::{Json, Router, extract::State, http::StatusCode, routing::get};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    revision: u64,
    idle_timeout_seconds: f64,
    policy: ProjectPolicy,
}

impl ProjectPool {
    pub fn policy_router(&self) -> Router {
        Router::new()
            .route("/internal/ghidra/v1/project-policy", get(read).put(write))
            .route("/internal/ghidra/v1/assignments", get(assignments))
            .with_state(self.clone())
    }

    fn session_policy(&self) -> Result<&SessionSettings, StatusCode> {
        self.settings.get().ok_or(StatusCode::SERVICE_UNAVAILABLE)
    }

    fn policy_reply(&self, mut reply: Value) -> Json<Value> {
        reply["worker_count"] = json!(self.workers.len());
        reply["autosave_available"] = json!(self.schedule.get().is_some());
        Json(reply)
    }
}

pub(crate) fn status(error: EngineError) -> StatusCode {
    match error {
        EngineError::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        EngineError::CallerRejected(_) => StatusCode::CONFLICT,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn assignments(State(pool): State<ProjectPool>) -> Json<Value> {
    let routes = pool.routes.lock().await;
    Json(json!({"workers":pool.worker_status(&routes)}))
}

async fn read(State(pool): State<ProjectPool>) -> Result<Json<Value>, StatusCode> {
    let value = pool.session_policy()?.get().map_err(status)?;
    Ok(pool.policy_reply(value))
}

async fn write(
    State(pool): State<ProjectPool>,
    Json(mut update): Json<Update>,
) -> Result<Json<Value>, StatusCode> {
    if update.policy.max_open_projects > pool.workers.len() {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let _guard = pool.lifecycle().map_err(status)?;
    let settings = pool.session_policy()?;
    if pool.schedule.get().is_none() && update.policy.autosave_enabled {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if pool.schedule.get().is_none() {
        update.policy.autosave_enabled = settings.policy().map_err(status)?.autosave_enabled;
    }
    let value = settings
        .update(
            update.idle_timeout_seconds,
            Some((update.revision, update.policy)),
        )
        .map_err(status)?;
    Ok(pool.policy_reply(value))
}
