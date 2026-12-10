//! Authenticated HTTP transport to a Hand. No MCP SDK, handshake, session
//! ownership or protocol translation lives here. Bounded passive observation of
//! tool call envelopes is separate from the byte-preserving relay.
mod audit;
mod journal;
mod result_stream;
mod session;
use crate::{
    application::mcp_session::{SessionOwner, token_deadline},
    infrastructure::telemetry::{GatewayTelemetry, ProxyFailure},
};
use audit::AuditTap;
use axum::{
    body::Body,
    http::{HeaderMap, HeaderName, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use briareus_service_discovery_rs::ServiceIdentity;
use briareus_skills_contracts::{SKILLS_IDENTITY_HEADER, SkillsIdentityKey};
use futures_util::StreamExt;
use journal::{AuditJournal, AuditTicket};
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
pub(crate) const AUDIT_MAX_BYTES: u64 = journal::MAX_BYTES;

struct ProviderSurface {
    identity: ServiceIdentity,
    backend_url: String,
    boundary: Arc<SessionBoundary>,
}

#[derive(Clone)]
pub struct McpGateway {
    inner: Arc<Mutex<HashMap<String, ProviderSurface>>>,
    client: reqwest::Client,
    in_flight: Arc<Semaphore>,
    skills_identity: Option<SkillsIdentityKey>,
    audit_telemetry: GatewayTelemetry,
    audit_journal: AuditJournal,
}

fn failure(status: StatusCode, reason: ProxyFailure) -> Response {
    let mut response = (status, "Hand HTTP transport unavailable").into_response();
    response.extensions_mut().insert(reason);
    response
}

// Retain the existing empty-body status responses for local admission errors.
fn status_failure(status: StatusCode, reason: ProxyFailure) -> Response {
    let mut response = status.into_response();
    response.extensions_mut().insert(reason);
    response
}

/// Errors returned before an upstream response stream exists still have an
/// authoritative HTTP result; do not mislabel these as client disconnects.
async fn finish_early_response(ticket: AuditTicket, response: Response) -> Response {
    if ticket
        .complete(response.status().as_u16(), None)
        .await
        .is_err()
    {
        eprintln!("Gateway durable MCP audit failed to record early HTTP response");
    }
    response
}

fn inspected_request_stream(
    body: Body,
    observer: Option<Arc<std::sync::Mutex<audit::Observer>>>,
    journal: AuditJournal,
    id: u64,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Send {
    futures_util::stream::unfold(
        (Box::pin(body.into_data_stream()), observer, journal, id),
        |(mut input, observer, journal, id)| async move {
            match input.next().await {
                Some(item) => {
                    if let (Some(probe), Ok(bytes)) = (&observer, &item)
                        && let Ok(mut probe) = probe.lock()
                    {
                        probe.request_chunk(bytes);
                    }
                    Some((item, (input, observer, journal, id)))
                }
                None => {
                    let tool = observer.as_ref().and_then(|shared| {
                        let mut probe = shared.lock().ok()?;
                        probe.request_complete();
                        probe.tool_name()
                    });
                    if let Some(tool) = tool
                        && journal.identify(id, tool).await.is_err()
                    {
                        let error =
                            std::io::Error::other("Gateway audit tool identification failed");
                        return Some((Err(axum::Error::new(error)), (input, None, journal, id)));
                    }
                    None
                }
            }
        },
    )
}

async fn relay_inspection(
    chunk: &Option<Result<axum::body::Bytes, reqwest::Error>>,
    audit: &mut Option<AuditTap>,
    boundary: &SessionBoundary,
    deadline: Instant,
) -> bool {
    let Some(tap) = audit.as_mut() else {
        return true;
    };
    match chunk {
        Some(item) => tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => false,
            _ = boundary.invalidated() => false,
            _ = tap.observe(item) => true,
        },
        None => {
            tap.completed();
            true
        }
    }
}

async fn finish_relay_audit(
    ticket: Option<AuditTicket>,
    audit: &mut Option<AuditTap>,
    status: StatusCode,
) {
    let Some(ticket) = ticket else { return };
    let observation = match audit.as_mut() {
        Some(tap) => tap.snapshot().await,
        None => None,
    };
    if ticket.complete(status.as_u16(), observation).await.is_err() {
        eprintln!(
            "Gateway durable MCP audit completion failed; subsequent writes may be unavailable"
        );
    }
}

fn observed_response_stream(
    upstream: reqwest::Response,
    boundary: Arc<SessionBoundary>,
    permit: tokio::sync::OwnedSemaphorePermit,
    audit: Option<AuditTap>,
    ticket: AuditTicket,
    deadline: Instant,
    status: StatusCode,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, reqwest::Error>> + Send {
    futures_util::stream::unfold(
        (
            Box::pin(upstream.bytes_stream()),
            boundary,
            permit,
            audit,
            Some(ticket),
        ),
        move |(mut input, boundary, permit, mut audit, mut ticket)| async move {
            let chunk = tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => return None,
                _ = boundary.invalidated() => return None,
                chunk = input.next() => chunk,
            };
            if !relay_inspection(&chunk, &mut audit, &boundary, deadline).await {
                return None;
            }
            if chunk.is_none() {
                finish_relay_audit(ticket.take(), &mut audit, status).await;
            }
            chunk.map(|value| (value, (input, boundary, permit, audit, ticket)))
        },
    )
}

fn session_failure(status: StatusCode) -> Response {
    match status {
        StatusCode::SERVICE_UNAVAILABLE => {
            status_failure(status, ProxyFailure::McpSessionUnavailable)
        }
        StatusCode::BAD_GATEWAY => status_failure(status, ProxyFailure::McpSessionConflict),
        _ => status.into_response(),
    }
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
    pub fn new(root: &std::path::Path, cap: u64) -> anyhow::Result<Self> {
        let audit_journal = AuditJournal::open(root, cap)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .retry(reqwest::retry::never())
                .connect_timeout(Duration::from_secs(3))
                .pool_max_idle_per_host(16)
                .build()?,
            in_flight: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
            skills_identity: None,
            audit_telemetry: GatewayTelemetry::default(),
            audit_journal,
        })
    }

    pub fn with_skills_identity(mut self, key: SkillsIdentityKey) -> Self {
        self.skills_identity = Some(key);
        self
    }

    pub fn with_audit_telemetry(mut self, telemetry: GatewayTelemetry) -> Self {
        self.audit_telemetry = telemetry;
        self
    }

    fn skills_context(
        &self,
        service: &ServiceIdentity,
        target: &Url,
        method: &Method,
        principal: &VerifiedPrincipal,
    ) -> Option<String> {
        // The public transport allowlist never forwards client-supplied identity headers.
        // Only the canonical private Skills Manager receives a new verified assertion.
        if service.id == "skills-manager"
            && target.scheme() == "http"
            && target.host_str() == Some("skills-manager-mcp-hand")
            && target.port_or_known_default() == Some(8000)
            && *method == Method::POST
        {
            self.skills_identity.as_ref().and_then(|key| {
                key.issue(
                    &principal.subject,
                    &principal.client_id,
                    &principal.display_name,
                    principal.expires_at,
                )
            })
        } else {
            None
        }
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

    pub async fn audit_recent(
        &self,
        before: Option<u64>,
        limit: usize,
    ) -> Result<serde_json::Value, ()> {
        self.audit_journal
            .recent(before, limit)
            .await
            .map_err(|_| ())
    }

    pub async fn audit_page(&self, cursor: u64, limit: usize) -> Result<serde_json::Value, ()> {
        self.audit_journal.page(cursor, limit).await.map_err(|_| ())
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
            return status_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                ProxyFailure::McpExchangeCapacity,
            );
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
        let skills_context = self.skills_context(&service, &target, &method, principal);
        let service_id = service.id.clone();
        let Some(boundary) = self.boundary(service, &backend_url).await else {
            return status_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                ProxyFailure::McpSurfaceCapacity,
            );
        };
        let admission = match boundary.admit(session.as_deref(), &owner, &method) {
            Ok(admission) => admission,
            Err(status) => return session_failure(status),
        };
        // Journal admission is a hard prerequisite for every forwarded MCP
        // exchange. Control Panel availability never participates.
        let ticket = match self
            .audit_journal
            .begin(&service_id, principal, &method)
            .await
        {
            Ok(ticket) => ticket,
            Err(_) => {
                return status_failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ProxyFailure::McpAuditUnavailable,
                );
            }
        };
        // A Hand owns tool execution deadlines. Only transport header
        // deadlines and the admitting token's expiry belong here.
        let request_deadline = authority_deadline;
        let header_deadline = if method == Method::POST {
            authority_deadline
        } else {
            authority_deadline.min(Instant::now() + Duration::from_secs(30))
        };
        let (parts, body) = request.into_parts();
        // Inspect only JSON POST tool calls; other methods stay opaque.
        let mut audit = if method == Method::POST
            && parts
                .headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| {
                    v.split(";")
                        .next()
                        .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
                })
            && !parts.headers.contains_key(header::CONTENT_ENCODING)
        {
            Some(AuditTap::new(self.audit_telemetry.clone(), service_id))
        } else {
            None
        };
        let request_stream = inspected_request_stream(
            body,
            audit.as_ref().map(AuditTap::observer),
            self.audit_journal.clone(),
            ticket.id(),
        );
        let mut outbound = self
            .client
            .request(method.clone(), target)
            .headers(transport_headers(&parts.headers))
            .body(reqwest::Body::wrap_stream(request_stream));
        if let Some(context) = skills_context
            && let Ok(mut value) = axum::http::HeaderValue::from_str(&context)
        {
            value.set_sensitive(true);
            outbound = outbound.header(SKILLS_IDENTITY_HEADER, value);
        }
        let result = tokio::select! {
            biased;
            _=boundary.invalidated()=>return finish_early_response(ticket, status_failure(StatusCode::SERVICE_UNAVAILABLE, ProxyFailure::McpBoundaryInvalidated)).await,
            result=tokio::time::timeout_at(header_deadline,outbound.send())=>result,
        };
        let upstream = match result {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                return finish_early_response(
                    ticket,
                    failure(
                        StatusCode::BAD_GATEWAY,
                        if error.is_connect() {
                            ProxyFailure::Connect
                        } else {
                            ProxyFailure::Transport
                        },
                    ),
                )
                .await;
            }
            Err(_) => {
                return finish_early_response(
                    ticket,
                    if Instant::now() >= authority_deadline {
                        StatusCode::UNAUTHORIZED.into_response()
                    } else {
                        failure(StatusCode::GATEWAY_TIMEOUT, ProxyFailure::Timeout)
                    },
                )
                .await;
            }
        };
        if Instant::now() >= authority_deadline {
            return finish_early_response(ticket, StatusCode::UNAUTHORIZED.into_response()).await;
        }
        let status = upstream.status();
        if status.is_redirection() {
            return finish_early_response(
                ticket,
                failure(StatusCode::BAD_GATEWAY, ProxyFailure::Transport),
            )
            .await;
        }
        let returned = match session::session_id(upstream.headers()) {
            Ok(id) => id,
            Err(_) => {
                return finish_early_response(
                    ticket,
                    failure(StatusCode::BAD_GATEWAY, ProxyFailure::ResponseBuild),
                )
                .await;
            }
        };
        if returned.is_some()
            && nominated_connection_header(
                upstream.headers(),
                &HeaderName::from_static(SESSION_HEADER),
            )
        {
            return finish_early_response(
                ticket,
                failure(StatusCode::BAD_GATEWAY, ProxyFailure::ResponseBuild),
            )
            .await;
        }
        if let Err(status) = admission.complete(status, returned.as_deref(), &method) {
            return finish_early_response(ticket, session_failure(status)).await;
        }
        if let Some(tap) = audit.as_mut() {
            tap.response(
                status.as_u16(),
                upstream
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                upstream.headers().contains_key(header::CONTENT_ENCODING),
            );
        }
        let headers = transport_headers(upstream.headers());
        // The relay owns its admission permit, byte-preserving transport,
        // deadline and independent durable audit through EOF or disconnect.
        let stream = observed_response_stream(
            upstream,
            boundary,
            permit,
            audit,
            ticket,
            request_deadline,
            status,
        );
        let mut response = Response::new(Body::from_stream(stream));
        *response.status_mut() = status;
        *response.headers_mut() = headers;
        if status.is_server_error() {
            response.extensions_mut().insert(ProxyFailure::UpstreamHttp);
        }
        response
    }
}

#[cfg(all(test, unix))]
#[path = "../../../tests/support/native_hand_relay.rs"]
mod native_hands;
#[cfg(test)]
mod tests;
