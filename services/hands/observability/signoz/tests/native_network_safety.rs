//! Adversarial end-to-end wire tests for the real SigNoz Rust binary.
//! All provider, panel and attacker services are local synthetic fixtures.
#![cfg(unix)]
#[path = "../../../../../shared/owner-accounts/tests/support/ephemeral.rs"]
mod owner_pg;
use briareus_owner_accounts::{AccountMutation, Owner};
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
async fn handler(
    State(HandlerState { role, shared }): State<HandlerState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    _body: Bytes,
) -> Response {
    let mut state = shared.lock().unwrap();
    let path = uri.path();
    match (role, method) {
        (Role::Panel, Method::GET) => {
            state.panel_calls += 1;
            if headers.contains_key("signoz-api-key") {
                state.crossed_authorization = true;
            }
            if headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                != Some("Bearer synthetic-control-panel-token")
            {
                return json_response(StatusCode::UNAUTHORIZED, json!({}));
            }
            let mut account = json!({
                "id":"test-id", "alias":"fixture", "provider":state.provider,
                "auth_type":"api_key", "base_url":state.provider_url,
                "credential":state.account_key, "created_at":"created",
                "updated_at":"revision-1", "enabled":true, "verify_tls":true
            });
            if path == "/internal/accounts/test-id/resolve" {
                return json_response(StatusCode::OK, account);
            }
            if path == "/internal/accounts" {
                account.as_object_mut().unwrap().remove("credential");
                return json_response(StatusCode::OK, json!({"accounts":[account],"count":1}));
            }
            json_response(StatusCode::NOT_FOUND, json!({}))
        }
        (Role::Provider, Method::POST) => {
            state.provider_calls += 1;
            if headers.contains_key(header::AUTHORIZATION) {
                state.crossed_authorization = true;
            }
            if headers.get("signoz-api-key").and_then(|v| v.to_str().ok())
                != Some(state.provider_key.as_str())
            {
                return json_response(StatusCode::UNAUTHORIZED, json!({"detail":PRIVATE_BODY}));
            }
            if path != "/api/v5/query_range" {
                return json_response(StatusCode::NOT_FOUND, json!({}));
            }
            match state.mode {
                Mode::Normal => json_response(StatusCode::OK, json!({"data":{"ok":true}})),
                Mode::Forbidden => {
                    json_response(StatusCode::FORBIDDEN, json!({"secret":PRIVATE_BODY}))
                }
                Mode::Redirect => (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(header::LOCATION, format!("{}/capture", state.attacker_url))],
                )
                    .into_response(),
                Mode::Malformed => (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    "not-json",
                )
                    .into_response(),
                Mode::Oversized => (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json")],
                    format!("{{\"message\":\"{}\"}}", "a".repeat(MAX_UPSTREAM_BYTES + 1)),
                )
                    .into_response(),
            }
        }
        (Role::Provider, Method::GET) => {
            state.provider_calls += 1;
            if headers.contains_key(header::AUTHORIZATION) {
                state.crossed_authorization = true;
            }
            if headers.get("signoz-api-key").and_then(|v| v.to_str().ok())
                != Some(state.provider_key.as_str())
            {
                json_response(StatusCode::UNAUTHORIZED, json!({"detail":PRIVATE_BODY}))
            } else {
                json_response(StatusCode::OK, json!({"ok":true,"path":uri.to_string()}))
            }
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
fn mcp_json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .find_map(|data| serde_json::from_str::<Value>(data).ok())
            .expect("MCP JSON/SSE frame")
    })
}
async fn call_tool_for(client: &reqwest::Client, mcp: &str, account_id: &str) -> Value {
    let initialize = client
        .post(mcp)
        .header("Accept", "application/json, text/event-stream")
        .json(
            &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2025-03-26","capabilities":{},
                "clientInfo":{"name":"native-safety-test","version":"1"}
            }}),
        )
        .send()
        .await
        .unwrap();
    assert!(
        initialize.status().is_success(),
        "MCP init status {}",
        initialize.status()
    );
    let session = initialize
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let init = mcp_json(&initialize.text().await.unwrap());
    assert_eq!(init["result"]["serverInfo"]["name"], "signoz");
    let mut request = client
        .post(mcp)
        .header("Accept", "application/json, text/event-stream");
    if let Some(session) = session {
        request = request.header("Mcp-Session-Id", session);
    }
    let result = request
        .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
        "params":{"name":"signoz_query_telemetry","arguments":{
            "account_id":account_id,"query":{"requestType":"raw"}
        }}}))
        .send()
        .await
        .unwrap();
    assert!(
        result.status().is_success(),
        "MCP call status {}",
        result.status()
    );
    mcp_json(&result.text().await.unwrap())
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

#[tokio::test]
async fn real_binary_rejects_untrusted_origins_and_bounds_provider_errors() {
    let shared = Arc::new(Mutex::new(FixtureState::new()));
    let _panel = Server::start(Role::Panel, Arc::clone(&shared)).await;
    let provider = Server::start(Role::Provider, Arc::clone(&shared)).await;
    let attacker = Server::start(Role::Attacker, Arc::clone(&shared)).await;
    {
        let mut state = shared.lock().unwrap();
        state.provider_url = provider.url.clone();
        state.attacker_url = attacker.url.clone();
    }
    let owner = owner_pg::PgTestFixture::start(
        Owner::Signoz,
        Some(owner_pg::Account {
            id: owner_pg::ACCOUNT_ID,
            alias: "fixture",
            base_url: &provider.url,
            credential: KEY,
        }),
    )
    .await;
    let port = unused_port();
    let mut process = Process(
        Command::new(env!("CARGO_BIN_EXE_briareus-signoz"))
            .env_clear()
            .envs(owner.envs())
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
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap();
    let base = format!("http://127.0.0.1:{port}");
    let mcp = format!("{base}/mcp");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "SigNoz process exited early"
        );
        if let Ok(response) = client.get(format!("{base}/health")).send().await
            && response.status().is_success()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "SigNoz health readiness timed out"
        );
        sleep(Duration::from_millis(50)).await;
    }
    let init_body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-03-26","capabilities":{},
        "clientInfo":{"name":"bad-origin","version":"1"}
    }});
    let bad_host = client
        .post(&mcp)
        .header(header::HOST, "attacker.example:9000")
        .header("Accept", "application/json, text/event-stream")
        .json(&init_body)
        .send()
        .await
        .unwrap();
    assert!(
        [400, 403].contains(&bad_host.status().as_u16()),
        "bad host: {}",
        bad_host.status()
    );
    let bad_origin = client
        .post(&mcp)
        .header(header::ORIGIN, "https://attacker.example")
        .header("Accept", "application/json, text/event-stream")
        .json(&init_body)
        .send()
        .await
        .unwrap();
    assert!(
        [400, 403].contains(&bad_origin.status().as_u16()),
        "bad origin: {}",
        bad_origin.status()
    );

    {
        shared.lock().unwrap().mode = Mode::Redirect;
    }
    let result = call_tool(&client, &mcp).await;
    assert!(is_error(&result));
    assert_private(&result);
    assert_eq!(
        shared.lock().unwrap().attacker_calls,
        0,
        "provider redirect was followed"
    );

    {
        shared.lock().unwrap().mode = Mode::Forbidden;
    }
    let result = call_tool(&client, &mcp).await;
    assert!(is_error(&result));
    assert!(result.to_string().contains("403"));
    assert_private(&result);

    {
        let mut state = shared.lock().unwrap();
        state.mode = Mode::Normal;
        state.provider_key = "different-fixture-key".into();
    }
    let result = call_tool(&client, &mcp).await;
    assert!(is_error(&result));
    assert!(result.to_string().contains("401"));
    assert_private(&result);

    {
        let mut state = shared.lock().unwrap();
        state.provider_key = KEY.into();
        state.mode = Mode::Malformed;
    }
    let result = call_tool(&client, &mcp).await;
    assert!(is_error(&result));
    assert!(!result.to_string().contains("not-json"));

    {
        shared.lock().unwrap().mode = Mode::Oversized;
    }
    let result = call_tool(&client, &mcp).await;
    assert!(is_error(&result));
    assert!(
        result.to_string().len() < 1000,
        "oversized provider body leaked"
    );

    {
        let mut state = shared.lock().unwrap();
        state.mode = Mode::Normal;
        state.provider = "github".into();
    }
    let before = shared.lock().unwrap().provider_calls;
    // A selector from another provider can never resolve in the owning
    // Signoz schema, even when stale Panel metadata disagrees.
    let result = call_tool_for(&client, &mcp, "00000000-0000-4000-8000-000000000002").await;
    assert!(is_error(&result));
    assert_private(&result);
    assert_eq!(
        shared.lock().unwrap().provider_calls,
        before,
        "cross-provider account reached upstream"
    );

    {
        let mut state = shared.lock().unwrap();
        state.provider = "signoz".into();
        state.account_key = "rotated-synthetic-key".into();
        state.provider_key = "rotated-synthetic-key".into();
    }
    let previous = owner
        .store
        .resolve(owner_pg::ACCOUNT_ID)
        .await
        .unwrap()
        .public;
    let mut updated = previous.clone();
    updated.revision += 1;
    owner
        .store
        .upsert(AccountMutation {
            public: updated,
            expected_revision: Some(previous.revision),
            credential: Some(Zeroizing::new("rotated-synthetic-key".into())),
        })
        .await
        .unwrap();
    let result = call_tool(&client, &mcp).await;
    assert!(!is_error(&result), "rotated credentials failed: {result}");
    assert_eq!(
        result["result"]["structuredContent"]["result"]["data"]["ok"],
        true
    );

    // Without a service token, a second independent process must fail before bind.
    let invalid = Process(
        Command::new(env!("CARGO_BIN_EXE_briareus-signoz"))
            .env_clear()
            .envs(owner.envs())
            .env("BRIAREUS_SERVICE_TOKEN", "")
            .env("PORT", unused_port().to_string())
            .env("OTEL_ENDPOINT", "")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut invalid = invalid;
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = invalid.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "missing token did not prevent startup"
        );
        sleep(Duration::from_millis(50)).await;
    };
    assert!(!status.success());

    let result = call_tool(&client, &mcp).await;
    assert!(
        !is_error(&result),
        "valid synthetic account failed: {result}"
    );
    assert!(
        !shared.lock().unwrap().crossed_authorization,
        "credentials crossed Panel/provider trust boundaries"
    );
    assert_eq!(
        shared.lock().unwrap().panel_calls,
        0,
        "an account lookup unexpectedly depended on Panel"
    );
}
