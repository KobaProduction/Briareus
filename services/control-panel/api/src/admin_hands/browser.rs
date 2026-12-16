//! Playwright-owned browser runtime administration and safe CDP target issuance.
use super::{PublishedMutation, change, object};
use crate::admin::{AdminState, ApiError};
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/browser/state", get(browser_state))
        .route("/admin/api/browser/theme", put(theme))
        .route("/admin/api/browser/tabs/policy", put(tabs))
        .route("/admin/api/browser/viewport", put(viewport))
        .route("/admin/api/browser/remote-debug", post(debug))
        .route("/admin/api/browser/hard-stop", post(browser_stop))
        .route("/admin/api/browser/restart", post(browser_restart))
}

pub async fn browser_value(s: &AdminState) -> Result<Value, ApiError> {
    object(s.hands.call("browser", "browser_status", json!({})).await?)
}
async fn browser_state(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(browser_value(&s).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Theme {
    color_scheme: String,
}
async fn theme(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<Theme>,
) -> Result<Json<Value>, ApiError> {
    if !matches!(p.color_scheme.as_str(), "system" | "light" | "dark") {
        return Err(ApiError::validation("invalid color scheme"));
    }
    change(
        &s,
        "browser",
        "browser_set_theme",
        json!({"color_scheme":p.color_scheme}),
        PublishedMutation::new("browser.runtime", "theme.changed"),
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tabs {
    max_tabs: u32,
    idle_close_enabled: bool,
    idle_timeout_seconds: u32,
}
async fn tabs(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<Tabs>,
) -> Result<Json<Value>, ApiError> {
    if !(1..=100).contains(&p.max_tabs) || !(30..=86400).contains(&p.idle_timeout_seconds) {
        return Err(ApiError::validation("invalid tab policy"));
    }
    change(&s,"browser","browser_set_tab_policy",json!({"max_tabs":p.max_tabs,"idle_close_enabled":p.idle_close_enabled,"idle_timeout_seconds":p.idle_timeout_seconds}),PublishedMutation::new("browser.runtime", "tabs.policy.changed"),
    ).await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Viewport {
    page_id: String,
    width: u32,
    height: u32,
}
async fn viewport(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<Viewport>,
) -> Result<Json<Value>, ApiError> {
    if p.page_id.is_empty()
        || p.page_id.len() > 255
        || !(320..=7680).contains(&p.width)
        || !(240..=4320).contains(&p.height)
    {
        return Err(ApiError::validation("invalid viewport"));
    }
    change(
        &s,
        "browser",
        "browser_set_viewport",
        json!({"page_id":p.page_id,"width":p.width,"height":p.height}),
        PublishedMutation::new("browser.runtime", "viewport.changed"),
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DebugPage {
    page_id: String,
}
fn bounded_debug_target(result: &Value) -> Result<String, ApiError> {
    result["target_id"]
        .as_str()
        .filter(|target| {
            !target.is_empty()
                && target.len() <= 255
                && target
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        })
        .map(str::to_owned)
        .ok_or_else(ApiError::provider)
}

async fn request_debug_target(s: &AdminState, page_id: &str) -> Result<Value, ApiError> {
    object(
        s.hands
            .call(
                "browser",
                "browser_debug_target",
                json!({"page_id":page_id}),
            )
            .await?,
    )
}

async fn debug(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<DebugPage>,
) -> Result<Json<Value>, ApiError> {
    if p.page_id.is_empty() || p.page_id.len() > 255 {
        return Err(ApiError::validation("invalid page identifier"));
    }
    let mut result = request_debug_target(&s, &p.page_id).await?;
    let target = bounded_debug_target(&result)?;
    result["websocket_path"] = json!(format!("/api/browser/cdp/page/{target}"));
    result["protocol"] = json!("briareus.v1");
    s.publish(
        "browser.runtime",
        "remote_debug.issued",
        json!({"page_id":p.page_id,"target_id":target}),
    )
    .await;
    Ok(Json(result))
}
async fn browser_stop(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "browser",
        "browser_hard_stop",
        json!({}),
        PublishedMutation::new("management.events", "browser.runtime.hard_stopped"),
    )
    .await
}
async fn browser_restart(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    change(
        &s,
        "browser",
        "browser_restart",
        json!({}),
        PublishedMutation::new("management.events", "browser.runtime.restarted"),
    )
    .await
}
