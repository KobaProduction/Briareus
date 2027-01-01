//! Explicit owner administration: a fixed set of typed operations, not a generic MCP proxy.
mod analysis;
mod analysis_jobs;
mod analysis_statistics;
mod ghidra_reads;
pub(crate) use analysis_statistics::path_ok as valid_program_path;
mod analysis_workbench;
mod appium;
mod browser;
mod browser_sessions;
mod project_policy;
mod scheduler;
mod server;
pub use browser::browser_value;
pub(crate) async fn ghidra_settings_command(
    s: &AdminState,
    action: &str,
    args: Value,
) -> Result<Value, ApiError> {
    ghidra_reads::command(s, action, args).await
}

pub(crate) async fn ghidra_overview(s: &AdminState) -> Result<Value, ApiError> {
    ghidra_reads::overview(s, false).await
}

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
async fn mutation_result(
    s: &AdminState,
    owner: &str,
    tool: &str,
    args: Value,
) -> Result<Value, ApiError> {
    let result = if owner == "ghidra" && tool == "open_program" {
        ghidra_reads::native_command(s, tool, args).await?
    } else if owner == "ghidra" {
        ghidra_reads::command(s, tool, args).await?
    } else {
        object(s.hands.call(owner, tool, args).await?)?
    };
    Ok(result)
}

async fn change(
    s: &AdminState,
    owner: &str,
    tool: &str,
    args: Value,
    notification: PublishedMutation,
) -> Result<Json<Value>, ApiError> {
    let result = mutation_result(s, owner, tool, args).await?;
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
