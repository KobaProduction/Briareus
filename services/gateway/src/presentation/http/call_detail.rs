//! Private Panel reader: internal service admission plus a verified role for this node.
use super::{AppState, audit, identity_routes};
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

fn check_node(values: &BTreeMap<String, String>, node: &str) -> Result<(), StatusCode> {
    if values.get("node").map(String::as_str) == Some(node) && !node.is_empty() {
        Ok(())
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

fn call_id(request: &Request<Body>, node: &str) -> Result<u64, StatusCode> {
    let values = audit::query(request, &["id", "node"])?;
    check_node(&values, node)?;
    let raw = values.get("id").ok_or(StatusCode::BAD_REQUEST)?;
    if raw.is_empty() || !raw.bytes().all(|v| v.is_ascii_digit()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    raw.parse().map_err(|_| StatusCode::BAD_REQUEST)
}

async fn operator(state: &AppState, token: &str) -> Result<(), Response> {
    let principal =
        identity_routes::principal_for_token(&state.auth, state.sessions.as_ref(), token)
            .await
            .map_err(IntoResponse::into_response)?;
    if !principal.roles.iter().any(|role| role == &state.node) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    Ok(())
}

async fn authorized(state: &AppState, request: Request<Body>, id: u64) -> Response {
    let token = match identity_routes::parse_token(request).await {
        Ok(token) => token,
        Err(res) => return res,
    };
    if let Err(status) = operator(state, &token).await {
        return status;
    }
    match state.mcp.audit_detail(id).await {
        Ok(Some(mut value)) => {
            value["node"] = serde_json::Value::from(state.node.clone());
            axum::Json(value).into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(()) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn within_service(state: &AppState, request: Request<Body>) -> Response {
    let Some(identity) = state.identity.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if let Some(rejected) = identity.admission_error(request.headers()) {
        return rejected;
    }
    if request.method() != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if request.uri().path() == "/internal/audit/v1/actors" {
        return actor_list(state, request).await;
    }
    let id = match call_id(&request, &state.node) {
        Ok(id) => id,
        Err(status) => return status.into_response(),
    };
    authorized(state, request, id).await
}

pub(super) async fn route(state: &AppState, request: Request<Body>) -> Response {
    audit::no_store(within_service(state, request).await)
}

const ACTOR_BATCH_BYTES: usize = 20 * 1024;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActorRequest {
    token: String,
    ids: Vec<u64>,
}

async fn parse_actor_request(
    request: Request<Body>,
    node: &str,
) -> Result<ActorRequest, StatusCode> {
    let query = audit::query(&request, &["node"])?;
    check_node(&query, node)?;
    let bytes = to_bytes(request.into_body(), ACTOR_BATCH_BYTES)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    let data: ActorRequest = serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    if data.token.is_empty() || data.token.len() > 16384 {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if data.ids.is_empty()
        || data.ids.len() > 100
        || data.ids.iter().collect::<BTreeSet<_>>().len() != data.ids.len()
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(data)
}

async fn actor_list(state: &AppState, request: Request<Body>) -> Response {
    let input = match parse_actor_request(request, &state.node).await {
        Ok(data) => data,
        Err(status) => return status.into_response(),
    };
    if let Err(rejected) = operator(state, &input.token).await {
        return rejected;
    }
    match state.mcp.audit_actors(input.ids).await {
        Ok(records) => {
            axum::Json(serde_json::json!({"version":1,"node":state.node,"records":records}))
                .into_response()
        }
        Err(()) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
