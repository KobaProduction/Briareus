//! Authenticated HTTP transport to a Hand. No MCP SDK, handshake, session
//! ownership or protocol translation lives here. Bounded passive observation of
//! tool call envelopes is separate from the byte-preserving relay.
mod audit;
mod clickhouse;
mod detail;
mod detail_projection;
#[cfg(test)]
mod detail_tests;
mod journal;
pub(crate) use journal::search::Search;
mod journal_actor;
mod metrics;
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
use futures_util::StreamExt;
use journal::{AuditJournal, AuditTicket};
use session::{Admission, SessionBoundary};
use std::{collections::HashMap, pin::Pin, sync::Arc, time::Duration};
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

struct RequestAuthority {
    guidance: Option<header::HeaderValue>,
    owner: SessionOwner,
    method: Method,
    deadline: Instant,
}

#[derive(Clone, Copy)]
struct ExchangeDeadlines {
    authority: Instant,
    headers: Instant,
}

struct SurfaceRequest<'a> {
    service: ServiceIdentity,
    backend_url: &'a str,
    query: Option<&'a str>,
    session: Option<&'a str>,
    owner: &'a SessionOwner,
    method: &'a Method,
}

struct SurfaceAdmission {
    service_id: String,
    target: Url,
    boundary: Arc<SessionBoundary>,
    admission: Admission,
}

struct OutboundRequest {
    method: Method,
    target: Url,
    headers: HeaderMap,
    body: Body,
    observer: Option<Arc<std::sync::Mutex<audit::Observer>>>,
    journal: AuditJournal,
    ticket_id: u64,
}

struct ExchangeAdmission {
    authority: RequestAuthority,
    permit: tokio::sync::OwnedSemaphorePermit,
    surface: SurfaceAdmission,
    ticket: AuditTicket,
    deadlines: ExchangeDeadlines,
}

struct ExchangeInput {
    admission: ExchangeAdmission,
    parts: axum::http::request::Parts,
    body: Body,
}

struct AdmittedExchange {
    resources: ExchangeResources,
    outbound: reqwest::RequestBuilder,
}

struct ExchangeResources {
    method: Method,
    admission: Admission,
    relay: RelayResources,
}

struct RelayResources {
    boundary: Arc<SessionBoundary>,
    permit: tokio::sync::OwnedSemaphorePermit,
    ticket: AuditTicket,
    deadlines: ExchangeDeadlines,
    audit: Option<AuditTap>,
}

impl RelayResources {
    fn into_relay(mut self, status: StatusCode, upstream: &reqwest::Response) -> RelayState {
        observe_upstream_response(&mut self.audit, upstream);
        RelayState {
            boundary: self.boundary,
            permit: self.permit,
            audit: self.audit,
            ticket: self.ticket,
            deadline: self.deadlines.authority,
            status,
        }
    }
}

impl ExchangeResources {
    fn from_admission(admission: ExchangeAdmission, audit: Option<AuditTap>) -> Self {
        let ExchangeAdmission {
            authority,
            permit,
            surface,
            ticket,
            deadlines,
        } = admission;
        Self {
            method: authority.method,
            admission: surface.admission,
            relay: RelayResources {
                boundary: surface.boundary,
                permit,
                ticket,
                deadlines,
                audit,
            },
        }
    }

    fn complete(
        self,
        upstream: &reqwest::Response,
    ) -> Result<RelayState, (AuditTicket, Box<Response>)> {
        let Self {
            method,
            admission,
            relay,
        } = self;
        let status =
            match complete_exchange(admission, &method, upstream, relay.deadlines.authority) {
                Ok(status) => status,
                Err(response) => return Err((relay.ticket, response)),
            };
        Ok(relay.into_relay(status, upstream))
    }
}

impl ExchangeAdmission {
    fn new(
        authority: RequestAuthority,
        permit: tokio::sync::OwnedSemaphorePermit,
        surface: SurfaceAdmission,
        ticket: AuditTicket,
    ) -> Self {
        let deadlines = ExchangeDeadlines::new(&authority.method, authority.deadline);
        Self {
            authority,
            permit,
            surface,
            ticket,
            deadlines,
        }
    }

    fn into_exchange(
        self,
        audit: Option<AuditTap>,
        outbound: reqwest::RequestBuilder,
    ) -> AdmittedExchange {
        AdmittedExchange {
            resources: ExchangeResources::from_admission(self, audit),
            outbound,
        }
    }
}

impl AdmittedExchange {
    fn into_request(self) -> (ExchangeResources, reqwest::RequestBuilder) {
        (self.resources, self.outbound)
    }
}

type RequestObserver = Option<Arc<std::sync::Mutex<audit::Observer>>>;

struct RequestStreamState {
    input: Pin<Box<dyn futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Send>>,
    observer: RequestObserver,
    journal: AuditJournal,
    id: u64,
}

struct RelayStreamState {
    input:
        Pin<Box<dyn futures_util::Stream<Item = Result<axum::body::Bytes, reqwest::Error>> + Send>>,
    boundary: Arc<SessionBoundary>,
    _permit: tokio::sync::OwnedSemaphorePermit,
    audit: Option<AuditTap>,
    ticket: Option<AuditTicket>,
}

struct RelayState {
    boundary: Arc<SessionBoundary>,
    permit: tokio::sync::OwnedSemaphorePermit,
    audit: Option<AuditTap>,
    ticket: AuditTicket,
    deadline: Instant,
    status: StatusCode,
}

#[derive(Clone)]
pub struct McpGateway {
    inner: Arc<Mutex<HashMap<String, ProviderSurface>>>,
    client: reqwest::Client,
    in_flight: Arc<Semaphore>,
    audit_telemetry: GatewayTelemetry,
    audit_journal: AuditJournal,
    history_reads: Arc<Semaphore>,
    metrics_reader: Option<Arc<metrics::Reader>>,
    details: detail::DetailStore,
    guidance: Option<(Arc<str>, Arc<str>)>,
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

fn observe_request_chunk(
    observer: &RequestObserver,
    item: &Result<axum::body::Bytes, axum::Error>,
) {
    if let (Some(probe), Ok(bytes)) = (observer, item)
        && let Ok(mut probe) = probe.lock()
    {
        probe.request_chunk(bytes);
    }
}

async fn identify_request_tool(
    observer: &RequestObserver,
    journal: &AuditJournal,
    id: u64,
) -> Result<(), std::io::Error> {
    let tool = observer.as_ref().and_then(|shared| {
        let mut probe = shared.lock().ok()?;
        probe.request_complete();
        probe.tool_name()
    });
    if let Some(tool) = tool {
        journal
            .identify(id, tool)
            .await
            .map_err(|_| std::io::Error::other("Gateway audit tool identification failed"))?;
    }
    Ok(())
}

async fn request_stream_step(
    mut state: RequestStreamState,
) -> Option<(Result<axum::body::Bytes, axum::Error>, RequestStreamState)> {
    match state.input.next().await {
        Some(item) => {
            observe_request_chunk(&state.observer, &item);
            Some((item, state))
        }
        None => match identify_request_tool(&state.observer, &state.journal, state.id).await {
            Ok(()) => None,
            Err(error) => {
                state.observer = None;
                Some((Err(axum::Error::new(error)), state))
            }
        },
    }
}

fn inspected_request_stream(
    body: Body,
    observer: RequestObserver,
    journal: AuditJournal,
    id: u64,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Send {
    let state = RequestStreamState {
        input: Box::pin(body.into_data_stream()),
        observer,
        journal,
        id,
    };
    futures_util::stream::unfold(state, request_stream_step)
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

async fn relay_stream_step(
    mut state: RelayStreamState,
    deadline: Instant,
    status: StatusCode,
) -> Option<(Result<axum::body::Bytes, reqwest::Error>, RelayStreamState)> {
    let chunk = tokio::select! {
        biased;
        _ = tokio::time::sleep_until(deadline) => return None,
        _ = state.boundary.invalidated() => return None,
        chunk = state.input.next() => chunk,
    };
    if !relay_inspection(&chunk, &mut state.audit, &state.boundary, deadline).await {
        return None;
    }
    if chunk.is_none() {
        finish_relay_audit(state.ticket.take(), &mut state.audit, status).await;
    }
    chunk.map(|value| (value, state))
}

fn observed_response_stream(
    upstream: reqwest::Response,
    relay: RelayState,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, reqwest::Error>> + Send {
    let RelayState {
        boundary,
        permit,
        audit,
        ticket,
        deadline,
        status,
    } = relay;
    let state = RelayStreamState {
        input: Box::pin(upstream.bytes_stream()),
        boundary,
        _permit: permit,
        audit,
        ticket: Some(ticket),
    };
    futures_util::stream::unfold(state, move |state| async move {
        relay_stream_step(state, deadline, status).await
    })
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

fn request_authority(
    principal: &VerifiedPrincipal,
    method: &Method,
) -> Result<RequestAuthority, Box<Response>> {
    let owner = SessionOwner::from_principal(principal)
        .ok_or_else(|| Box::new(StatusCode::UNAUTHORIZED.into_response()))?;
    let deadline = token_deadline(principal.expires_at)
        .ok_or_else(|| Box::new(StatusCode::UNAUTHORIZED.into_response()))?;
    if !matches!(*method, Method::POST | Method::GET | Method::DELETE) {
        return Err(Box::new(StatusCode::METHOD_NOT_ALLOWED.into_response()));
    }
    Ok(RequestAuthority {
        guidance: None,
        owner,
        method: method.clone(),
        deadline,
    })
}

fn acquire_exchange_permit(
    gateway: &McpGateway,
) -> Result<tokio::sync::OwnedSemaphorePermit, Box<Response>> {
    gateway.in_flight.clone().try_acquire_owned().map_err(|_| {
        Box::new(status_failure(
            StatusCode::SERVICE_UNAVAILABLE,
            ProxyFailure::McpExchangeCapacity,
        ))
    })
}

fn request_session_id(headers: &HeaderMap) -> Result<Option<String>, Box<Response>> {
    let session =
        session::session_id(headers).map_err(|status| Box::new(status.into_response()))?;
    let name = HeaderName::from_static(SESSION_HEADER);
    if session.is_some() && nominated_connection_header(headers, &name) {
        return Err(Box::new(StatusCode::BAD_REQUEST.into_response()));
    }
    Ok(session)
}

impl ExchangeDeadlines {
    fn new(method: &Method, authority: Instant) -> Self {
        let headers = if method == Method::POST {
            authority
        } else {
            authority.min(Instant::now() + Duration::from_secs(30))
        };
        Self { authority, headers }
    }
}

fn inspect_request(method: &Method, headers: &HeaderMap) -> bool {
    method == Method::POST
        && headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
        && !headers.contains_key(header::CONTENT_ENCODING)
}

fn header_timeout_response(authority: Instant) -> Response {
    if Instant::now() >= authority {
        StatusCode::UNAUTHORIZED.into_response()
    } else {
        failure(StatusCode::GATEWAY_TIMEOUT, ProxyFailure::Timeout)
    }
}

fn upstream_transport_failure(error: reqwest::Error) -> Response {
    let reason = if error.is_connect() {
        ProxyFailure::Connect
    } else {
        ProxyFailure::Transport
    };
    failure(StatusCode::BAD_GATEWAY, reason)
}

fn returned_session(headers: &HeaderMap) -> Result<Option<String>, Box<Response>> {
    let returned = session::session_id(headers).map_err(|_| {
        Box::new(failure(
            StatusCode::BAD_GATEWAY,
            ProxyFailure::ResponseBuild,
        ))
    })?;
    let name = HeaderName::from_static(SESSION_HEADER);
    if returned.is_some() && nominated_connection_header(headers, &name) {
        return Err(Box::new(failure(
            StatusCode::BAD_GATEWAY,
            ProxyFailure::ResponseBuild,
        )));
    }
    Ok(returned)
}

fn validate_upstream_status(status: StatusCode) -> Result<(), Box<Response>> {
    if status.is_redirection() {
        return Err(Box::new(failure(
            StatusCode::BAD_GATEWAY,
            ProxyFailure::Transport,
        )));
    }
    Ok(())
}

fn complete_session_admission(
    admission: Admission,
    status: StatusCode,
    returned: Option<&str>,
    method: &Method,
) -> Result<(), Box<Response>> {
    admission
        .complete(status, returned, method)
        .map_err(|status| Box::new(session_failure(status)))
}

fn observe_upstream_response(audit: &mut Option<AuditTap>, upstream: &reqwest::Response) {
    if let Some(tap) = audit.as_mut() {
        tap.response(
            upstream.status().as_u16(),
            upstream
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            upstream.headers().contains_key(header::CONTENT_ENCODING),
        );
    }
}

fn relay_response(upstream: reqwest::Response, relay: RelayState) -> Response {
    let status = relay.status;
    let headers = transport_headers(upstream.headers());
    let stream = observed_response_stream(upstream, relay);
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    if status.is_server_error() {
        response.extensions_mut().insert(ProxyFailure::UpstreamHttp);
    }
    response
}

fn surface_changed(
    surfaces: &HashMap<String, ProviderSurface>,
    service: &ServiceIdentity,
    backend_url: &str,
) -> bool {
    surfaces
        .get(&service.id)
        .is_none_or(|surface| surface.identity != *service || surface.backend_url != backend_url)
}

fn replace_surface(
    surfaces: &mut HashMap<String, ProviderSurface>,
    service: ServiceIdentity,
    backend_url: &str,
) -> bool {
    if !surfaces.contains_key(&service.id) && surfaces.len() >= MAX_SURFACES {
        return false;
    }
    if let Some(previous) = surfaces.remove(&service.id) {
        previous.boundary.invalidate();
    }
    surfaces.insert(
        service.id.clone(),
        ProviderSurface {
            identity: service,
            backend_url: backend_url.to_owned(),
            boundary: Arc::new(SessionBoundary::new()),
        },
    );
    true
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
            audit_telemetry: GatewayTelemetry::default(),
            audit_journal,
            history_reads: Arc::new(Semaphore::new(2)),
            metrics_reader: None,
            details: Default::default(),
            guidance: None,
        })
    }

    pub(crate) fn with_guidance(mut self, credentials: Option<(String, String)>) -> Self {
        self.guidance = credentials.map(|(token, environment)| (token.into(), environment.into()));
        self
    }

    fn guidance_header(
        &self,
        principal: &VerifiedPrincipal,
        service: &str,
        method: &Method,
    ) -> Option<header::HeaderValue> {
        if *method != Method::POST {
            return None;
        }
        let (secret, environment) = self.guidance.as_ref()?;
        let signer = briareus_guidance::Authority::new(secret, environment, service)?;
        let proof = signer.issue(&principal.subject, principal.expires_at)?;
        let mut header = header::HeaderValue::from_str(&proof).ok()?;
        header.set_sensitive(true);
        Some(header)
    }

    pub(crate) fn with_clickhouse(
        mut self,
        config: Option<crate::config::ClickHouseConfig>,
        root: &std::path::Path,
    ) -> anyhow::Result<Self> {
        if let Some(config) = config {
            let notify = self.audit_journal.watch_changes()?;
            self.metrics_reader = Some(Arc::new(metrics::Reader::new(&config)));
            clickhouse::start(self.audit_journal.clone(), notify, config, root.to_owned());
        }
        Ok(self)
    }

    pub(crate) fn with_details(
        mut self,
        node: &str,
        selection: Option<&str>,
    ) -> anyhow::Result<Self> {
        self.details = detail::DetailStore::configure(node, selection)?;
        Ok(self)
    }

    pub(crate) async fn audit_detail(&self, id: u64) -> Result<Option<serde_json::Value>, ()> {
        let actor = self.audit_journal.tool_actor(id).await.map_err(|_| ())?;
        let summary = self.audit_journal.tool_summary(id).await.map_err(|_| ())?;
        Ok(summary.map(|summary| {
            let mut view = self.details.lookup(id);
            // Durable, payload-free metadata; not a captured request body.
            view["summary"] = summary;
            view["actor"] = actor.unwrap_or(serde_json::Value::Null);
            view
        }))
    }

    pub(crate) async fn audit_actors(&self, ids: Vec<u64>) -> Result<Vec<serde_json::Value>, ()> {
        self.audit_journal.tool_actors(ids).await.map_err(|_| ())
    }

    pub fn with_audit_telemetry(mut self, telemetry: GatewayTelemetry) -> Self {
        self.audit_telemetry = telemetry;
        self
    }

    async fn boundary(
        &self,
        service: ServiceIdentity,
        backend_url: &str,
    ) -> Option<Arc<SessionBoundary>> {
        let mut surfaces = self.inner.lock().await;
        if surface_changed(&surfaces, &service, backend_url)
            && !replace_surface(&mut surfaces, service.clone(), backend_url)
        {
            return None;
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

    async fn admit_surface(
        &self,
        request: SurfaceRequest<'_>,
    ) -> Result<SurfaceAdmission, Response> {
        let target = backend_target(request.backend_url, request.query)
            .ok_or_else(|| failure(StatusCode::BAD_GATEWAY, ProxyFailure::ResponseBuild))?;
        let service_id = request.service.id.clone();
        let boundary = self
            .surface_boundary(request.service, request.backend_url)
            .await?;
        let admission = boundary
            .admit(request.session, request.owner, request.method)
            .map_err(session_failure)?;
        Ok(SurfaceAdmission {
            service_id,
            target,
            boundary,
            admission,
        })
    }

    async fn surface_boundary(
        &self,
        service: ServiceIdentity,
        backend_url: &str,
    ) -> Result<Arc<SessionBoundary>, Response> {
        self.boundary(service, backend_url).await.ok_or_else(|| {
            status_failure(
                StatusCode::SERVICE_UNAVAILABLE,
                ProxyFailure::McpSurfaceCapacity,
            )
        })
    }

    async fn begin_audit(
        &self,
        service: &str,
        principal: &VerifiedPrincipal,
        method: &Method,
    ) -> Result<AuditTicket, Response> {
        self.audit_journal
            .begin(service, principal, method)
            .await
            .map_err(|_| {
                status_failure(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ProxyFailure::McpAuditUnavailable,
                )
            })
    }

    fn audit_tap(&self, method: &Method, headers: &HeaderMap, service: String) -> Option<AuditTap> {
        inspect_request(method, headers)
            .then(|| AuditTap::new(self.audit_telemetry.clone(), service))
    }

    fn outbound_request(&self, request: OutboundRequest) -> reqwest::RequestBuilder {
        let body = inspected_request_stream(
            request.body,
            request.observer,
            request.journal,
            request.ticket_id,
        );
        self.client
            .request(request.method, request.target)
            .headers(request.headers)
            .body(reqwest::Body::wrap_stream(body))
    }

    fn outbound_exchange_request(
        &self,
        admission: &ExchangeAdmission,
        parts: &axum::http::request::Parts,
        body: Body,
        audit: &Option<AuditTap>,
    ) -> reqwest::RequestBuilder {
        let mut headers = transport_headers(&parts.headers);
        if let Some(proof) = &admission.authority.guidance {
            headers.insert(briareus_guidance::HEADER, proof.clone());
        }
        self.outbound_request(OutboundRequest {
            method: admission.authority.method.clone(),
            target: admission.surface.target.clone(),
            headers,
            body,
            observer: audit.as_ref().map(AuditTap::observer),
            journal: self.audit_journal.clone(),
            ticket_id: admission.ticket.id(),
        })
    }

    fn admission_audit_tap(
        &self,
        admission: &ExchangeAdmission,
        headers: &HeaderMap,
    ) -> Option<AuditTap> {
        let mut audit = self.audit_tap(
            &admission.authority.method,
            headers,
            admission.surface.service_id.clone(),
        );
        if let Some(tap) = audit.as_mut() {
            tap.bind_details(
                self.details
                    .bind(&admission.surface.service_id, admission.ticket.id()),
            );
        }
        audit
    }

    fn build_exchange(&self, input: ExchangeInput) -> AdmittedExchange {
        let ExchangeInput {
            admission,
            parts,
            body,
        } = input;
        let audit = self.admission_audit_tap(&admission, &parts.headers);
        let outbound = self.outbound_exchange_request(&admission, &parts, body, &audit);
        admission.into_exchange(audit, outbound)
    }

    fn authority_and_permit(
        &self,
        principal: &VerifiedPrincipal,
        request: &Request<Body>,
    ) -> Result<(RequestAuthority, tokio::sync::OwnedSemaphorePermit), Box<Response>> {
        let authority = request_authority(principal, request.method())?;
        let permit = acquire_exchange_permit(self)?;
        Ok((authority, permit))
    }

    async fn admit_request_surface(
        &self,
        service: ServiceIdentity,
        backend_url: &str,
        request: Request<Body>,
        authority: &RequestAuthority,
    ) -> Result<(SurfaceAdmission, Request<Body>), Response> {
        let session = request_session_id(request.headers()).map_err(|response| *response)?;
        let query = request.uri().query().map(str::to_owned);
        let surface = self
            .admit_surface(SurfaceRequest {
                service,
                backend_url,
                query: query.as_deref(),
                session: session.as_deref(),
                owner: &authority.owner,
                method: &authority.method,
            })
            .await?;
        Ok((surface, request))
    }

    async fn prepare_admission(
        &self,
        service: ServiceIdentity,
        backend_url: &str,
        principal: &VerifiedPrincipal,
        request: Request<Body>,
    ) -> Result<(ExchangeAdmission, Request<Body>), Response> {
        let (mut authority, permit) = self
            .authority_and_permit(principal, &request)
            .map_err(|response| *response)?;
        let (surface, request) = self
            .admit_request_surface(service, backend_url, request, &authority)
            .await?;
        authority.guidance =
            self.guidance_header(principal, &surface.service_id, &authority.method);
        let ticket = self
            .begin_audit(&surface.service_id, principal, &authority.method)
            .await?;
        Ok((
            ExchangeAdmission::new(authority, permit, surface, ticket),
            request,
        ))
    }

    async fn admit(
        &self,
        service: ServiceIdentity,
        backend_url: String,
        principal: &VerifiedPrincipal,
        request: Request<Body>,
    ) -> Result<AdmittedExchange, Response> {
        let (admission, request) = self
            .prepare_admission(service, &backend_url, principal, request)
            .await?;
        let (parts, body) = request.into_parts();
        Ok(self.build_exchange(ExchangeInput {
            admission,
            parts,
            body,
        }))
    }

    pub async fn handle(
        &self,
        service: ServiceIdentity,
        backend_url: String,
        principal: &VerifiedPrincipal,
        request: Request<Body>,
    ) -> Response {
        let exchange = match self.admit(service, backend_url, principal, request).await {
            Ok(exchange) => exchange,
            Err(response) => return response,
        };
        relay_exchange(exchange).await
    }
}

async fn send_upstream(
    outbound: reqwest::RequestBuilder,
    boundary: Arc<SessionBoundary>,
    deadlines: ExchangeDeadlines,
) -> Result<reqwest::Response, Response> {
    tokio::select! {
        biased;
        _ = boundary.invalidated() => Err(status_failure(
            StatusCode::SERVICE_UNAVAILABLE, ProxyFailure::McpBoundaryInvalidated,
        )),
        result = tokio::time::timeout_at(deadlines.headers, outbound.send()) => match result {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => Err(upstream_transport_failure(error)),
            Err(_) => Err(header_timeout_response(deadlines.authority)),
        },
    }
}

fn complete_exchange(
    admission: Admission,
    method: &Method,
    upstream: &reqwest::Response,
    deadline: Instant,
) -> Result<StatusCode, Box<Response>> {
    if Instant::now() >= deadline {
        return Err(Box::new(StatusCode::UNAUTHORIZED.into_response()));
    }
    let status = upstream.status();
    validate_upstream_status(status)?;
    let returned = returned_session(upstream.headers())?;
    complete_session_admission(admission, status, returned.as_deref(), method)?;
    Ok(status)
}

async fn send_exchange(
    exchange: AdmittedExchange,
) -> Result<(ExchangeResources, reqwest::Response), (AuditTicket, Response)> {
    let (resources, outbound) = exchange.into_request();
    match send_upstream(
        outbound,
        resources.relay.boundary.clone(),
        resources.relay.deadlines,
    )
    .await
    {
        Ok(upstream) => Ok((resources, upstream)),
        Err(response) => Err((resources.relay.ticket, response)),
    }
}

async fn relay_exchange(exchange: AdmittedExchange) -> Response {
    let (resources, upstream) = match send_exchange(exchange).await {
        Ok(result) => result,
        Err((ticket, response)) => return finish_early_response(ticket, response).await,
    };
    let relay = match resources.complete(&upstream) {
        Ok(relay) => relay,
        Err((ticket, response)) => return finish_early_response(ticket, *response).await,
    };
    relay_response(upstream, relay)
}

#[cfg(all(test, unix))]
#[path = "../../../tests/support/native_hand_relay.rs"]
mod native_hands;
#[cfg(test)]
mod tests;
