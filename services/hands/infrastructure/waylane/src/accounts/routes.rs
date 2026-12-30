use super::Profiles;
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
use briareus_provider_accounts::{
    PROVIDER_ACCOUNT_ADMIN_PATH, ProviderAccountError, ProviderAccountStore,
    provider_accounts_router_with_routes,
};
use briareus_waylane_contracts::{WaylanePolicy, WaylanePolicyUpdate};

pub(crate) fn management(
    store: ProviderAccountStore,
    token: &str,
) -> Result<Router, ProviderAccountError> {
    let path = format!("{PROVIDER_ACCOUNT_ADMIN_PATH}/accounts/{{id}}/waylane-policy");
    let routes = Router::new().route(&path, get(read).put(update));
    provider_accounts_router_with_routes(store, token, routes)
}

async fn read(
    State(store): State<ProviderAccountStore>,
    Path(id): Path<String>,
) -> Result<Json<WaylanePolicy>, ProviderAccountError> {
    Ok(Json(Profiles(&store).waylane_policy(&id).await?))
}
async fn update(
    State(store): State<ProviderAccountStore>,
    Path(id): Path<String>,
    input: Result<Json<WaylanePolicyUpdate>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<WaylanePolicy>, ProviderAccountError> {
    let Json(update) = input.map_err(|_| ProviderAccountError::Invalid)?;
    Ok(Json(
        Profiles(&store).update_waylane_policy(&id, update).await?,
    ))
}
