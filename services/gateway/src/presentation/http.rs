//! HTTP composition of application use cases and transport adapters.
mod audit;
mod call_detail;
mod mcp_route;
use super::{
    auth::{self, GatewayAuth},
    browser_sessions, browser_sockets,
    contracts::{HealthReply, ServiceUnavailable},
    identity_routes,
    mcp::McpGateway,
    proxy::{Proxy, ProxyKind},
};
use crate::{
    application::browser_session::TICKET_PREFIX,
    config::GatewayMode,
    infrastructure::{
        discovery::GatewayDirectory,
        telemetry::{GatewayTelemetry, McpPhases, ProxyFailure, RequestTelemetry, Route},
    },
};
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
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

async fn identity_route(state: &AppState, request: Request<Body>) -> Response {
    let Some(identity) = state.identity.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if request.method() == axum::http::Method::GET
        && request.uri().path() == identity_routes::METADATA_PATH
    {
        return identity.metadata(request.headers());
    }
    if request.method() == axum::http::Method::POST
        && request.uri().path() == identity_routes::VERIFY_PATH
    {
        return identity
            .verify(&state.auth, &state.node, state.sessions.as_ref(), request)
            .await;
    }
    StatusCode::METHOD_NOT_ALLOWED.into_response()
}

async fn api_route(state: &AppState, mut request: Request<Body>) -> Response {
    if let Some(sessions) = state.sessions.as_ref()
        && let Err(status) = sessions.prepare_api(&mut request).await
    {
        return browser_sessions::session_failure(status);
    }
    forward_panel(state.api.as_ref(), request, ProxyKind::Api).await
}

async fn admin_route(state: &AppState, mut request: Request<Body>) -> Response {
    if let Some(sessions) = state.sessions.as_ref() {
        sessions.strip_gateway_cookies(request.headers_mut());
    }
    forward_panel(state.ui.as_ref(), request, ProxyKind::Ui).await
}

fn protected_resource_path(request: &Request<()>) -> Option<&str> {
    request
        .uri()
        .path()
        .strip_prefix("/.well-known/oauth-protected-resource")
}

async fn metadata_route(state: &AppState, request: Request<Body>) -> Response {
    // Metadata queries only require the URI and headers, never the request body.
    let request = request.map(|_| ());
    let Some(path) = protected_resource_path(&request) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if request.method() == axum::http::Method::GET
        && let Some(identity) = state.directory.lookup_identity(path).await
        && let Some(metadata) = state.auth.resource_metadata(&identity)
    {
        if let Err(status) = state.auth.validate_mcp_headers(request.headers()) {
            return status.into_response();
        }
        return axum::Json(metadata).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

fn blocked_route(state: &AppState, request: &Request<Body>) -> Option<Response> {
    let path = request.uri().path();
    if path.starts_with("/internal/") {
        return Some(StatusCode::NOT_FOUND.into_response());
    }
    if state.mode == GatewayMode::Public
        && let Err(status) = state.auth.validate_mcp_headers(request.headers())
    {
        return Some(status.into_response());
    }
    if path == "/admin/api" || path.starts_with("/admin/api/") || path == "/api/identity/config" {
        return Some(StatusCode::NOT_FOUND.into_response());
    }
    None
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PublicRoute {
    Browser,
    Api,
    Admin,
    Metadata,
    Mcp,
    Missing,
}

fn endpoint_path(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

fn public_route(request: &Request<Body>) -> PublicRoute {
    if browser_sessions::BrowserSessions::is_route(request.uri()) {
        return PublicRoute::Browser;
    }
    match request.uri().path() {
        path if endpoint_path(path, "/api") => PublicRoute::Api,
        path if endpoint_path(path, "/admin") => PublicRoute::Admin,
        path if path.starts_with("/.well-known/oauth-protected-resource") => PublicRoute::Metadata,
        path if path != "/mcp" && path.ends_with("/mcp") => PublicRoute::Mcp,
        _ => PublicRoute::Missing,
    }
}

async fn forward_request(state: &AppState, request: Request<Body>) -> Response {
    match public_route(&request) {
        PublicRoute::Browser => match state.sessions.as_ref() {
            Some(sessions) => sessions.route(request).await,
            None => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        },
        PublicRoute::Api => api_route(state, request).await,
        PublicRoute::Admin => admin_route(state, request).await,
        PublicRoute::Metadata => metadata_route(state, request).await,
        PublicRoute::Mcp => mcp_route::route(state, request).await,
        PublicRoute::Missing => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn handle(State(state): State<Arc<AppState>>, request: Request<Body>) -> Response {
    match request.uri().path() {
        identity_routes::METADATA_PATH | identity_routes::VERIFY_PATH => {
            return identity_route(&state, request).await;
        }
        "/internal/audit/v1/detail" | "/internal/audit/v1/actors" => {
            return call_detail::route(&state, request).await;
        }
        "/internal/audit/v1/recent" | "/internal/audit/v1/events" => {
            return audit::route(&state, request).await;
        }
        _ => {}
    }
    if let Some(rejected) = blocked_route(&state, &request) {
        return rejected;
    }
    forward_request(&state, request).await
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
        telemetry.record(RequestTelemetry {
            route,
            status: response.status().as_u16(),
            started,
            failure: response.extensions().get::<ProxyFailure>().copied(),
            phases: response.extensions().get::<McpPhases>().copied(),
        });
    }
    response
}

pub(crate) fn app(state: AppState) -> Router {
    let telemetry = state.telemetry.clone();
    Router::new()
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

#[cfg(test)]
mod routing_contracts {
    use super::*;

    #[test]
    fn public_fallback_routes_preserve_canonical_targets() {
        for (path, expected) in [
            ("/api", PublicRoute::Api),
            ("/api/telemetry", PublicRoute::Api),
            ("/admin", PublicRoute::Admin),
            ("/admin/dashboard", PublicRoute::Admin),
            (
                "/.well-known/oauth-protected-resource/svc/github/mcp",
                PublicRoute::Metadata,
            ),
            ("/svc/github/mcp", PublicRoute::Mcp),
            ("/mcp", PublicRoute::Missing),
            ("/", PublicRoute::Missing),
        ] {
            let request = Request::builder().uri(path).body(Body::empty()).unwrap();
            assert_eq!(public_route(&request), expected, "{path}");
        }
    }
}
