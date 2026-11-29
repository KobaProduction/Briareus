//! Native Gateway with explicit test, local-container and public launch boundaries.
//! Public rollout still requires independent operational acceptance.
mod auth;
mod browser_sessions;
mod browser_sockets;
mod discovery;
mod identity_routes;
mod mcp;
mod mcp_policy;
mod node_registration;
mod proxy;
mod runtime_mode;

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use serde_json::json;
use std::{env, net::SocketAddr, sync::Arc, time::Duration};

use auth::ShadowOidc;
use briareus_service_discovery_rs::ServiceIdentity;
use discovery::GatewayDirectory;
use mcp::McpGateway;
use proxy::{Proxy, ProxyKind};
use runtime_mode::{GatewayMode, RuntimeConfig};

#[derive(Clone)]
struct AppState {
    mode: GatewayMode,
    node: String,
    commit: String,
    api: Proxy,
    ui: Proxy,
    auth: ShadowOidc,
    identity: Option<identity_routes::IdentityRoutes>,
    sessions: Option<browser_sessions::BrowserSessions>,
    directory: GatewayDirectory,
    mcp: McpGateway,
}

async fn health(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    axum::Json(json!({"status":"ok", "node":state.node, "commit":state.commit}))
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
    if browser_sessions::BrowserSessions::is_route(path) {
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
        return state.api.forward(request, ProxyKind::Api).await;
    }
    if path == "/admin" || path.starts_with("/admin/") {
        if let Some(sessions) = state.sessions.as_ref() {
            sessions.strip_gateway_cookies(request.headers_mut());
        }
        return state.ui.forward(request, ProxyKind::Ui).await;
    }
    if let Some(path) = path.strip_prefix("/.well-known/oauth-protected-resource") {
        if request.method() == axum::http::Method::GET
            && let Some(service) = state.directory.lookup(path).await
            && let Some(metadata) = state.auth.resource_metadata(&service.identity)
        {
            if let Err(status) = state.auth.validate_mcp_headers(request.headers()) {
                return status.into_response();
            }
            return axum::Json(metadata).into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    }
    if path.ends_with("/mcp") && path != "/mcp" {
        let Some(service) = state.directory.lookup(path).await else {
            return StatusCode::NOT_FOUND.into_response();
        };
        if let Err(status) = state.auth.validate_mcp_headers(request.headers()) {
            return status.into_response();
        }
        if state.directory.discovery_configured() && !service.connected {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(json!({
                    "code": "service_unavailable", "service": service.identity.id,
                })),
            )
                .into_response();
        }
        // Every MCP HTTP request is authenticated *before* any session lookup.
        let token = auth::bearer_token(request.headers());
        let bearer_present = request.headers().contains_key(header::AUTHORIZATION);
        let challenge = state
            .auth
            .challenge(&service.identity, bearer_present)
            .and_then(|raw| header::HeaderValue::from_str(&raw).ok())
            .unwrap_or_else(|| header::HeaderValue::from_static("Bearer"));
        let mut response = if let (Some(verifier), Some(token)) =
            (state.auth.verifier.as_ref(), token)
            && !token.starts_with(browser_sessions::TICKET_PREFIX)
            && let Ok(principal) = verifier.verify(token).await
        {
            let backend_url = state.directory.backend_mcp_url(&service.identity);
            state
                .mcp
                .handle(service.identity, backend_url, &principal, request)
                .await
        } else {
            StatusCode::UNAUTHORIZED.into_response()
        };
        if response.status() == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, challenge);
        }
        return response;
    }
    StatusCode::NOT_FOUND.into_response()
}

fn app(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/realtime", get(browser_sockets::realtime))
        .route("/api/browser/operator/ws", get(browser_sockets::operator))
        .route(
            "/api/browser/cdp/page/{target_id}",
            get(browser_sockets::cdp),
        )
        .fallback(any(handle))
        .with_state(Arc::new(state))
}

fn source_commit(read: impl Fn(&str) -> Option<String>) -> String {
    read("SOURCE_COMMIT")
        .filter(|value| !value.trim().is_empty())
        .or_else(|| read("BUILD_SHA").filter(|value| !value.trim().is_empty()))
        .unwrap_or_else(|| "unknown".into())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = RuntimeConfig::from_env()?;
    let mode = config.mode;
    let node = config.node;
    let api = Proxy::new(&config.api, "control-panel-api")?;
    let ui = Proxy::new(&config.ui, "control-panel-ui")?;
    let auth = ShadowOidc::from_env(&node)?;
    if mode != GatewayMode::LocalShadow {
        anyhow::ensure!(
            auth.verifier.is_some(),
            "Deployed Gateway requires OIDC verifier"
        );
    }
    let _websocket_limit = browser_sockets::websocket_limit()?;
    let catalog: Vec<ServiceIdentity> = serde_json::from_str(include_str!("../catalog.json"))?;
    anyhow::ensure!(
        !catalog.is_empty()
            && catalog.iter().all(|entry| {
                ServiceIdentity::new(&entry.id, &entry.name, &entry.group).is_ok()
            }),
        "Invalid static Gateway catalog"
    );
    let directory = GatewayDirectory::from_env(catalog)?;
    let (identity, sessions) = if let Ok(service_token) = env::var("BRIAREUS_SERVICE_TOKEN") {
        let issuer = auth
            .issuer()
            .ok_or_else(|| anyhow::anyhow!("OIDC issuer required"))?;
        let origin = auth
            .public_origin()
            .ok_or_else(|| anyhow::anyhow!("Public origin required"))?;
        let host = auth
            .public_host()
            .ok_or_else(|| anyhow::anyhow!("Public host required"))?;
        let client_id = env::var("OIDC_CLIENT_ID")
            .map_err(|_| anyhow::anyhow!("OIDC_CLIENT_ID is required"))?;
        let client_secret = env::var("OIDC_CLIENT_SECRET")
            .map_err(|_| anyhow::anyhow!("OIDC_CLIENT_SECRET is required"))?;
        let verifier = auth
            .verifier
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OIDC verifier required"))?;
        anyhow::ensure!(
            Some(client_id.as_str()) != auth.audience(),
            "OIDC client and API audience must be independent"
        );
        let client = briareus_gateway_rust::oidc_client::GatewayOidcClient::discover(
            issuer,
            &client_id,
            &client_secret,
            &format!("{origin}{}", browser_sessions::CALLBACK),
            auth.scopes(),
            verifier.clone(),
        )
        .await?;
        (
            Some(identity_routes::IdentityRoutes::new(
                &auth,
                &node,
                service_token,
            )?),
            Some(browser_sessions::BrowserSessions::new(
                client,
                origin.to_owned(),
                host.to_owned(),
                issuer.to_owned(),
            )),
        )
    } else {
        (None, None)
    };
    if mode != GatewayMode::LocalShadow {
        anyhow::ensure!(
            identity.is_some() && sessions.is_some(),
            "Deployed Gateway requires private identity and browser sessions"
        );
    }
    if mode != GatewayMode::LocalShadow
        || env::var_os("MACHINE_OAUTH_CLIENT_ID").is_some()
        || env::var_os("MACHINE_OAUTH_CLIENT_SECRET").is_some()
    {
        let machine_id = env::var("MACHINE_OAUTH_CLIENT_ID")
            .map_err(|_| anyhow::anyhow!("MACHINE_OAUTH_CLIENT_ID is required"))?;
        let machine_secret = env::var("MACHINE_OAUTH_CLIENT_SECRET")
            .map_err(|_| anyhow::anyhow!("MACHINE_OAUTH_CLIENT_SECRET is required"))?;
        anyhow::ensure!(
            machine_id != env::var("OIDC_CLIENT_ID").unwrap_or_default(),
            "Machine and human/resource registrations must be distinct"
        );
        let issuer = auth
            .issuer()
            .ok_or_else(|| anyhow::anyhow!("OIDC issuer required"))?;
        let machine = briareus_gateway_rust::oidc_client::ServiceAccountClient::discover(
            issuer,
            &machine_id,
            &machine_secret,
            node_registration::machine_scopes(),
        )
        .await?;
        let token = machine.access_token().await?;
        node_registration::ensure_node_role(
            issuer,
            auth.audience()
                .ok_or_else(|| anyhow::anyhow!("OIDC audience required"))?,
            &node,
            token.secret(),
        )
        .await?;
    }
    let policy = match env::var("BRIAREUS_SERVICE_TOKEN") {
        Ok(token) => mcp_policy::McpPolicy::new(&config.api, &token)?,
        Err(_) => mcp_policy::McpPolicy::default(),
    };
    let mcp = McpGateway::new(auth.public_host(), auth.public_origin(), policy);
    let state = AppState {
        mode,
        directory,
        mcp,
        node,
        auth,
        identity,
        sessions,
        commit: source_commit(|key| env::var(key).ok()),
        api,
        ui,
    };
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(config.ip, config.port)).await?;
    let (shutdown, notification) = tokio::sync::oneshot::channel();
    let server = axum::serve(listener, app(state))
        .with_graceful_shutdown(async move {
            let _ = notification.await;
        })
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => result?,
        _ = shutdown_signal() => {
            let _ = shutdown.send(());
            // The Compose stop grace is 25 seconds. Do not retain an open
            // SSE response indefinitely and force the orchestrator to SIGKILL.
            match tokio::time::timeout(Duration::from_secs(20), &mut server).await {
                Ok(result) => result?,
                Err(_) => eprintln!("Gateway shutdown drain deadline elapsed"),
            }
        }
    }
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[cfg(test)]
mod revision_tests {
    use super::source_commit;

    #[test]
    fn deployed_commit_comes_from_coolify_source_revision() {
        assert_eq!(
            source_commit(|key| match key {
                "SOURCE_COMMIT" => Some("deployed-sha".into()),
                "BUILD_SHA" => Some("fixture-sha".into()),
                _ => None,
            }),
            "deployed-sha"
        );
        assert_eq!(
            source_commit(|key| (key == "BUILD_SHA").then(|| "fixture-sha".into())),
            "fixture-sha"
        );
        assert_eq!(source_commit(|_| None), "unknown");
    }
}
