//! Session policy, revisions and managed-session administration belong to Playwright.
use crate::{
    admin::{AdminState, ApiError},
    playwright_admin,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    handler::Handler,
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::Value;

pub(super) fn routes() -> Router<AdminState> {
    configuration_routes()
        .merge(policy_routes())
        .merge(session_item_routes())
}

fn configuration_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/browser/sessions",
            get(managed_sessions).put(
                update_managed_sessions.layer(axum::extract::DefaultBodyLimit::max(1024 * 1024)),
            ),
        )
        .route(
            "/admin/api/browser/sessions/prompt",
            put(update_managed_prompt),
        )
        .route(
            "/admin/api/browser/sessions/runtime",
            get(managed_sessions_runtime),
        )
}

fn policy_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/browser/sessions/creation-policy",
            put(update_creation_policy),
        )
        .route(
            "/admin/api/browser/sessions/lease-policy",
            put(update_browser_lease_policy),
        )
        .route(
            "/admin/api/browser/sessions/creation-window",
            post(update_creation_window),
        )
}
fn session_item_routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/browser/sessions/{id}",
            get(managed_session)
                .put(update_managed_session)
                .delete(delete_managed_session),
        )
        .route(
            "/admin/api/browser/sessions/{id}/pages",
            get(managed_session_pages),
        )
}

async fn managed_sessions(
    State(s): State<AdminState>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(playwright_admin::read(&s.core.token).await?))
}
async fn managed_sessions_runtime(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        playwright_admin::runtime_sessions(&s.core.token).await?,
    ))
}
async fn update_managed_sessions(
    State(s): State<AdminState>,
    crate::admin::Input(config): crate::admin::Input<playwright_admin::Configuration>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(playwright_admin::update(&s.core.token, config).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptUpdate {
    prompt_english: String,
}

async fn update_managed_prompt(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<PromptUpdate>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(
        playwright_admin::update_prompt(&s.core.token, input.prompt_english).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreationAccessChange {
    revision: i32,
    enabled: bool,
}
async fn update_creation_policy(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<CreationAccessChange>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(
        playwright_admin::creation_policy(&s.core.token, input.revision, input.enabled).await?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowserLeasePolicyChange {
    revision: i32,
    policy: playwright_admin::BrowserLeasePolicy,
}
async fn update_browser_lease_policy(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<BrowserLeasePolicyChange>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(
        playwright_admin::lease_policy(&s.core.token, input.revision, input.policy).await?,
    ))
}
async fn update_creation_window(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<CreationAccessChange>,
) -> Result<Json<playwright_admin::Configuration>, ApiError> {
    Ok(Json(
        playwright_admin::creation_window(&s.core.token, input.revision, input.enabled).await?,
    ))
}
async fn managed_session(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<playwright_admin::Session>, ApiError> {
    Ok(Json(playwright_admin::session(&s.core.token, &id).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateManagedSession {
    revision: i32,
    session: playwright_admin::Session,
}
async fn update_managed_session(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(args): crate::admin::Input<UpdateManagedSession>,
) -> Result<Json<playwright_admin::Session>, ApiError> {
    Ok(Json(
        playwright_admin::update_session(&s.core.token, &id, args.revision, args.session).await?,
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteManagedSession {
    revision: i32,
}
async fn delete_managed_session(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    crate::admin::Input(args): crate::admin::Input<DeleteManagedSession>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        playwright_admin::delete_session(&s.core.token, &id, args.revision).await?,
    ))
}
async fn managed_session_pages(
    State(s): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(playwright_admin::pages(&s.core.token, &id).await?))
}
