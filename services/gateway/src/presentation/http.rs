//! HTTP composition of application use cases and transport adapters.
use super::{
    auth::{self, GatewayAuth},
    browser_sessions, browser_sockets,
    contracts::{HealthReply, ServiceUnavailable},
    identity_routes,
    mcp::McpGateway,
    proxy::{Proxy, ProxyKind},
    skills_webhook,
};
use crate::{
    application::browser_session::TICKET_PREFIX,
    config::GatewayMode,
    infrastructure::{
        discovery::GatewayDirectory,
        telemetry::{GatewayTelemetry, McpPhases, ProxyFailure, Route},
    },
};
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use std::{sync::Arc, time::Instant};

pub(crate) struct AppState {
    pub(crate) mode: GatewayMode,
    pub(crate) node: String,
    pub(crate) commit: String,
    pub(crate) websocket_max_bytes: usize,
    pub(crate) api: Option<Proxy>,
    pub(crate) ui: Option<Proxy>,
    pub(crate) auth: GatewayAuth,
    pub(crate) identity: Option<identity_routes::IdentityRoutes>,
    pub(crate) sessions: Option<browser_sessions::BrowserSessions>,
    pub(crate) directory: GatewayDirectory,
    pub(crate) mcp: McpGateway,
    pub(crate) telemetry: GatewayTelemetry,
}

async fn forward_panel(proxy: Option<&Proxy>, request: Request<Body>, kind: ProxyKind) -> Response {
    match proxy {
        Some(proxy) => proxy.forward(request, kind).await,
        None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    axum::Json(HealthReply {
        status: "ok",
        node: state.node.clone(),
        commit: state.commit.clone(),
    })
}

async fn handle(State(state): State<Arc<AppState>>, mut request: Request<Body>) -> Response {
    let path = request.uri().path();
    if let Some(identity) = state.identity.as_ref() {
        match (request.method(), path) {
            (&axum::http::Method::GET, identity_routes::METADATA_PATH) => {
                return identity.metadata(request.headers());
            }
            (&axum::http::Method::POST, identity_routes::VERIFY_PATH) => {
                return identity
                    .verify(&state.auth, &state.node, state.sessions.as_ref(), request)
                    .await;
            }
            (_, identity_routes::METADATA_PATH | identity_routes::VERIFY_PATH) => {
                return StatusCode::METHOD_NOT_ALLOWED.into_response();
            }
            _ => {}
        }
    }
    if path == "/internal/audit/v1/recent" {
        let Some(identity) = state.identity.as_ref() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if let Some(rejected) = identity.admission_error(request.headers()) {
            return rejected;
        }
        if request.method() != axum::http::Method::GET {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let mut limit = 100usize;
        let mut before: Option<u64> = None;
        let mut keys = std::collections::BTreeSet::new();
        for (key, value) in
            url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
        {
            if !keys.insert(key.to_string()) {
                return StatusCode::BAD_REQUEST.into_response();
            }
            match key.as_ref() {
                "limit" => {
                    limit = match value.parse::<usize>() {
                        Ok(v) if (1..=100).contains(&v) => v,
                        _ => return StatusCode::BAD_REQUEST.into_response(),
                    };
                }
                "before" => {
                    before = match value.parse::<u64>() {
                        Ok(v) => Some(v),
                        _ => return StatusCode::BAD_REQUEST.into_response(),
                    };
                }
                _ => return StatusCode::BAD_REQUEST.into_response(),
            }
        }
        let mut response = match state.mcp.audit_recent(before, limit).await {
            Ok(value) => axum::Json(value).into_response(),
            Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        return response;
    }
    if path == "/internal/audit/v1/events" {
        let Some(identity) = state.identity.as_ref() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if let Some(rejected) = identity.admission_error(request.headers()) {
            return rejected;
        }
        if request.method() != axum::http::Method::GET {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let mut cursor = 0u64;
        let mut limit = 16384usize;
        let mut keys = std::collections::BTreeSet::new();
        for (key, value) in
            url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
        {
            if !keys.insert(key.to_string()) {
                return StatusCode::BAD_REQUEST.into_response();
            }
            match key.as_ref() {
                "cursor" => match value.parse::<u64>() {
                    Ok(v) => cursor = v,
                    Err(_) => return StatusCode::BAD_REQUEST.into_response(),
                },
                "max_bytes" => match value.parse::<usize>() {
                    Ok(v) if (2048..=65536).contains(&v) => limit = v,
                    _ => return StatusCode::BAD_REQUEST.into_response(),
                },
                _ => return StatusCode::BAD_REQUEST.into_response(),
            }
        }
        let mut response = match state.mcp.audit_page(cursor, limit).await {
            Ok(value) => axum::Json(value).into_response(),
            Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        };
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        return response;
    }
    if path.starts_with("/internal/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if state.mode == GatewayMode::Public
        && let Err(status) = state.auth.validate_mcp_headers(request.headers())
    {
        return status.into_response();
    }
    if path == "/admin/api" || path.starts_with("/admin/api/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    if path == "/api/identity/config" {
        return StatusCode::NOT_FOUND.into_response();
    }
    if browser_sessions::BrowserSessions::is_route(request.uri()) {
        let Some(sessions) = state.sessions.as_ref() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        return sessions.route(request).await;
    }
    if path == "/api" || path.starts_with("/api/") {
        if let Some(sessions) = state.sessions.as_ref()
            && let Err(status) = sessions.prepare_api(&mut request).await
        {
            return browser_sessions::session_failure(status);
        }
        return forward_panel(state.api.as_ref(), request, ProxyKind::Api).await;
    }
    if path == "/admin" || path.starts_with("/admin/") {
        if let Some(sessions) = state.sessions.as_ref() {
            sessions.strip_gateway_cookies(request.headers_mut());
        }
        return forward_panel(state.ui.as_ref(), request, ProxyKind::Ui).await;
    }
    if let Some(path) = path.strip_prefix("/.well-known/oauth-protected-resource") {
        if request.method() == axum::http::Method::GET
            && let Some(identity) = state.directory.lookup_identity(path).await
            && let Some(metadata) = state.auth.resource_metadata(&identity)
        {
            if let Err(status) = state.auth.validate_mcp_headers(request.headers()) {
                return status.into_response();
            }
            return axum::Json(metadata).into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    }
    if path.ends_with("/mcp") && path != "/mcp" {
        let mut phases = McpPhases::default();
        let started = Instant::now();
        let service = state.directory.lookup(path).await;
        phases.discovery = Some(started.elapsed());
        let Some(service) = service else {
            let mut response = StatusCode::NOT_FOUND.into_response();
            response.extensions_mut().insert(phases);
            return response;
        };
        if let Err(status) = state.auth.validate_mcp_headers(request.headers()) {
            let mut response = status.into_response();
            response.extensions_mut().insert(phases);
            return response;
        }
        if let Some(failure) = service.failure {
            let mut response = (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(ServiceUnavailable {
                    code: "service_unavailable",
                    service: service.identity.id,
                }),
            )
                .into_response();
            response.extensions_mut().insert(phases);
            response
                .extensions_mut()
                .insert(ProxyFailure::Discovery(failure));
            return response;
        }
        // Every MCP HTTP request is authenticated *before* any session lookup.
        let started = Instant::now();
        let token = auth::bearer_token(request.headers());
        let bearer_present = request.headers().contains_key(header::AUTHORIZATION);
        let principal = if let (Some(verifier), Some(token)) = (state.auth.verifier.as_ref(), token)
            && !token.starts_with(TICKET_PREFIX)
        {
            verifier.verify(token).await.ok()
        } else {
            None
        };
        phases.authorization = Some(started.elapsed());
        let mut response = if let Some(principal) = principal {
            let started = Instant::now();
            let backend_url = state.directory.backend_mcp_url(&service.identity);
            let response = state
                .mcp
                .handle(service.identity.clone(), backend_url, &principal, request)
                .await;
            phases.relay = Some(started.elapsed());
            response
        } else {
            StatusCode::UNAUTHORIZED.into_response()
        };
        let challenge = || {
            state
                .auth
                .challenge(&service.identity, bearer_present)
                .and_then(|raw| header::HeaderValue::from_str(&raw).ok())
                .unwrap_or_else(|| header::HeaderValue::from_static("Bearer"))
        };
        response.extensions_mut().insert(phases);
        if response.status() == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, challenge());
        }
        return response;
    }
    StatusCode::NOT_FOUND.into_response()
}

fn route_category(path: &str) -> Option<Route> {
    Some(match path {
        "/health" => return None,
        "/api/realtime" | "/api/browser/operator/ws" => Route::WebSocket,
        p if p.starts_with("/api/browser/cdp/page/") => Route::WebSocket,
        p if p.starts_with("/internal/identity/") => Route::Identity,
        p if p.starts_with("/api/identity/") => Route::BrowserIdentity,
        p if p.starts_with("/.well-known/oauth-protected-resource") => Route::Metadata,
        p if p.starts_with("/admin") => Route::ControlPanelUi,
        p if p.starts_with("/api") => Route::ControlPanelApi,
        p if p.ends_with("/mcp") => Route::Mcp,
        _ => Route::Other,
    })
}

async fn observe(
    State(telemetry): State<GatewayTelemetry>,
    request: Request<Body>,
    next: axum::middleware::Next,
) -> Response {
    let route = route_category(request.uri().path());
    let started = Instant::now();
    let response = next.run(request).await;
    if let Some(route) = route {
        telemetry.record(
            route,
            response.status().as_u16(),
            started,
            response.extensions().get::<ProxyFailure>().copied(),
            response.extensions().get::<McpPhases>().copied(),
        );
    }
    response
}

async fn receive_skills_webhook(
    State(state): State<Arc<AppState>>,
    request: Request<Body>,
) -> Response {
    if state.mode == GatewayMode::Public
        && let Err(status) = state.auth.validate_mcp_headers(request.headers())
    {
        return status.into_response();
    }
    skills_webhook::forward(&state.directory, request).await
}

pub(crate) fn app(state: AppState) -> Router {
    let telemetry = state.telemetry.clone();
    Router::new()
        .route(
            "/knowledge/skills-manager/webhooks/github/{source}",
            post(receive_skills_webhook),
        )
        .route("/health", get(health))
        .route("/api/realtime", get(browser_sockets::realtime))
        .route("/api/browser/operator/ws", get(browser_sockets::operator))
        .route(
            "/api/browser/cdp/page/{target_id}",
            get(browser_sockets::cdp),
        )
        .fallback(any(handle))
        .layer(axum::middleware::from_fn_with_state(telemetry, observe))
        .with_state(Arc::new(state))
}
