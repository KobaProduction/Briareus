//! Authenticated internal Skills Manager compatibility reads.
//! Owner-local Hands, not the Panel, serve provider accounts and runtime policy.
use crate::{accounts::Accounts, identity::ServiceToken, policies::Policies};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Clone)]
pub struct InternalState {
    pub accounts: Accounts,
    pub policies: Policies,
    pub skills: crate::skills::SkillsClient,
    pub grafana_policy: crate::grafana_policy::GrafanaPolicyClient,
    pub token: ServiceToken,
    pub events: crate::events::Events,
}

pub fn router(state: InternalState) -> Router {
    crate::skills::routes::internal_routes()
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(
            state.token.clone(),
            authorize,
        ))
        .with_state(state)
}

async fn authorize(State(token): State<ServiceToken>, request: Request, next: Next) -> Response {
    let mut response = if token.authorize(request.headers()).is_err() {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"detail":"unauthorized"})),
        )
            .into_response()
    } else {
        next.run(request).await
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
