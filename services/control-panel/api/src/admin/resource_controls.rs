//! Node-scoped desired limits. No privileged runtime client is installed.
pub(crate) mod adapter;
mod model;
mod store;
mod targets;
#[cfg(test)]
mod tests;

use super::{AdminState, ApiError, Input};
use crate::identity::Principal;
use adapter::{ApplyIntent, Controller};
pub mod chromium_plan;
mod presentation;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Extension, Path, State},
    routing::{get, post},
};
use model::Update;
pub use model::{CurrentLimits, Limits, PidsDefault, PidsSetting};
use serde::Deserialize;
use serde_json::{Value, json};
use store::Scope;
pub(super) use store::Store;
use targets::Target;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/resource-controls/{target}", get(view).put(save))
        .route("/admin/api/resource-controls/{target}/apply", post(apply))
        .layer(DefaultBodyLimit::max(2048))
}

fn scope<'a>(s: &'a AdminState, raw: &str) -> Result<Scope<'a>, ApiError> {
    Ok(Scope {
        node: s.identity.node_id(),
        target: Target::parse(raw).ok_or_else(|| ApiError::not_found("unknown resource target"))?,
    })
}

async fn store(s: &AdminState) -> Result<&Store, ApiError> {
    s.resource_drafts
        .get_or_try_init(|| Store::open(s.core.policies.resource_draft_database()))
        .await
}

async fn view(
    State(s): State<AdminState>,
    Path(raw): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let scope = scope(&s, &raw)?;
    let saved = store(&s).await?.get(&scope).await?;
    let control = load_control(&scope).await;
    let observed = scope.target.observed(&s.hands).await;
    Ok(Json(presentation::view_value(
        scope, saved, observed, control,
    )))
}

async fn save(
    State(s): State<AdminState>,
    Path(raw): Path<String>,
    Extension(principal): Extension<Principal>,
    Input(change): Input<Update>,
) -> Result<Json<Value>, ApiError> {
    let scope = scope(&s, &raw)?;
    let revision = store(&s)
        .await?
        .save(&scope, &principal.subject, &change)
        .await?;
    Ok(Json(
        json!({"revision":revision, "status":"saved_not_applied"}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Apply {
    expected_revision: i32,
    expected_head: String,
}

async fn apply(
    State(s): State<AdminState>,
    Path(raw): Path<String>,
    Extension(p): Extension<Principal>,
    Input(request): Input<Apply>,
) -> Result<Json<Value>, ApiError> {
    let scope = scope(&s, &raw)?;
    let saved = require_draft(&s, &scope, request.expected_revision).await?;
    let controller = Controller::configured();
    let accepted = adapter::submit(
        controller.as_ref(),
        ApplyIntent {
            node: scope.node,
            target: scope.target,
            actor: &p.subject,
            revision: saved.revision,
            expected_head: &request.expected_head,
            limits: &saved.limits,
        },
    )
    .await?;
    Ok(Json(
        json!({"status":"submitted_not_verified","receipt":accepted}),
    ))
}

async fn require_draft(
    s: &AdminState,
    scope: &Scope<'_>,
    expected: i32,
) -> Result<store::Saved, ApiError> {
    let saved = store(s)
        .await?
        .get(scope)
        .await?
        .ok_or_else(|| ApiError::conflict("no saved draft"))?;
    if saved.revision != expected {
        return Err(ApiError::conflict("resource draft changed; reload"));
    }
    Ok(saved)
}

async fn load_control(scope: &Scope<'_>) -> Option<adapter::ControlState> {
    Controller::configured()?
        .state(scope.node, scope.target)
        .await
        .ok()
}
