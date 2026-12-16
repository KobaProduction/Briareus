//! Appium owner registry administration; remote changes remain Hand-authoritative.
use crate::{
    admin::{AdminState, ApiError},
    appium_admin::{
        ManagementClient, Snapshot as AppiumSnapshot, Status as AppiumStatus,
        Update as AppiumUpdate, VerifyCandidate as AppiumVerifyCandidate,
        VerifyResult as AppiumVerifyResult,
    },
};
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route(
            "/admin/api/appium/profiles",
            get(appium_profiles).put(update_appium_profiles),
        )
        .route(
            "/admin/api/appium/profiles/check",
            get(check_appium_profile),
        )
        .route(
            "/admin/api/appium/profiles/verify",
            post(verify_appium_profile),
        )
}

// The panel edits Appium-owned PostgreSQL state over a fixed private bearer
// endpoint. The Hand remains operational when both panel applications stop.
async fn appium_profiles(State(s): State<AdminState>) -> Result<Json<AppiumSnapshot>, ApiError> {
    Ok(Json(ManagementClient::new(&s.core.token)?.read().await?))
}
async fn update_appium_profiles(
    State(s): State<AdminState>,
    crate::admin::Input(update): crate::admin::Input<AppiumUpdate>,
) -> Result<Json<AppiumSnapshot>, ApiError> {
    let snapshot = ManagementClient::new(&s.core.token)?.update(update).await?;
    s.publish(
        "management.events",
        "appium.profiles.updated",
        serde_json::json!({"revision":snapshot.revision}),
    )
    .await;
    Ok(Json(snapshot))
}

async fn verify_appium_profile(
    State(s): State<AdminState>,
    crate::admin::Input(input): crate::admin::Input<AppiumVerifyCandidate>,
) -> Result<Json<AppiumVerifyResult>, ApiError> {
    Ok(Json(
        ManagementClient::new(&s.core.token)?.verify(input).await?,
    ))
}

async fn check_appium_profile(
    State(s): State<AdminState>,
    axum::extract::Query(query): axum::extract::Query<AppiumProfileQuery>,
) -> Result<Json<AppiumStatus>, ApiError> {
    Ok(Json(
        ManagementClient::new(&s.core.token)?
            .check(&query.profile_id)
            .await?,
    ))
}
#[derive(serde::Deserialize)]
struct AppiumProfileQuery {
    profile_id: String,
}
