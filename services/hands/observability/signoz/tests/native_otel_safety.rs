//! Real SigNoz process and two disposable HTTP OTLP collector sinks.
//! Tests that a bearer token never follows a redirect to an attacker.
#![cfg(unix)]
#[path = "support/mcp.rs"]
mod mcp_fixture;
#[path = "../../../../../shared/provider-accounts/tests/support/ephemeral.rs"]
mod owner_pg;
use briareus_provider_accounts::ProviderHand;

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

fn spawn_signoz(owner: &owner_pg::PgTestFixture, collector: &Sink, port: u16) -> Process {
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-signoz"));
    command
        .env_clear()
        .envs(owner.envs())
        .env("BRIAREUS_SERVICE_TOKEN", "synthetic-panel-token")
        .env("OTEL_ENDPOINT", &collector.url)
        .env("OTEL_BEARER_TOKEN", AUTH.strip_prefix("Bearer ").unwrap())
        .env("OTEL_METRIC_EXPORT_INTERVAL_MS", "1000")
        .env("OTEL_SERVICE_NAME", "briareus-signoz-test")
        .env("DEPLOYMENT_ENVIRONMENT", "test")
        .env("PORT", port.to_string())
        .env("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*")
        .env("RUST_MCP_DISCOVERY_ENABLED", "false")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Process(command.spawn().unwrap())
}

async fn wait_for_health(process: &mut Process, client: &reqwest::Client, endpoint: &str) {
    let url = format!("{endpoint}/health/observability");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "SigNoz process exited early"
        );
        if let Ok(response) = client.get(&url).send().await
            && response.status().is_success()
        {
            let health: Value = response.json().await.unwrap();
            assert_eq!(health["otel_enabled"], true);
            return;
        }
        assert!(Instant::now() < deadline, "OTLP health readiness timed out");
        sleep(Duration::from_millis(50)).await;
    }
}

async fn missing_account_response(
    client: &reqwest::Client,
    url: &str,
    session: Option<String>,
) -> reqwest::Response {
    let request = mcp_fixture::post(client, url, session.as_deref());
    let body = json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":"signoz_connection","arguments":{"account_id":"missing"}}});
    request.json(&body).send().await.unwrap()
}

async fn check_missing_account(client: &reqwest::Client, endpoint: &str) {
    let url = format!("{endpoint}/mcp");
    let session = mcp_fixture::initialize(client, &url, "native-otel-contract").await;
    let response = missing_account_response(client, &url, session).await;
    assert!(
        response.status().is_success(),
        "MCP call: {}",
        response.status()
    );
    let payload = mcp_fixture::parse(&response.text().await.unwrap());
    assert_eq!(
        payload["result"]["isError"], true,
        "owner-account selection failure: {payload}"
    );
}

async fn wait_for_signals(collector: &Sink) {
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
}

async fn verify_redirect_safety(collector: &Sink, attacker: &Sink) {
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

#[tokio::test]
async fn exported_otel_bearer_never_follows_307_redirect() {
    let attacker = Sink::start(None).await;
    let collector = Sink::start(Some(attacker.url.clone())).await;
    let owner = owner_pg::PgTestFixture::start(ProviderHand::Signoz, None).await;
    let port = unused_port();
    let mut process = spawn_signoz(&owner, &collector, port);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let endpoint = format!("http://127.0.0.1:{port}");
    wait_for_health(&mut process, &client, &endpoint).await;
    check_missing_account(&client, &endpoint).await;
    wait_for_signals(&collector).await;
    verify_redirect_safety(&collector, &attacker).await;
}
