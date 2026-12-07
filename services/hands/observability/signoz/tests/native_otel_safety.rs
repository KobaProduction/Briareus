//! Real SigNoz process and two disposable HTTP OTLP collector sinks.
//! Tests that a bearer token never follows a redirect to an attacker.
#![cfg(unix)]

use axum::{
    Router,
    body::Bytes,
    extract::{OriginalUri, State},
    http::{HeaderMap, StatusCode, header::AUTHORIZATION},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    net::TcpListener as StdListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, task::JoinHandle, time::sleep};

const AUTH: &str = "Bearer synthetic-otel-bearer-value";

#[derive(Clone, Debug)]
struct Captured {
    path: String,
    has_auth: bool,
    exact_auth: bool,
}
#[derive(Clone)]
struct SinkState {
    calls: Arc<Mutex<Vec<Captured>>>,
    redirect: Option<String>,
}
async fn sink_handler(
    State(state): State<SinkState>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    _body: Bytes,
) -> Response {
    let received = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok());
    state.calls.lock().unwrap().push(Captured {
        path: uri.path().to_owned(),
        has_auth: received.is_some(),
        exact_auth: received == Some(AUTH),
    });
    if let Some(redirect) = &state.redirect {
        (
            StatusCode::TEMPORARY_REDIRECT,
            [("location", format!("{redirect}/steal"))],
        )
            .into_response()
    } else {
        StatusCode::OK.into_response()
    }
}
struct Sink {
    url: String,
    calls: Arc<Mutex<Vec<Captured>>>,
    task: JoinHandle<()>,
}
impl Drop for Sink {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Sink {
    async fn start(redirect: Option<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let state = SinkState {
            calls: Arc::clone(&calls),
            redirect,
        };
        let router = Router::new().fallback(post(sink_handler)).with_state(state);
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { url, calls, task }
    }
    fn calls(&self) -> Vec<Captured> {
        self.calls.lock().unwrap().clone()
    }
}
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn unused_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
fn mcp_json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .find_map(|data| serde_json::from_str::<Value>(data).ok())
            .expect("MCP JSON/SSE frame")
    })
}

#[tokio::test]
async fn exported_otel_bearer_never_follows_307_redirect() {
    let attacker = Sink::start(None).await;
    let collector = Sink::start(Some(attacker.url.clone())).await;
    let port = unused_port();
    let mut process = Process(
        Command::new(env!("CARGO_BIN_EXE_briareus-signoz"))
            .env_clear()
            .env("BRIAREUS_SERVICE_TOKEN", "synthetic-panel-token")
            .env("CONTROL_PANEL_URL", "http://127.0.0.1:1")
            .env("OTEL_ENDPOINT", &collector.url)
            .env("OTEL_BEARER_TOKEN", AUTH.strip_prefix("Bearer ").unwrap())
            .env("OTEL_METRIC_EXPORT_INTERVAL_MS", "1000")
            .env("OTEL_SERVICE_NAME", "briareus-signoz-test")
            .env("DEPLOYMENT_ENVIRONMENT", "test")
            .env("PORT", port.to_string())
            .env("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*")
            .env("RUST_MCP_AUDIT_ENABLED", "false")
            .env("RUST_MCP_DISCOVERY_ENABLED", "false")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let endpoint = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "SigNoz process exited early"
        );
        if let Ok(response) = client
            .get(format!("{endpoint}/health/observability"))
            .send()
            .await
            && response.status().is_success()
        {
            let health: Value = response.json().await.unwrap();
            assert_eq!(health["otel_enabled"], true);
            break;
        }
        assert!(Instant::now() < deadline, "OTLP health readiness timed out");
        sleep(Duration::from_millis(50)).await;
    }
    // Trigger a real MCP tool failure against an intentionally absent panel.
    // This exercises invocation tracing while leaving all provider accounts inert.
    let url = format!("{endpoint}/mcp");
    let initialize = client
        .post(&url)
        .header("Accept", "application/json, text/event-stream")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},
            "clientInfo":{"name":"native-otel-contract","version":"1"}}}))
        .send()
        .await
        .unwrap();
    assert!(
        initialize.status().is_success(),
        "MCP initialize: {}",
        initialize.status()
    );
    let session = initialize
        .headers()
        .get("mcp-session-id")
        .and_then(|header| header.to_str().ok())
        .map(str::to_owned);
    assert_eq!(
        mcp_json(&initialize.text().await.unwrap())["result"]["serverInfo"]["name"],
        "signoz"
    );
    let mut call = client
        .post(&url)
        .header("Accept", "application/json, text/event-stream");
    if let Some(session) = session {
        call = call.header("Mcp-Session-Id", session);
    }
    let result = call
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"signoz_sources","arguments":{}}}))
        .send()
        .await
        .unwrap();
    assert!(
        result.status().is_success(),
        "MCP call: {}",
        result.status()
    );
    let payload = mcp_json(&result.text().await.unwrap());
    assert_eq!(
        payload["result"]["isError"], true,
        "panel-unavailable call: {payload}"
    );

    let required = BTreeSet::from(["/v1/metrics", "/v1/traces", "/v1/logs"]);
    let deadline = Instant::now() + Duration::from_secs(18);
    loop {
        let paths: BTreeSet<String> = collector.calls().into_iter().map(|c| c.path).collect();
        if required.iter().all(|path| paths.contains(*path)) {
            break;
        }
        assert!(Instant::now() < deadline, "OTLP signals missing: {paths:?}");
        sleep(Duration::from_millis(80)).await;
    }
    let calls = collector.calls();
    assert!(
        calls.iter().all(|c| c.has_auth && c.exact_auth),
        "collector must receive correct bearer"
    );
    sleep(Duration::from_millis(250)).await;
    assert!(
        attacker.calls().is_empty(),
        "HTTP redirect leaked request to attacker"
    );
}
