//! Gateway-owned invocation journal reader: authenticated, read-only pagination.
use super::{AdminState, ApiError};
use axum::{
    Json, Router,
    extract::{Query, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::Value;

pub(super) fn routes() -> Router<AdminState> {
    Router::new()
        .route("/admin/api/calls/gateway", get(gateway_calls))
        .route("/admin/api/calls/gateway/recent", get(gateway_recent_calls))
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
