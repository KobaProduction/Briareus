//! Gateway-owned invocation journal reader: authenticated, read-only pagination.
use super::{AdminState, ApiError, identity_error};
use crate::identity::{ActorIds, GatewayCallActors, bearer};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::Value;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/calls/gateway", get(gateway_calls))
        .route("/admin/api/calls/gateway/recent", get(gateway_recent_calls))
        .route("/admin/api/calls/gateway/detail", get(gateway_call_detail))
        .route("/admin/api/calls/gateway/actors", get(gateway_call_actors))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DetailQuery {
    id: u64,
}

async fn gateway_call_detail(
    State(s): State<AdminState>,
    Query(query): Query<DetailQuery>,
    headers: axum::http::HeaderMap,
) -> Result<Json<crate::identity::GatewayCallDetail>, ApiError> {
    let token = crate::identity::bearer(&headers)
        .map_err(|_| ApiError(axum::http::StatusCode::UNAUTHORIZED, "unauthorized".into()))?;
    s.identity
        .audit_detail(query.id, token)
        .await
        .map_err(|_| ApiError::unavailable())?
        .map(Json)
        .ok_or_else(|| ApiError::not_found("call detail unavailable"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActorQuery {
    ids: String,
}

async fn gateway_call_actors(
    State(state): State<AdminState>,
    Query(query): Query<ActorQuery>,
    headers: HeaderMap,
) -> Result<Json<GatewayCallActors>, Response> {
    let ids = ActorIds::parse(&query.ids)
        .ok_or_else(|| ApiError::bad("invalid Gateway audit actor IDs").into_response())?;
    let token = bearer(&headers).map_err(identity_error)?;
    state
        .identity
        .audit_actors(&ids, token)
        .await
        .map(Json)
        .map_err(identity_error)
}

#[derive(Deserialize)]
struct GatewayCallsQuery {
    #[serde(default)]
    cursor: u64,
    #[serde(default = "gateway_call_bytes")]
    max_bytes: usize,
}
fn gateway_call_bytes() -> usize {
    16384
}
async fn gateway_calls(
    State(s): State<AdminState>,
    Query(q): Query<GatewayCallsQuery>,
) -> Result<Json<Value>, ApiError> {
    if !(2048..=65536).contains(&q.max_bytes) {
        return Err(ApiError::bad("invalid Gateway audit page size"));
    }
    Ok(Json(
        s.identity
            .audit_page(q.cursor, q.max_bytes)
            .await
            .map_err(|_| ApiError::unavailable())?,
    ))
}
#[derive(Deserialize)]
struct GatewayRecentQuery {
    #[serde(default)]
    before: Option<u64>,
    #[serde(default = "gateway_recent_limit")]
    limit: usize,
}
fn gateway_recent_limit() -> usize {
    100
}
async fn gateway_recent_calls(
    State(s): State<AdminState>,
    Query(q): Query<GatewayRecentQuery>,
) -> Result<Json<Value>, ApiError> {
    if !(1..=100).contains(&q.limit) {
        return Err(ApiError::bad("invalid Gateway recent limit"));
    }
    Ok(Json(
        s.identity
            .audit_recent(q.before, q.limit)
            .await
            .map_err(|_| ApiError::unavailable())?,
    ))
}
