use super::*;
#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DiagnosticAction {
    CompleteLatest,
    Reset,
    GatewayUnavailable,
    GatewayAvailable,
}

pub(super) async fn diagnostic_action(
    State(s): State<LocalState>,
    headers: HeaderMap,
    Json(action): Json<DiagnosticAction>,
) -> Response {
    if !s.signed_in.load(Ordering::Acquire) || !s.credentials.csrf_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match action {
        DiagnosticAction::CompleteLatest => s.audit.complete_latest.store(true, Ordering::Release),
        DiagnosticAction::Reset => {
            s.audit.complete_latest.store(false, Ordering::Release);
            s.audit.unavailable.store(false, Ordering::Release);
        }
        DiagnosticAction::GatewayUnavailable => s.audit.unavailable.store(true, Ordering::Release),
        DiagnosticAction::GatewayAvailable => s.audit.unavailable.store(false, Ordering::Release),
    }
    StatusCode::NO_CONTENT.into_response()
}

pub(super) async fn local_session(State(s): State<LocalState>) -> Response {
    if !s.signed_in.load(Ordering::Acquire) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({
        "authenticated":true,"subject":DEMO_SUBJECT,
        "display_name":"Local UI Developer","locale":"ru",
        "expires_at":chrono::Utc::now().timestamp()+3600,
        "csrf_token":s.credentials.csrf
    }))
    .into_response()
}
pub(super) async fn local_login(State(s): State<LocalState>) -> Redirect {
    s.signed_in.store(true, Ordering::Release);
    Redirect::to("/admin/")
}
pub(super) async fn local_logout(State(s): State<LocalState>, headers: HeaderMap) -> Response {
    if !s.credentials.csrf_authorized(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    s.signed_in.store(false, Ordering::Release);
    StatusCode::NO_CONTENT.into_response()
}
fn local_request_allowed(state: &LocalState, req: &Request) -> bool {
    state.signed_in.load(Ordering::Acquire)
        && !req.headers().contains_key(header::AUTHORIZATION)
        && !req.headers().contains_key(header::COOKIE)
}

fn websocket_upgrade_requested(req: &Request) -> bool {
    req.headers()
        .get(header::UPGRADE)
        .is_some_and(|value| value == "websocket")
}

fn valid_local_websocket_session(state: &LocalState, req: &Request) -> bool {
    let presented = req
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    presented
        .split(',')
        .map(str::trim)
        .any(|value| value == format!("session.{}", state.credentials.csrf))
}

fn authorize_local_websocket(state: &LocalState, req: &mut Request) -> bool {
    if !valid_local_websocket_session(state, req) {
        return false;
    }
    let accepted = format!("briareus.v1, bearer.{}", state.credentials.caller);
    let Ok(value) = HeaderValue::from_str(&accepted) else {
        return false;
    };
    req.headers_mut()
        .insert(header::SEC_WEBSOCKET_PROTOCOL, value);
    true
}

fn enforce_local_session(state: &LocalState, req: &mut Request) -> bool {
    if !local_request_allowed(state, req) {
        return false;
    }
    if websocket_upgrade_requested(req) {
        return authorize_local_websocket(state, req);
    }
    state.credentials.csrf_authorized(req.headers())
}

fn verification_requires_real_provider(path: &str) -> bool {
    (path.starts_with("/api/accounts/") && path.ends_with("/verify"))
        || path == "/api/accounts/verify-candidate"
}

fn forwarded_uri(req: &Request) -> Result<Uri, StatusCode> {
    let mut path = format!("/admin{}", req.uri().path());
    if let Some(query) = req.uri().query() {
        path.push('?');
        path.push_str(query);
    }
    path.parse().map_err(|_| StatusCode::BAD_REQUEST)
}

fn inject_private_identity(state: &LocalState, req: &mut Request) -> Result<(), StatusCode> {
    let bearer = format!("Bearer {}", state.credentials.caller);
    let auth = HeaderValue::from_str(&bearer).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let origin = HeaderValue::from_str(&state.public_origin)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    req.headers_mut().insert(header::AUTHORIZATION, auth);
    req.headers_mut().insert(header::ORIGIN, origin);
    Ok(())
}

async fn forward_local_api(state: &LocalState, mut req: Request) -> Response {
    let target = match forwarded_uri(&req) {
        Ok(uri) => uri,
        Err(status) => return status.into_response(),
    };
    *req.uri_mut() = target;
    if let Err(status) = inject_private_identity(state, &mut req) {
        return status.into_response();
    }
    state
        .api
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

pub(super) async fn api_proxy(State(state): State<LocalState>, mut req: Request) -> Response {
    let path = req.uri().path().to_owned();
    if !path.starts_with("/api/") || !enforce_local_session(&state, &mut req) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Never contact arbitrary real providers from the synthetic local fixture.
    if verification_requires_real_provider(&path) {
        return ApiError::unavailable().into_response();
    }
    if path.starts_with("/api/guidance/") {
        if let Some(pg) = &state.guidance_pg {
            return guidance_pg::handle(pg, req).await;
        }
        return guidance_fixture::handle(&state.guidance, req).await;
    }
    forward_local_api(&state, req).await
}
