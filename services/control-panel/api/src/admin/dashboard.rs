//! Read-model composition for the operator dashboard. No runtime policy authority.
use super::{AdminState, ApiError};
use crate::{
    accounts::Provider,
    snapshots::{OVERVIEW, WORKSPACE, analysis_summary},
};
use axum::{Json, Router, extract::State, routing::get};
use serde_json::{Value, json};

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/dashboard", get(dashboard))
        .route("/admin/api/dashboard/workspace", get(workspace_dashboard))
}

pub(super) async fn account_list(
    s: &AdminState,
    provider: Option<Provider>,
) -> Result<crate::accounts::AccountList, ApiError> {
    if let Some(owners) = &s.provider_account_admin {
        return Ok(owners.list(provider).await?);
    }
    Ok(s.core.accounts.list(provider).await?)
}

fn enabled_by_provider(
    accounts: &crate::accounts::AccountList,
) -> Result<serde_json::Map<String, Value>, ApiError> {
    let mut counts = serde_json::Map::new();
    for provider in Provider::ALL {
        if accounts.unavailable_providers.contains(&provider) {
            continue;
        }
        let key = serde_json::to_value(provider)
            .map_err(|_| ApiError::unavailable())?
            .as_str()
            .ok_or_else(ApiError::unavailable)?
            .to_owned();
        let enabled = accounts
            .accounts
            .iter()
            .filter(|a| a.enabled && a.provider == provider)
            .count();
        counts.insert(key, json!(enabled));
    }
    Ok(counts)
}

pub async fn dashboard_value(s: &AdminState) -> Result<Value, ApiError> {
    let (accounts, workspace, analysis) = tokio::try_join!(
        account_list(s, None),
        async { Ok::<_, ApiError>(s.snapshots.view(WORKSPACE).await?) },
        async { Ok::<_, ApiError>(s.snapshots.view(OVERVIEW).await?) },
    )?;
    let enabled = accounts.accounts.iter().filter(|a| a.enabled).count();
    let by_provider = enabled_by_provider(&accounts)?;
    Ok(json!({
        "accounts":{"total":accounts.count,"enabled":enabled,"by_provider":by_provider,
            "unavailable_providers":accounts.unavailable_providers},
        "workspace":workspace.0,"workspace_meta":workspace.1,
        "analysis":analysis_summary(analysis.0),"analysis_meta":analysis.1,
    }))
}
async fn workspace_dashboard(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    let (workspace, workspace_meta) = s.snapshots.view(WORKSPACE).await?;
    Ok(Json(
        json!({"workspace":workspace,"workspace_meta":workspace_meta}),
    ))
}
async fn dashboard(State(s): State<AdminState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(dashboard_value(&s).await?))
}
