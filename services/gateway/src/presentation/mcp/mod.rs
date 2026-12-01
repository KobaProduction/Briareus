//! Authenticated HTTP transport to a Hand. No MCP SDK, handshake, JSON-RPC
//! interpretation or protocol translation lives here.
mod session;
use crate::{
    application::mcp_session::{SessionOwner, token_deadline},
    infrastructure::{mcp_policy::McpPolicy, telemetry::ProxyFailure},
};
use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use briareus_service_discovery_rs::ServiceIdentity;
use futures_util::StreamExt;
use session::SessionBoundary;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{Mutex, Semaphore},
    time::Instant,
};
use url::Url;

const SESSION_HEADER: &str = "mcp-session-id";
const MAX_IN_FLIGHT: usize = 512;
const MAX_SURFACES: usize = 1024;

struct ProviderSurface {
    identity: ServiceIdentity,
    backend_url: String,
    boundary: Arc<SessionBoundary>,
}

#[derive(Clone)]
pub struct McpGateway {
    inner: Arc<Mutex<HashMap<String, ProviderSurface>>>,
    client: reqwest::Client,
    policy: McpPolicy,
    in_flight: Arc<Semaphore>,
}

fn failure(status: StatusCode, reason: ProxyFailure) -> Response {
    let mut response = (status, "Hand HTTP transport unavailable").into_response();
    response.extensions_mut().insert(reason);
    response
}

fn transport_header(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "accept"
            | "content-type"
            | "content-encoding"
            | "cache-control"
            | "last-event-id"
            | "retry-after"
            | "vary"
    ) || name.as_str().starts_with("mcp-")
}

fn nominated_connection_header(headers: &HeaderMap, name: &HeaderName) -> bool {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| part.trim().eq_ignore_ascii_case(name.as_str()))
}

fn transport_headers(source: &HeaderMap) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in source {
        if transport_header(name) && !nominated_connection_header(source, name) {
            headers.append(name, value.clone());
        }
    }
    headers
}

fn backend_target(raw: &str, query: Option<&str>) -> Option<Url> {
    let mut target = Url::parse(raw).ok()?;
    if !matches!(target.scheme(), "http" | "https")
        || target.host().is_none()
        || !target.username().is_empty()
        || target.password().is_some()
        || target.query().is_some()
        || target.fragment().is_some()
        || target.path() != "/mcp"
    {
        return None;
    }
    target.set_query(query);
    Some(target)
}

impl McpGateway {
    pub fn new(policy: McpPolicy) -> anyhow::Result<Self> {
        Ok(Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(3))
                .pool_max_idle_per_host(16)
                .build()?,
            policy,
            in_flight: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
        })
    }

    async fn boundary(
        &self,
        service: ServiceIdentity,
        backend_url: &str,
    ) -> Option<Arc<SessionBoundary>> {
        let mut surfaces = self.inner.lock().await;
        let changed = surfaces.get(&service.id).is_none_or(|surface| {
            surface.identity != service || surface.backend_url != backend_url
        });
        if changed {
            if !surfaces.contains_key(&service.id) && surfaces.len() >= MAX_SURFACES {
                return None;
            }
            if let Some(old) = surfaces.remove(&service.id) {
                old.boundary.invalidate();
            }
            surfaces.insert(
                service.id.clone(),
                ProviderSurface {
                    identity: service.clone(),
                    backend_url: backend_url.to_owned(),
                    boundary: Arc::new(SessionBoundary::new()),
                },
            );
        }
        surfaces
            .get(&service.id)
            .map(|surface| surface.boundary.clone())
    }

    pub async fn handle(
        &self,
        service: ServiceIdentity,
        backend_url: String,
        principal: &VerifiedPrincipal,
        request: Request<Body>,
    ) -> Response {
        let Some(owner) = SessionOwner::from_principal(principal) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        let Some(authority_deadline) = token_deadline(principal.expires_at) else {
            return StatusCode::UNAUTHORIZED.into_response();
        };
        let method = request.method().clone();
        if !matches!(method, Method::POST | Method::GET | Method::DELETE) {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let Ok(permit) = self.in_flight.clone().try_acquire_owned() else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let session = match session::session_id(request.headers()) {
            Ok(id) => id,
            Err(status) => return status.into_response(),
        };
        // Connection-nominated session IDs must not vanish between admission and forwarding.
        if session.is_some()
            && nominated_connection_header(
                request.headers(),
                &HeaderName::from_static(SESSION_HEADER),
            )
        {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let Some(target) = backend_target(&backend_url, request.uri().query()) else {
            return failure(StatusCode::BAD_GATEWAY, ProxyFailure::ResponseBuild);
        };
        let Some(boundary) = self.boundary(service, &backend_url).await else {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        };
        let admission = match boundary.admit(session.as_deref(), &owner, &method) {
            Ok(admission) => admission,
            Err(status) => return status.into_response(),
        };
        let seconds = match tokio::time::timeout_at(
            authority_deadline,
            self.policy.transport_timeout_seconds(),
        )
        .await
        {
            Ok(Ok(seconds)) => seconds,
            Ok(Err(_)) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
            Err(_) => return StatusCode::UNAUTHORIZED.into_response(),
        };
        // A transport policy is not a JSON-RPC method classifier. GET SSE is
        // long-lived; POST receives the configured nonzero call deadline.
        let request_deadline = if method == Method::POST && seconds != 0 {
            authority_deadline.min(Instant::now() + Duration::from_secs(seconds))
        } else {
            authority_deadline
        };
        let header_deadline = if method == Method::POST {
            request_deadline
        } else {
            request_deadline.min(Instant::now() + Duration::from_secs(30))
        };
        let (parts, body) = request.into_parts();
        let outbound = self
            .client
            .request(method.clone(), target)
            .headers(transport_headers(&parts.headers))
            .body(reqwest::Body::wrap_stream(body.into_data_stream()));
        let result = tokio::select! {
            biased;
            _=boundary.invalidated()=>return StatusCode::SERVICE_UNAVAILABLE.into_response(),
            result=tokio::time::timeout_at(header_deadline,outbound.send())=>result,
        };
        let upstream = match result {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                return failure(
                    StatusCode::BAD_GATEWAY,
                    if error.is_connect() {
                        ProxyFailure::Connect
                    } else {
                        ProxyFailure::Transport
                    },
                );
            }
            Err(_) => {
                return if Instant::now() >= authority_deadline {
                    StatusCode::UNAUTHORIZED.into_response()
                } else {
                    failure(StatusCode::GATEWAY_TIMEOUT, ProxyFailure::Timeout)
                };
            }
        };
        if Instant::now() >= authority_deadline {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let status = upstream.status();
        if status.is_redirection() {
            return failure(StatusCode::BAD_GATEWAY, ProxyFailure::Transport);
        }
        let returned = match session::session_id(upstream.headers()) {
            Ok(id) => id,
            Err(_) => return failure(StatusCode::BAD_GATEWAY, ProxyFailure::ResponseBuild),
        };
        if returned.is_some()
            && nominated_connection_header(
                upstream.headers(),
                &HeaderName::from_static(SESSION_HEADER),
            )
        {
            return failure(StatusCode::BAD_GATEWAY, ProxyFailure::ResponseBuild);
        }
        if let Err(status) = admission.complete(status, returned.as_deref(), &method) {
            return status.into_response();
        }
        let headers = transport_headers(upstream.headers());
        // Owning the semaphore and transport in the response stream bounds
        // concurrent streams, propagates backpressure and drops on disconnect.
        let stream = futures_util::stream::unfold(
            (Box::pin(upstream.bytes_stream()), boundary, permit),
            move |(mut stream, boundary, permit)| async move {
                let chunk = tokio::select! {
                    biased;
                    _=tokio::time::sleep_until(request_deadline)=>return None,
                    _=boundary.invalidated()=>return None,
                    chunk=stream.next()=>chunk,
                };
                chunk.map(|chunk| (chunk, (stream, boundary, permit)))
            },
        );
        let mut response = Response::new(Body::from_stream(stream));
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        response
    }
}

#[cfg(test)]
mod tests;
