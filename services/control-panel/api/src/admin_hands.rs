//! Explicit owner administration: a fixed set of typed operations, not a generic MCP proxy.
mod analysis;
mod analysis_jobs;
mod analysis_statistics;
pub(crate) mod statistics_history;
pub(crate) use analysis_statistics::path_ok as valid_program_path;
mod analysis_workbench;
mod appium;
mod browser;
mod browser_sessions;
mod project_policy;
mod scheduler;
mod server;
pub use browser::browser_value;

use crate::admin::{AdminState, ApiError};
use axum::{Json, Router};
use serde_json::Value;

pub fn routes() -> Router<AdminState> {
    server::routes()
        .merge(analysis::routes())
        .merge(analysis_statistics::routes())
        .merge(project_policy::routes())
        .merge(analysis_workbench::routes())
        .merge(browser::routes())
        .merge(browser_sessions::routes())
        .merge(scheduler::routes())
        .merge(appium::routes())
}

#[derive(Clone, Copy)]
struct PublishedMutation {
    topic: &'static str,
    event: &'static str,
}
impl PublishedMutation {
    const fn new(topic: &'static str, event: &'static str) -> Self {
        Self { topic, event }
    }
}

fn object(v: Value) -> Result<Value, ApiError> {
    if v.is_object() {
        Ok(v)
    } else {
        Err(ApiError::provider())
    }
}
fn array(v: &Value, key: &str) -> Result<Value, ApiError> {
    v.get(key)
        .filter(|v| v.is_array())
        .cloned()
        .ok_or_else(ApiError::provider)
}
fn valid_id(id: &str) -> Result<(), ApiError> {
    if id.is_empty() || id.len() > 4096 || id.chars().any(char::is_control) {
        Err(ApiError::bad("invalid identifier"))
    } else {
        Ok(())
    }
}
async fn change(
    s: &AdminState,
    owner: &str,
    tool: &str,
    args: Value,
    notification: PublishedMutation,
) -> Result<Json<Value>, ApiError> {
    let result = object(s.hands.call(owner, tool, args).await?)?;
    if notification.event.starts_with("analysis.project.")
        || notification.event.starts_with("analysis.worker.")
    {
        crate::runtime_reconciliation::OVERVIEW_CHANGED.notify_one();
    }
    let event = match notification.event {
        "analysis.program.saved" if result["queued"] == true => "analysis.program.save_queued",
        other => other,
    };
    s.publish(notification.topic, event, result.clone()).await;
    Ok(Json(result))
}
