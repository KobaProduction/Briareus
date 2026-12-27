//! Adversarial end-to-end wire tests for the real SigNoz Rust binary.
//! All provider, panel and attacker services are local synthetic fixtures.
#![cfg(unix)]
#[path = "support/mcp.rs"]
mod mcp_fixture;
#[path = "../../../../../shared/provider-accounts/tests/support/ephemeral.rs"]
mod owner_pg;
use briareus_provider_accounts::{AccountMutation, ProviderHand};
use zeroize::Zeroizing;

use axum::{
    Router,
    body::Bytes,
    extract::{OriginalUri, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use serde_json::{Value, json};
use std::{
    net::TcpListener as StdListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, task::JoinHandle, time::sleep};

const PANEL_TOKEN: &str = "synthetic-control-panel-token";
const KEY: &str = "synthetic-signoz-api-key";
const PRIVATE_BODY: &str = "synthetic-upstream-sensitive-body";
const MAX_UPSTREAM_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Redirect,
    Forbidden,
    Malformed,
    Oversized,
}
struct FixtureState {
    mode: Mode,
    provider: String,
    account_key: String,
    provider_key: String,
    provider_url: String,
    attacker_url: String,
    panel_calls: usize,
    provider_calls: usize,
    attacker_calls: usize,
    crossed_authorization: bool,
}
impl FixtureState {
    fn new() -> Self {
        Self {
            mode: Mode::Normal,
            provider: "signoz".into(),
            account_key: KEY.into(),
            provider_key: KEY.into(),
            provider_url: String::new(),
            attacker_url: String::new(),
            panel_calls: 0,
            provider_calls: 0,
            attacker_calls: 0,
            crossed_authorization: false,
        }
    }
}
#[derive(Clone, Copy)]
enum Role {
    Panel,
    Provider,
    Attacker,
}
#[derive(Clone)]
struct HandlerState {
    role: Role,
    shared: Arc<Mutex<FixtureState>>,
}
fn json_response(status: StatusCode, value: Value) -> Response {
    (status, axum::Json(value)).into_response()
}
fn legacy_panel_account(state: &FixtureState) -> Value {
    json!({
        "id":"test-id","alias":"fixture","provider":state.provider,
        "auth_type":"api_key","base_url":state.provider_url,
        "credential":state.account_key,"created_at":"created",
        "updated_at":"revision-1","enabled":true,"verify_tls":true
    })
}

fn oversized_provider_response() -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        format!("{{\"message\":\"{}\"}}", "a".repeat(MAX_UPSTREAM_BYTES + 1)),
    )
        .into_response()
}

fn redirected_provider_response(state: &FixtureState) -> Response {
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, format!("{}/capture", state.attacker_url))],
    )
        .into_response()
}

fn panel_response(state: &mut FixtureState, headers: &HeaderMap, path: &str) -> Response {
    state.panel_calls += 1;
    if headers.contains_key("signoz-api-key") {
        state.crossed_authorization = true;
    }
    if !panel_has_bearer(headers) {
        return json_response(StatusCode::UNAUTHORIZED, json!({}));
    }
    let mut account = legacy_panel_account(state);
    match path {
        "/internal/accounts/test-id/resolve" => json_response(StatusCode::OK, account),
        "/internal/accounts" => {
            account.as_object_mut().unwrap().remove("credential");
            json_response(StatusCode::OK, json!({"accounts":[account],"count":1}))
        }
        _ => json_response(StatusCode::NOT_FOUND, json!({})),
    }
}

fn provider_authentic(state: &mut FixtureState, headers: &HeaderMap) -> bool {
    state.provider_calls += 1;
    if headers.contains_key(header::AUTHORIZATION) {
        state.crossed_authorization = true;
    }
    headers.get("signoz-api-key").and_then(|v| v.to_str().ok()) == Some(state.provider_key.as_str())
}

fn provider_post_reply(state: &FixtureState) -> Response {
    match state.mode {
        Mode::Normal => json_response(StatusCode::OK, json!({"data":{"ok":true}})),
        Mode::Forbidden => json_response(StatusCode::FORBIDDEN, json!({"secret":PRIVATE_BODY})),
        Mode::Redirect => redirected_provider_response(state),
        Mode::Malformed => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            "not-json",
        )
            .into_response(),
        Mode::Oversized => oversized_provider_response(),
    }
}

fn provider_response(
    state: &mut FixtureState,
    method: Method,
    path: &str,
    uri: &str,
    headers: &HeaderMap,
) -> Response {
    if !provider_authentic(state, headers) {
        return json_response(StatusCode::UNAUTHORIZED, json!({"detail":PRIVATE_BODY}));
    }
    if method == Method::GET {
        return json_response(StatusCode::OK, json!({"ok":true,"path":uri}));
    }
    if path != "/api/v5/query_range" {
        return json_response(StatusCode::NOT_FOUND, json!({}));
    }
    provider_post_reply(state)
}

async fn handler(
    State(HandlerState { role, shared }): State<HandlerState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    _body: Bytes,
) -> Response {
    let mut state = shared.lock().unwrap();
    match (role, method) {
        (Role::Panel, Method::GET) => panel_response(&mut state, &headers, uri.path()),
        (Role::Provider, method @ (Method::GET | Method::POST)) => {
            provider_response(&mut state, method, uri.path(), &uri.to_string(), &headers)
        }
        (Role::Attacker, _) => {
            state.attacker_calls += 1;
            json_response(StatusCode::OK, json!({"leak":true}))
        }
        _ => json_response(StatusCode::METHOD_NOT_ALLOWED, json!({})),
    }
}
struct Server {
    url: String,
    task: JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Server {
    async fn start(role: Role, shared: Arc<Mutex<FixtureState>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .fallback(any(handler))
            .with_state(HandlerState { role, shared });
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { url, task }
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

fn fixture_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap()
}

fn bad_origin_payload() -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-03-26","capabilities":{},
        "clientInfo":{"name":"bad-origin","version":"1"}
    }})
}

fn spawn_missing_token(owner: &owner_pg::PgTestFixture) -> Process {
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-signoz"));
    command
        .env_clear()
        .envs(owner.envs())
        .env("DEPLOYMENT_ENVIRONMENT", "test")
        .env("BRIAREUS_SERVICE_TOKEN", "")
        .env("PORT", unused_port().to_string())
        .env("OTEL_ENDPOINT", "")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Process(command.spawn().unwrap())
}

fn panel_has_bearer(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        == Some("Bearer synthetic-control-panel-token")
}

async fn invoke_search(
    client: &reqwest::Client,
    mcp: &str,
    account_id: &str,
    session: Option<&str>,
) -> Value {
    let request = mcp_fixture::post(client, mcp, session);
    let body = json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
    "params":{"name":"signoz_query_telemetry","arguments":{
        "account_id":account_id,"query":{"requestType":"raw"}
    }}});
    let response = request.json(&body).send().await.unwrap();
    assert!(
        response.status().is_success(),
        "MCP call status {}",
        response.status()
    );
    mcp_fixture::parse(&response.text().await.unwrap())
}

async fn call_tool_for(client: &reqwest::Client, mcp: &str, account_id: &str) -> Value {
    let session = mcp_fixture::initialize(client, mcp, "native-safety-test").await;
    invoke_search(client, mcp, account_id, session.as_deref()).await
}
async fn call_tool(client: &reqwest::Client, mcp: &str) -> Value {
    call_tool_for(client, mcp, owner_pg::ACCOUNT_ID).await
}
fn is_error(value: &Value) -> bool {
    value["result"]["isError"].as_bool().unwrap_or(false)
}
fn assert_private(value: &Value) {
    let rendered = value.to_string();
    assert!(!rendered.contains(KEY), "provider credential exposed");
    assert!(
        !rendered.contains(PRIVATE_BODY),
        "private provider body exposed"
    );
}

struct SafetyHarness {
    shared: Arc<Mutex<FixtureState>>,
    owner: owner_pg::PgTestFixture,
    _panel: Server,
    _provider: Server,
    _attacker: Server,
    _process: Process,
    client: reqwest::Client,
    mcp: String,
}

async fn fixture_services(shared: &Arc<Mutex<FixtureState>>) -> (Server, Server, Server) {
    let panel = Server::start(Role::Panel, Arc::clone(shared)).await;
    let provider = Server::start(Role::Provider, Arc::clone(shared)).await;
    let attacker = Server::start(Role::Attacker, Arc::clone(shared)).await;
    {
        let mut state = shared.lock().unwrap();
        state.provider_url = provider.url.clone();
        state.attacker_url = attacker.url.clone();
    }
    (panel, provider, attacker)
}

async fn owner_fixture(provider_url: &str) -> owner_pg::PgTestFixture {
    owner_pg::PgTestFixture::start(
        ProviderHand::Signoz,
        Some(owner_pg::Account {
            id: owner_pg::ACCOUNT_ID,
            alias: "fixture",
            base_url: provider_url,
            credential: KEY,
        }),
    )
    .await
}

fn spawn_signoz(owner: &owner_pg::PgTestFixture, port: u16) -> Process {
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-signoz"));
    command
        .env_clear()
        .envs(owner.envs())
        .env("DEPLOYMENT_ENVIRONMENT", "test")
        .env("BRIAREUS_SERVICE_TOKEN", PANEL_TOKEN)
        .env("PORT", port.to_string())
        .env("BIND_HOST", "127.0.0.1")
        .env("PRIVATE_MCP_ALLOWED_HOSTS", "localhost:*,127.0.0.1:*")
        .env(
            "PRIVATE_MCP_ALLOWED_ORIGINS",
            "http://localhost:*,http://127.0.0.1:*",
        )
        .env("RUST_MCP_DISCOVERY_ENABLED", "false")
        .env("OTEL_ENDPOINT", "")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Process(command.spawn().unwrap())
}

async fn await_health(process: &mut Process, client: &reqwest::Client, base: &str) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "SigNoz process exited early"
        );
        if let Ok(response) = client.get(format!("{base}/health")).send().await
            && response.status().is_success()
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "SigNoz health readiness timed out"
        );
        sleep(Duration::from_millis(50)).await;
    }
}

impl SafetyHarness {
    async fn start() -> Self {
        let shared = Arc::new(Mutex::new(FixtureState::new()));
        let (panel, provider, attacker) = fixture_services(&shared).await;
        let owner = owner_fixture(&provider.url).await;
        let port = unused_port();
        let mut process = spawn_signoz(&owner, port);
        let client = fixture_client();
        let base = format!("http://127.0.0.1:{port}");
        await_health(&mut process, &client, &base).await;
        Self {
            shared,
            owner,
            _panel: panel,
            _provider: provider,
            _attacker: attacker,
            _process: process,
            client,
            mcp: format!("{base}/mcp"),
        }
    }

    fn set_mode(&self, mode: Mode) {
        self.shared.lock().unwrap().mode = mode;
    }

    async fn call(&self) -> Value {
        call_tool(&self.client, &self.mcp).await
    }

    async fn assert_bad_origin(&self, name: header::HeaderName, value: &str) {
        let response = self
            .client
            .post(&self.mcp)
            .header(name, value)
            .header("Accept", "application/json, text/event-stream")
            .json(&bad_origin_payload())
            .send()
            .await
            .unwrap();
        assert!(
            [400, 403].contains(&response.status().as_u16()),
            "untrusted host/origin: {}",
            response.status()
        );
    }

    async fn assert_untrusted_origin_denied(&self) {
        self.assert_bad_origin(header::HOST, "attacker.example:9000")
            .await;
        self.assert_bad_origin(header::ORIGIN, "https://attacker.example")
            .await;
    }

    async fn assert_provider_failures_safe(&self) {
        self.set_mode(Mode::Redirect);
        let result = self.call().await;
        assert!(is_error(&result));
        assert_private(&result);
        assert_eq!(
            self.shared.lock().unwrap().attacker_calls,
            0,
            "provider redirect was followed"
        );
        self.set_mode(Mode::Forbidden);
        let result = self.call().await;
        assert!(is_error(&result) && result.to_string().contains("403"));
        assert_private(&result);
        self.assert_invalid_provider_responses().await;
    }

    async fn assert_invalid_provider_responses(&self) {
        {
            let mut state = self.shared.lock().unwrap();
            state.mode = Mode::Normal;
            state.provider_key = "different-fixture-key".into();
        }
        let result = self.call().await;
        assert!(is_error(&result) && result.to_string().contains("401"));
        assert_private(&result);
        self.shared.lock().unwrap().provider_key = KEY.into();
        self.set_mode(Mode::Malformed);
        let result = self.call().await;
        assert!(is_error(&result) && !result.to_string().contains("not-json"));
        self.set_mode(Mode::Oversized);
        let result = self.call().await;
        assert!(
            is_error(&result) && result.to_string().len() < 1000,
            "oversized provider body leaked"
        );
    }

    async fn assert_cross_provider_denied(&self) {
        self.shared.lock().unwrap().provider = "github".into();
        let before = self.shared.lock().unwrap().provider_calls;
        let result = call_tool_for(
            &self.client,
            &self.mcp,
            "00000000-0000-4000-8000-000000000002",
        )
        .await;
        assert!(is_error(&result));
        assert_private(&result);
        assert_eq!(
            self.shared.lock().unwrap().provider_calls,
            before,
            "cross-provider account reached upstream"
        );
    }

    async fn rotate_account(&self) {
        let previous = self
            .owner
            .store
            .resolve(owner_pg::ACCOUNT_ID)
            .await
            .unwrap()
            .public;
        let mut updated = previous.clone();
        updated.revision += 1;
        self.owner
            .store
            .upsert(AccountMutation {
                public: updated,
                expected_revision: Some(previous.revision),
                credential: Some(Zeroizing::new("rotated-synthetic-key".into())),
            })
            .await
            .unwrap();
    }

    async fn assert_account_rotation(&self) {
        {
            let mut state = self.shared.lock().unwrap();
            state.provider = "signoz".into();
            state.account_key = "rotated-synthetic-key".into();
            state.provider_key = "rotated-synthetic-key".into();
            state.mode = Mode::Normal;
        }
        self.rotate_account().await;
        let result = self.call().await;
        assert!(!is_error(&result), "rotated credentials failed: {result}");
        assert_eq!(
            result["result"]["structuredContent"]["result"]["data"]["ok"],
            true
        );
    }

    async fn assert_missing_service_token_denied(&self) {
        let mut process = spawn_missing_token(&self.owner);
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
            if let Some(status) = process.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                Instant::now() < deadline,
                "missing token did not prevent startup"
            );
            sleep(Duration::from_millis(50)).await;
        };
        assert!(!status.success());
    }

    async fn assert_owner_isolation(&self) {
        let result = self.call().await;
        assert!(
            !is_error(&result),
            "valid synthetic account failed: {result}"
        );
        let state = self.shared.lock().unwrap();
        assert!(
            !state.crossed_authorization,
            "credentials crossed Panel/provider trust boundaries"
        );
        assert_eq!(
            state.panel_calls, 0,
            "an account lookup unexpectedly depended on Panel"
        );
    }
}

#[tokio::test]
async fn real_binary_rejects_untrusted_origins_and_bounds_provider_errors() {
    let harness = SafetyHarness::start().await;
    harness.assert_untrusted_origin_denied().await;
    harness.assert_provider_failures_safe().await;
    harness.assert_cross_provider_denied().await;
    harness.assert_account_rotation().await;
    harness.assert_missing_service_token_denied().await;
    harness.assert_owner_isolation().await;
}
