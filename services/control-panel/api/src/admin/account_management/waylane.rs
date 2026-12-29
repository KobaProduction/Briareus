//! The WayLane Hand alone owns authorization, secrets and revision checks.
use super::{AdminState, ApiError, Input};
use axum::{
    Json,
    extract::{Path, State},
};
use briareus_provider_accounts::{ProviderAccountAdminClient, WaylanePolicy, WaylanePolicyUpdate};
use serde_json::json;

fn owner(state: &AdminState) -> Result<&ProviderAccountAdminClient, ApiError> {
    state
        .provider_account_admin
        .as_ref()
        .map(|clients| &clients.waylane)
        .ok_or_else(ApiError::unavailable)
}

fn account_id(value: &str) -> Result<String, ApiError> {
    uuid::Uuid::parse_str(value)
        .map(|id| id.to_string())
        .map_err(|_| ApiError::bad("invalid WayLane account UUID"))
}

pub(super) async fn read(
    State(state): State<AdminState>,
    Path(id): Path<String>,
) -> Result<Json<WaylanePolicy>, ApiError> {
    let id = account_id(&id)?;
    Ok(Json(owner(&state)?.waylane_policy(&id).await?))
}

pub(super) async fn update(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Input(input): Input<WaylanePolicyUpdate>,
) -> Result<Json<WaylanePolicy>, ApiError> {
    let id = account_id(&id)?;
    let policy = owner(&state)?.update_waylane_policy(&id, &input).await?;
    state
        .publish(
            "management.events",
            "waylane.policy.updated",
            json!({"account_id": id, "revision": policy.revision}),
        )
        .await;
    Ok(Json(policy))
}
