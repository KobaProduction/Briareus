//! The WayLane Hand alone owns authorization, secrets and revision checks.
use super::{AdminState, ApiError, Input};
use axum::{
    Json,
    extract::{Path, State},
};
use briareus_provider_accounts::ProviderAccountAdminClient;
use briareus_waylane_contracts::{WaylanePolicy, WaylanePolicyUpdate};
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
    let policy: WaylanePolicy = owner(&state)?.get_policy(&id, "waylane-policy").await?;
    policy.validate().map_err(|_| ApiError::unavailable())?;
    Ok(Json(policy))
}

pub(super) async fn update(
    State(state): State<AdminState>,
    Path(id): Path<String>,
    Input(input): Input<WaylanePolicyUpdate>,
) -> Result<Json<WaylanePolicy>, ApiError> {
    let id = account_id(&id)?;
    let policy: WaylanePolicy = owner(&state)?
        .update_policy(&id, "waylane-policy", &input)
        .await?;
    policy.validate().map_err(|_| ApiError::unavailable())?;
    if !input.matches_public(&policy) {
        return Err(ApiError::unavailable());
    }
    state
        .publish(
            "management.events",
            "waylane.policy.updated",
            json!({"account_id": id, "revision": policy.revision}),
        )
        .await;
    Ok(Json(policy))
}
