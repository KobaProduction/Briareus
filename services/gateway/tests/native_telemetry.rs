//! Verify native Gateway OTLP admission signals against synthetic loopback collectors.
//! No Python, production telemetry collector, Docker or real token is involved.
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use prost::Message;
use reqwest::Client;
use std::{
    collections::BTreeSet,
    net::TcpListener as StdListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, task::JoinHandle};

const AUTH: &str = "Bearer synthetic-collector-credential";
const MARKER: &str = "synthetic-never-export-user-secret";

#[derive(Clone, Debug)]
struct Captured {
    path: String,
    authorized: bool,
    body: Vec<u8>,
}
#[derive(Clone)]
struct CollectorState {
    records: Arc<Mutex<Vec<Captured>>>,
    redirect: Option<String>,
}
async fn collector_handler(
    State(state): State<CollectorState>,
    request: Request<Body>,
) -> Response {
    let (parts, body) = request.into_parts();
    if parts.method != axum::http::Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let Ok(data) = to_bytes(body, 1024 * 1024).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    state.records.lock().unwrap().push(Captured {
        path: parts.uri.path().to_string(),
        authorized: parts
            .headers
            .get(header::AUTHORIZATION)
            .is_some_and(|v| v.as_bytes() == AUTH.as_bytes()),
        body: data.to_vec(),
    });
    collector_reply(state.redirect.as_deref())
}

fn collector_reply(redirect: Option<&str>) -> Response {
    if let Some(target) = redirect {
        return (
            StatusCode::TEMPORARY_REDIRECT,
            [(header::LOCATION, format!("{target}/redirect-target"))],
        )
            .into_response();
    }
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/x-protobuf")],
    )
        .into_response()
}

struct Collector {
    origin: String,
    records: Arc<Mutex<Vec<Captured>>>,
    task: JoinHandle<()>,
}
impl Collector {
    async fn start(redirect: Option<&str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let records = Arc::new(Mutex::new(Vec::new()));
        let state = CollectorState {
            records: Arc::clone(&records),
            redirect: redirect.map(str::to_string),
        };
        let app = Router::new().fallback(collector_handler).with_state(state);
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            origin,
            records,
            task,
        }
    }
    fn snapshot(&self) -> Vec<Captured> {
        self.records.lock().unwrap().clone()
    }
    async fn wait_all(&self) -> Vec<Captured> {
        let expected = ["/v1/traces", "/v1/logs", "/v1/metrics"];
        let started = Instant::now();
        loop {
            let records = self.snapshot();
            let observed: BTreeSet<_> = records.iter().map(|r| r.path.as_str()).collect();
            if expected.iter().all(|p| observed.contains(p)) {
                return records;
            }
            assert!(
                started.elapsed() < Duration::from_secs(13),
                "Gateway did not export all three OTLP signal families; observed {observed:?}"
            );
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }
}
impl Drop for Collector {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn fail_upstream() -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(|| async { StatusCode::BAD_GATEWAY }),
        )
        .await
        .unwrap();
    });
    (origin, task)
}

fn unused_port() -> u16 {
    let listener = StdListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}
struct Gateway(Child);
impl Gateway {
    async fn start(endpoint: &str, panel: Option<&str>) -> (Self, String) {
        let port = unused_port();
        let origin = format!("http://127.0.0.1:{port}");
        let mut process = Self(spawn_gateway(endpoint, panel, port));
        process.await_ready(&origin).await;
        (process, origin)
    }

    async fn await_ready(&mut self, origin: &str) {
        let client = loopback_client(Duration::from_secs(1));
        let started = Instant::now();
        loop {
            assert!(
                self.0.try_wait().unwrap().is_none(),
                "Gateway telemetry fixture exited before readiness"
            );
            if gateway_is_ready(origin, &client).await {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(9),
                "Gateway telemetry fixture readiness timed out"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn loopback_client(timeout: Duration) -> Client {
    Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .unwrap()
}

async fn gateway_is_ready(origin: &str, client: &Client) -> bool {
    client
        .get(format!("{origin}/health"))
        .send()
        .await
        .is_ok_and(|reply| reply.status() == StatusCode::OK)
}

fn gateway_env(endpoint: &str, panel: Option<&str>, port: u16) -> [(&'static str, String); 10] {
    [
        ("GATEWAY_TEST_MODE", "true".into()),
        ("BIND_HOST", "127.0.0.1".into()),
        ("PORT", port.to_string()),
        ("BRIAREUS_NODE_ID", "test".into()),
        ("DEPLOYMENT_ENVIRONMENT", "test".into()),
        (
            "CONTROL_PANEL_URL",
            panel.unwrap_or("http://127.0.0.1:1").into(),
        ),
        ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1".into()),
        ("OTEL_ENDPOINT", endpoint.into()),
        ("OTEL_BEARER_TOKEN", "synthetic-collector-credential".into()),
        ("OTEL_METRIC_EXPORT_INTERVAL_MS", "1000".into()),
    ]
}

fn spawn_gateway(endpoint: &str, panel: Option<&str>, port: u16) -> Child {
    Command::new(env!("CARGO_BIN_EXE_briareus-gateway"))
        .env_clear()
        .envs(gateway_env(endpoint, panel, port))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("synthetic Gateway process")
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn exercise(origin: &str) {
    let client = loopback_client(Duration::from_secs(5));
    assert_failed_proxy(origin, &client).await;
    assert_mcp_admission(origin, &client).await;
}

async fn assert_failed_proxy(origin: &str, client: &Client) {
    let response = client
        .get(format!("{origin}/api/{MARKER}"))
        .query(&[("q", MARKER)])
        .header(header::AUTHORIZATION, format!("Bearer {MARKER}"))
        .header(header::COOKIE, format!("secret={MARKER}"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
}

async fn assert_mcp_admission(origin: &str, client: &Client) {
    assert_eq!(
        client
            .get(format!("{origin}/unknown/mcp"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .post(format!("{origin}/svc/github/mcp"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

// Only the documented fields used by these assertions are decoded. OTLP is
// deliberately parsed as real protobuf rather than inspected as UTF-8 bytes.
#[derive(Clone, PartialEq, Message)]
struct AnyValue {
    #[prost(string, tag = "1")]
    string_value: String,
    #[prost(double, tag = "4")]
    double_value: f64,
}
#[derive(Clone, PartialEq, Message)]
struct KeyValue {
    #[prost(string, tag = "1")]
    key: String,
    #[prost(message, optional, tag = "2")]
    value: Option<AnyValue>,
}
#[derive(Clone, PartialEq, Message)]
struct Span {
    #[prost(string, tag = "5")]
    name: String,
    #[prost(message, repeated, tag = "9")]
    attributes: Vec<KeyValue>,
}
#[derive(Clone, PartialEq, Message)]
struct ScopeSpans {
    #[prost(message, repeated, tag = "2")]
    spans: Vec<Span>,
}
#[derive(Clone, PartialEq, Message)]
struct ResourceSpans {
    #[prost(message, repeated, tag = "2")]
    scope_spans: Vec<ScopeSpans>,
}
#[derive(Clone, PartialEq, Message)]
struct TraceExport {
    #[prost(message, repeated, tag = "1")]
    resource_spans: Vec<ResourceSpans>,
}
#[derive(Clone, PartialEq, Message)]
struct LogRecord {
    #[prost(int32, tag = "2")]
    severity_number: i32,
    #[prost(string, tag = "3")]
    severity_text: String,
    #[prost(message, optional, tag = "5")]
    body: Option<AnyValue>,
    #[prost(message, repeated, tag = "6")]
    attributes: Vec<KeyValue>,
}
#[derive(Clone, PartialEq, Message)]
struct ScopeLogs {
    #[prost(message, repeated, tag = "2")]
    log_records: Vec<LogRecord>,
}
#[derive(Clone, PartialEq, Message)]
struct ResourceLogs {
    #[prost(message, repeated, tag = "2")]
    scope_logs: Vec<ScopeLogs>,
}
#[derive(Clone, PartialEq, Message)]
struct LogExport {
    #[prost(message, repeated, tag = "1")]
    resource_logs: Vec<ResourceLogs>,
}
#[derive(Clone, PartialEq, Message)]
struct Metric {
    #[prost(string, tag = "1")]
    name: String,
}
#[derive(Clone, PartialEq, Message)]
struct ScopeMetrics {
    #[prost(message, repeated, tag = "2")]
    metrics: Vec<Metric>,
}
#[derive(Clone, PartialEq, Message)]
struct ResourceMetrics {
    #[prost(message, repeated, tag = "2")]
    scope_metrics: Vec<ScopeMetrics>,
}
#[derive(Clone, PartialEq, Message)]
struct MetricExport {
    #[prost(message, repeated, tag = "1")]
    resource_metrics: Vec<ResourceMetrics>,
}
fn spans(records: &[Captured]) -> Vec<Span> {
    records
        .iter()
        .filter(|r| r.path == "/v1/traces")
        .flat_map(|r| {
            TraceExport::decode(r.body.as_slice())
                .expect("OTLP trace protobuf")
                .resource_spans
        })
        .flat_map(|r| r.scope_spans)
        .flat_map(|s| s.spans)
        .collect()
}
fn logs(records: &[Captured]) -> Vec<LogRecord> {
    records
        .iter()
        .filter(|r| r.path == "/v1/logs")
        .flat_map(|r| {
            LogExport::decode(r.body.as_slice())
                .expect("OTLP log protobuf")
                .resource_logs
        })
        .flat_map(|r| r.scope_logs)
        .flat_map(|s| s.log_records)
        .collect()
}
fn metrics(records: &[Captured]) -> Vec<Metric> {
    records
        .iter()
        .filter(|r| r.path == "/v1/metrics")
        .flat_map(|r| {
            MetricExport::decode(r.body.as_slice())
                .expect("OTLP metric protobuf")
                .resource_metrics
        })
        .flat_map(|r| r.scope_metrics)
        .flat_map(|s| s.metrics)
        .collect()
}
fn string_attr<'a>(attrs: &'a [KeyValue], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|kv| kv.key == name)
        .and_then(|kv| kv.value.as_ref())
        .map(|v| v.string_value.as_str())
}
fn failure_source(records: &[Captured], expected: &str) {
    assert!(
        spans(records)
            .iter()
            .filter(|span| span.name == "gateway.control_panel_api")
            .any(|span| string_attr(&span.attributes, "gateway.failure") == Some(expected)),
        "no Gateway HTTP span with failure category {expected}"
    );
    assert!(
        logs(records)
            .iter()
            .filter(|record| record.severity_text == "ERROR")
            .any(|record| string_attr(&record.attributes, "gateway.failure") == Some(expected)),
        "no Gateway error log with failure category {expected}"
    );
}

#[tokio::test]
async fn exports_bounded_sanitized_gateway_admission_signals() {
    let collector = Collector::start(None).await;
    let (_gateway, origin) = Gateway::start(&collector.origin, None).await;
    exercise(&origin).await;
    let records = collector.wait_all().await;
    assert_sanitized_records(&records);
    assert_admission_spans(&records);
    assert_admission_metrics(&records);
    assert_admission_error_log(&records);
    failure_source(&records, "proxy_connect");
}

fn assert_sanitized_records(records: &[Captured]) {
    for record in records {
        assert!(record.authorized, "OTLP exporter missing collector bearer");
        assert!(
            !contains_bytes(&record.body, MARKER.as_bytes()),
            "private caller marker leaked to OTLP"
        );
        let secret = AUTH.trim_start_matches("Bearer ").as_bytes();
        assert!(
            !contains_bytes(&record.body, secret),
            "collector secret leaked to OTLP payload"
        );
    }
}

fn contains_bytes(body: &[u8], needle: &[u8]) -> bool {
    body.windows(needle.len()).any(|bytes| bytes == needle)
}

fn assert_admission_spans(records: &[Captured]) {
    let spans = spans(records);
    assert!(
        spans
            .iter()
            .any(|span| span.name == "gateway.control_panel_api")
    );
    assert!(spans.iter().all(|span| span.name != "gateway.health"));
    let phases: Vec<_> = spans
        .iter()
        .filter(|span| span.name == "gateway.mcp")
        .map(|span| span.attributes.as_slice())
        .collect();
    assert_mcp_phases(&phases);
}

fn assert_mcp_phases(phases: &[&[KeyValue]]) {
    assert!(phase_observed(phases, "gateway.mcp.discovery_ms"));
    assert!(phase_observed(phases, "gateway.mcp.authorization_ms"));
    assert!(!phase_observed(phases, "gateway.mcp.relay_ms"));
    assert!(
        phases
            .iter()
            .flat_map(|attrs| attrs.iter())
            .filter(|a| a.key.starts_with("gateway.mcp.") && a.key.ends_with("_ms"))
            .all(|a| a.value.as_ref().is_some_and(|v| v.double_value >= 0.0))
    );
}

fn phase_observed(phases: &[&[KeyValue]], key: &str) -> bool {
    phases
        .iter()
        .any(|attrs| attrs.iter().any(|a| a.key == key))
}

fn assert_admission_metrics(records: &[Captured]) {
    let names: BTreeSet<_> = metrics(records)
        .into_iter()
        .map(|metric| metric.name)
        .collect();
    assert!(
        [
            "gateway.requests",
            "gateway.request.errors",
            "gateway.request.duration"
        ]
        .iter()
        .all(|name| names.contains(*name)),
        "missing Gateway OTLP admission metrics: {names:?}"
    );
}

fn assert_admission_error_log(records: &[Captured]) {
    assert!(logs(records).iter().any(|record| {
        record.severity_number == 17
            && record.severity_text == "ERROR"
            && record
                .body
                .as_ref()
                .is_some_and(|body| body.string_value == "Gateway request failed")
    }));
}

#[tokio::test]
async fn upstream_http_502_has_distinct_failure_source() {
    let (upstream, task) = fail_upstream().await;
    let collector = Collector::start(None).await;
    let (_gateway, origin) = Gateway::start(&collector.origin, Some(&upstream)).await;
    exercise(&origin).await;
    let records = collector.wait_all().await;
    failure_source(&records, "upstream_http");
    assert!(records.iter().all(|record| {
        !record
            .body
            .windows(MARKER.len())
            .any(|p| p == MARKER.as_bytes())
    }));
    task.abort();
}

#[tokio::test]
async fn otlp_redirect_never_forwards_collector_bearer() {
    let target = Collector::start(None).await;
    let sink = Collector::start(Some(&target.origin)).await;
    let (_gateway, origin) = Gateway::start(&sink.origin, None).await;
    exercise(&origin).await;
    let records = sink.wait_all().await;
    assert!(records.iter().all(|record| record.authorized));
    assert!(
        target.snapshot().is_empty(),
        "OTLP redirect must not deliver bearer outside configured collector"
    );
}
