//! Authenticated HTTP transport to a Hand. No MCP SDK, handshake, session
//! ownership or protocol translation lives here. Bounded passive observation of
//! tool call envelopes is separate from the byte-preserving relay.
mod admission;
mod audit;
mod clickhouse;
mod detail;
mod detail_projection;
#[cfg(test)]
mod detail_tests;
mod history_json;
mod journal;
mod relay;
mod streams;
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

type RequestObserver = Option<Arc<std::sync::Mutex<audit::Observer>>>;

struct RelayState {
    boundary: Arc<SessionBoundary>,
    permit: tokio::sync::OwnedSemaphorePermit,
    audit: Option<AuditTap>,
    ticket: AuditTicket,
    deadline: Instant,
    status: StatusCode,
}

#[derive(Clone)]
struct GuidanceCredentials {
    secret: Arc<str>,
    environment: Arc<str>,
}

#[derive(Clone)]
pub struct McpGateway {
    inner: Arc<Mutex<HashMap<String, ProviderSurface>>>,
    client: reqwest::Client,
    in_flight: Arc<Semaphore>,
    audit_telemetry: GatewayTelemetry,
    audit_journal: AuditJournal,
    history_reads: Arc<Semaphore>,
    history_config: Option<Arc<crate::config::ClickHouseConfig>>,
    metrics_reader: Option<Arc<metrics::Reader>>,
    details: detail::DetailStore,
    guidance: Option<GuidanceCredentials>,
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

fn upstream_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(3))
        .pool_max_idle_per_host(16)
        .build()
}
impl McpGateway {
    pub fn new(root: &std::path::Path, cap: u64) -> anyhow::Result<Self> {
        let audit_journal = AuditJournal::open(root, cap)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            client: upstream_client()?,
            in_flight: Arc::new(Semaphore::new(MAX_IN_FLIGHT)),
            audit_telemetry: GatewayTelemetry::default(),
            audit_journal,
            history_reads: Arc::new(Semaphore::new(2)),
            metrics_reader: None,
            history_config: None,
            details: Default::default(),
            guidance: None,
        })
    }

    pub(crate) fn with_guidance(mut self, credentials: Option<(String, String)>) -> Self {
        self.guidance = credentials.map(|(token, environment)| GuidanceCredentials {
            secret: token.into(),
            environment: environment.into(),
        });
        self
    }

    pub(crate) fn with_clickhouse(
        mut self,
        config: Option<crate::config::ClickHouseConfig>,
        root: &std::path::Path,
    ) -> anyhow::Result<Self> {
        if let Some(config) = config {
            let notify = self.audit_journal.watch_changes()?;
            self.metrics_reader = Some(Arc::new(metrics::Reader::new(&config)));
            let config = Arc::new(config);
            if self.details.history() {
                self.history_config = Some(config.clone());
            }
            clickhouse::start(
                self.audit_journal.clone(),
                self.details.clone(),
                notify,
                config,
                root.to_owned(),
            );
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
        let Some(mut summary) = summary else {
            return Ok(None);
        };
        let mut view = self.audit_capture(id, &summary).await;
        // The authorized detail already includes the verified actor separately.
        if let Some(fields) = summary.as_object_mut() {
            fields.remove("actor_label");
        }
        view["summary"] = summary;
        view["actor"] = actor.unwrap_or(serde_json::Value::Null);
        Ok(Some(view))
    }

    async fn audit_capture(&self, id: u64, summary: &serde_json::Value) -> serde_json::Value {
        let mut view = self.details.lookup(id);
        if view["request"]["state"] != "recorded"
            && let Some(config) = &self.history_config
        {
            match self.lookup_capture(config, id, summary).await {
                Ok(Some(recorded)) => view = recorded,
                Ok(None) => {}
                Err(()) => {
                    for key in ["request", "response"] {
                        view[key] = serde_json::json!({"state":"unavailable"});
                    }
                }
            }
        }
        view
    }

    async fn lookup_capture(
        &self,
        config: &crate::config::ClickHouseConfig,
        id: u64,
        summary: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, ()> {
        let _permit = self.history_reads.try_acquire().map_err(|_| ())?;
        clickhouse::lookup(&self.client, config, id, summary).await
    }
    pub(crate) async fn audit_actors(&self, ids: Vec<u64>) -> Result<Vec<serde_json::Value>, ()> {
        self.audit_journal.tool_actors(ids).await.map_err(|_| ())
    }

    pub fn with_audit_telemetry(mut self, telemetry: GatewayTelemetry) -> Self {
        self.audit_telemetry = telemetry;
        self
    }

    pub(crate) async fn wait_for_audit(&self, after: u64) -> Result<(), ()> {
        self.audit_journal
            .wait_for_change(after)
            .await
            .map_err(|_| ())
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
        let exchange = match self.admit(service, backend_url, principal, request).await {
            Ok(exchange) => exchange,
            Err(response) => return response,
        };
        relay::relay_exchange(exchange).await
    }
}

#[cfg(all(test, unix))]
#[path = "../../../tests/support/native_hand_relay.rs"]
mod native_hands;
#[cfg(test)]
mod tests;
