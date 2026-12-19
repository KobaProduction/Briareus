//! Private Panel reader: service credential plus a separately verified end-user proof.
use super::{AppState, audit, identity_routes};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    response::{IntoResponse, Response},
};

fn call_id(request: &Request<Body>) -> Result<u64, StatusCode> {
    let values = audit::query(request, &["id"])?;
    let raw = values.get("id").ok_or(StatusCode::BAD_REQUEST)?;
    if raw.is_empty() || !raw.bytes().all(|v| v.is_ascii_digit()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    raw.parse().map_err(|_| StatusCode::BAD_REQUEST)
}

async fn authorized(state: &AppState, request: Request<Body>, id: u64) -> Response {
    let token = match identity_routes::parse_token(request).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let principal =
        identity_routes::principal_for_token(&state.auth, state.sessions.as_ref(), &token).await;
    let principal = match principal {
        Ok(p) => p,
        Err(status) => return status.into_response(),
    };
    match state.mcp.audit_detail(id, principal.subject).await {
        Ok(Some(value)) => axum::Json(value).into_response(),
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
    let id = match call_id(&request) {
        Ok(id) => id,
        Err(status) => return status.into_response(),
    };
    authorized(state, request, id).await
}

pub(super) async fn route(state: &AppState, request: Request<Body>) -> Response {
    audit::no_store(within_service(state, request).await)
}
