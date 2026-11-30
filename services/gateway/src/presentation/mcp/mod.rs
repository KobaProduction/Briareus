//! One MCP surface per discovered service identity.
mod facade;
mod session;
use crate::infrastructure::{mcp_backend::BackendPool, mcp_policy::McpPolicy};
use axum::{body::Body, http::Request, response::Response};
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use briareus_service_discovery_rs::ServiceIdentity;
use facade::ProviderFacade;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use session::SessionBoundary;
use std::{collections::HashMap, io, sync::Arc};
use tokio::sync::Mutex;
type ProviderHttp = StreamableHttpService<ProviderFacade, LocalSessionManager>;

struct ProviderSurface {
    identity: ServiceIdentity,
    backend_url: String,
    http: ProviderHttp,
    boundary: Arc<SessionBoundary>,
}

#[derive(Clone)]
pub struct McpGateway {
    inner: Arc<Mutex<HashMap<String, ProviderSurface>>>,
    allowed_hosts: Arc<Vec<String>>,
    allowed_origins: Arc<Vec<String>>,
    policy: McpPolicy,
}

impl McpGateway {
    pub fn new(public_host: Option<&str>, public_origin: Option<&str>, policy: McpPolicy) -> Self {
        // The public OIDC origin is the single authority for transport Host
        // and Origin checks. Never reintroduce independent wildcard env lists.
        let allowed_hosts = public_host.map_or_else(
            || vec!["localhost:*".into(), "127.0.0.1:*".into()],
            |host| vec![host.to_owned()],
        );
        let allowed_origins = public_origin.map_or_else(
            || vec!["http://localhost:*".into(), "http://127.0.0.1:*".into()],
            |origin| vec![origin.to_owned()],
        );
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            allowed_hosts: Arc::new(allowed_hosts),
            allowed_origins: Arc::new(allowed_origins),
            policy,
        }
    }

    pub async fn handle(
        &self,
        service: ServiceIdentity,
        backend_url: String,
        principal: &VerifiedPrincipal,
        request: Request<Body>,
    ) -> Response {
        let (http_service, boundary) = {
            let mut surfaces = self.inner.lock().await;
            // Dynamic service discovery can change provider identity or origin.
            // Reuse a backend pool only for an *identical* service route and target;
            // a new target owns a fresh frontend session manager and backend pool.
            let changed = surfaces.get(&service.id).is_none_or(|surface| {
                surface.identity != service || surface.backend_url != backend_url
            });
            if changed {
                let handler = ProviderFacade {
                    service: service.clone(),
                    backend: BackendPool::new(backend_url.clone(), self.policy.clone()),
                };
                let config = StreamableHttpServerConfig::default()
                    .with_allowed_hosts(self.allowed_hosts.iter().cloned())
                    .with_allowed_origins(self.allowed_origins.iter().cloned())
                    .with_legacy_session_mode(true)
                    .with_json_response(true);
                let boundary = Arc::new(SessionBoundary::new());
                let http = StreamableHttpService::new(
                    move || Ok::<_, io::Error>(handler.clone()),
                    boundary.manager.clone(),
                    config,
                );
                surfaces.insert(
                    service.id.clone(),
                    ProviderSurface {
                        identity: service.clone(),
                        backend_url,
                        http,
                        boundary,
                    },
                );
            }
            let surface = surfaces.get(&service.id).expect("new surface inserted");
            (surface.http.clone(), surface.boundary.clone())
        };
        boundary.dispatch(http_service, principal, request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[tokio::test]
    async fn service_origin_change_replaces_cached_frontend_and_backend() {
        let gateway = McpGateway::new(None, None, McpPolicy::default());
        let principal = VerifiedPrincipal {
            subject: "synthetic-user".into(),
            username: "user".into(),
            display_name: "User".into(),
            client_id: "synthetic-client".into(),
            roles: vec!["node".into()],
            expires_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 60,
            scopes: vec![],
        };
        for (expected_url, expected_name) in [
            ("http://127.0.0.1:12345/mcp", "GitHub"),
            ("http://127.0.0.1:12346/mcp", "GitHub"),
            ("http://127.0.0.1:12346/mcp", "GitHub Updated"),
        ] {
            let service = ServiceIdentity::new("github", expected_name, "svc").unwrap();
            let request = Request::builder().uri("/mcp").body(Body::empty()).unwrap();
            let _ = gateway
                .handle(service, expected_url.to_owned(), &principal, request)
                .await;
            let surfaces = gateway.inner.lock().await;
            let recorded = surfaces.get("github").unwrap();
            assert_eq!(recorded.backend_url, expected_url);
            assert_eq!(recorded.identity.name, expected_name);
            assert_eq!(surfaces.len(), 1);
        }
    }
}
