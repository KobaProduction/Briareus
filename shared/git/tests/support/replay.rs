use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::request::Parts,
    response::Response,
};
use briareus_git::{
    application::{SourceControl, SourceControlProvider},
    domain::Provider,
    mcp::SourceControlMcp,
    policy::{PolicyClient, RuntimePolicy},
};
use briareus_hand_core::{
    AccountDirectory, HandError, ResolvedAccount, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use rmcp::{
    RoleClient, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, GetPromptRequestParams, ReadResourceRequestParams,
    },
    service::RunningService,
    transport::streamable_http_client::{
        StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
    },
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Deserialize)]
struct Case {
    tool: String,
    arguments: Value,
    requests: Vec<Exchange>,
    expected: Value,
}
#[derive(Deserialize)]
struct Exchange {
    method: String,
    path: String,
    query: String,
    payload: Option<Value>,
    response: Reply,
}
#[derive(Deserialize)]
struct Reply {
    body: Value,
    status: u16,
    headers: std::collections::BTreeMap<String, String>,
}
struct Fixture {
    provider: Provider,
    origin: String,
    pending: Mutex<VecDeque<Exchange>>,
    differences: Mutex<Vec<String>>,
    policy_enabled: AtomicBool,
    account_enabled: AtomicBool,
    account_requests: AtomicUsize,
    panel_requests: AtomicUsize,
}
#[derive(Clone)]
struct OwnerFixtureDirectory(Arc<Fixture>);
impl AccountDirectory for OwnerFixtureDirectory {
    fn provider(&self) -> &str {
        self.0.provider.id()
    }

    async fn sources(&self) -> Result<Value, HandError> {
        self.0.account_requests.fetch_add(1, Ordering::SeqCst);
        Ok(json!({"sources":[{
            "id":"fixture", "alias":"fixture", "provider":self.provider(),
            "auth_type":if self.0.provider == Provider::GitHub {"github_token"} else {"private_token"},
            "base_url":self.0.origin, "enabled":true, "verify_tls":true
        }],"count":1}))
    }

    async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
        self.0.account_requests.fetch_add(1, Ordering::SeqCst);
        if selector != "fixture" {
            return Err(HandError::AccountUnavailable);
        }
        serde_json::from_value(json!({
            "id":"fixture", "alias":"fixture", "provider":self.provider(),
            "auth_type":if self.0.provider == Provider::GitHub {"github_token"} else {"private_token"},
            "base_url":self.0.origin, "credential":"fixture-token",
            "enabled":self.0.account_enabled.load(Ordering::SeqCst), "verify_tls":true
        })).map_err(|_| HandError::InvalidResponse)
    }
}
fn owner_policy_fixture(state: Arc<Fixture>) -> PolicyClient {
    PolicyClient::fixture(move |provider, _account_id| {
        if provider != state.provider {
            return Err(HandError::Configuration);
        }
        let enabled = state.policy_enabled.load(Ordering::SeqCst);
        Ok(RuntimePolicy {
            local_first_guidance: !enabled,
            local_git_transport_enabled: enabled,
            remote_source_mutations_enabled: enabled,
            ..RuntimePolicy::default()
        })
    })
}

fn response(
    status: u16,
    body: Value,
    headers: &std::collections::BTreeMap<String, String>,
) -> Response {
    let mut builder = Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }
    builder
        .body(if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        })
        .unwrap()
}
fn query(raw: &str) -> Vec<(String, String)> {
    let url = reqwest::Url::parse(&format!("http://example.test/?{raw}")).unwrap();
    let mut pairs = url.query_pairs().into_owned().collect::<Vec<_>>();
    pairs.sort();
    pairs
}
fn record_rejection(s: &Fixture, detail: String, status: u16, message: &str) -> Response {
    s.differences.lock().unwrap().push(detail);
    response(status, json!({"message":message}), &Default::default())
}

fn fixture_authorized(provider: Provider, parts: &Parts) -> bool {
    if provider == Provider::GitHub {
        parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            == Some("Bearer fixture-token")
    } else {
        parts
            .headers
            .get("private-token")
            .and_then(|v| v.to_str().ok())
            == Some("fixture-token")
    }
}

fn replay_mismatch(parts: &Parts, payload: &Option<Value>, expected: &Exchange) -> Option<String> {
    let path = parts.uri.path();
    let method = parts.method.as_str();
    let q = parts.uri.query().unwrap_or_default();
    if method == expected.method
        && path == expected.path
        && query(q) == query(&expected.query)
        && payload == &expected.payload
    {
        return None;
    }
    Some(format!(
        "request mismatch: expected {} {}?{} {:?}, actual {} {}?{} {:?}",
        expected.method, expected.path, expected.query, expected.payload, method, path, q, payload
    ))
}

fn replay_response(s: &Fixture, parts: &Parts, payload: Option<Value>) -> Response {
    let expected = s.pending.lock().unwrap().pop_front();
    let Some(exchange) = expected else {
        let detail = format!("unexpected {} {}", parts.method, parts.uri.path());
        return record_rejection(s, detail, 500, "unexpected request");
    };
    if let Some(detail) = replay_mismatch(parts, &payload, &exchange) {
        return record_rejection(s, detail, 500, "request mismatch");
    }
    if !fixture_authorized(s.provider, parts) {
        let detail = "selected account transport authentication mismatch".into();
        return record_rejection(s, detail, 401, "fixture auth mismatch");
    }
    let reply = exchange.response;
    response(reply.status, reply.body, &reply.headers)
}

async fn handler(State(s): State<Arc<Fixture>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    if parts.uri.path().starts_with("/internal/") {
        s.panel_requests.fetch_add(1, Ordering::SeqCst);
        let detail = "unexpected legacy Panel callback".into();
        return record_rejection(&s, detail, 404, "unsupported private route");
    }
    let raw = to_bytes(body, 1024 * 1024).await.unwrap();
    let payload: Option<Value> = if raw.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&raw).unwrap())
    };
    replay_response(&s, &parts, payload)
}

type FixtureClient = RunningService<RoleClient, ()>;

struct FixtureRuntime {
    state: Arc<Fixture>,
    client: FixtureClient,
    server: tokio::task::JoinHandle<()>,
    upstream: tokio::task::JoinHandle<()>,
}

fn fixture_state(provider: Provider, origin: String, pending: VecDeque<Exchange>) -> Arc<Fixture> {
    Arc::new(Fixture {
        provider,
        origin,
        pending: Mutex::new(pending),
        differences: Mutex::new(Vec::new()),
        policy_enabled: AtomicBool::new(true),
        account_enabled: AtomicBool::new(true),
        account_requests: AtomicUsize::new(0),
        panel_requests: AtomicUsize::new(0),
    })
}

fn fixture_telemetry(provider: Provider) -> Telemetry {
    Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "fixture".into(),
        scope: provider.id().into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

async fn start_fixture_listener(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (uri, server)
}

async fn connect_fixture(
    router: Router,
    state: Arc<Fixture>,
    upstream: tokio::task::JoinHandle<()>,
) -> FixtureRuntime {
    let (uri, server) = start_fixture_listener(router).await;
    let client = ()
        .serve(StreamableHttpClientTransport::from_config(
            StreamableHttpClientTransportConfig::with_uri(uri).reinit_on_expired_session(false),
        ))
        .await
        .unwrap();
    FixtureRuntime {
        state,
        client,
        server,
        upstream,
    }
}

fn fixture_mcp_router<P: SourceControlProvider + 'static>(
    state: &Arc<Fixture>,
    make: &impl Fn(&str) -> P,
) -> Router {
    let provider = state.provider;
    let directory = OwnerFixtureDirectory(state.clone());
    let telemetry = fixture_telemetry(provider);
    let mcp = SourceControlMcp::new(
        SourceControl::new(directory, make(&state.origin)).unwrap(),
        telemetry,
    )
    .with_policy(owner_policy_fixture(state.clone()));
    let identity = ServiceIdentity::new(provider.id(), provider.id(), "svc").unwrap();
    private_mcp_router(
        mcp,
        identity,
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    )
}

async fn start_fixture<P: SourceControlProvider + 'static>(
    provider: Provider,
    make: &impl Fn(&str) -> P,
    pending: VecDeque<Exchange>,
) -> FixtureRuntime {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let state = fixture_state(provider, origin, pending);
    let router = Router::new().fallback(handler).with_state(state.clone());
    let upstream = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    connect_fixture(fixture_mcp_router(&state, make), state, upstream).await
}

impl FixtureRuntime {
    async fn stop(self) {
        self.client.cancel().await.unwrap();
        self.server.abort();
        self.upstream.abort();
    }
}

fn fixture_call(name: &str, arguments: &Value) -> CallToolRequestParams {
    CallToolRequestParams::new(name.to_owned())
        .with_arguments(arguments.as_object().unwrap().clone())
}

fn case_differences(state: &Fixture, reply: CallToolResult, expected: &Value) -> Vec<String> {
    let mut differences = std::mem::take(&mut *state.differences.lock().unwrap());
    let left = state.pending.lock().unwrap().len();
    if left != 0 {
        differences.push(format!("{left} upstream calls not made"));
    }
    if reply.is_error.unwrap_or(false) {
        differences.push(format!("MCP error: {:?}", reply.content));
    } else if reply.structured_content.as_ref() != Some(expected) {
        differences.push(format!(
            "output mismatch: expected {} actual {}",
            expected,
            reply.structured_content.unwrap_or(Value::Null)
        ));
    }
    differences
}

async fn replay_case<P: SourceControlProvider + 'static>(
    provider: Provider,
    make: &impl Fn(&str) -> P,
    case: Case,
) -> Option<String> {
    let runtime = start_fixture(provider, make, case.requests.into()).await;
    let reply = runtime
        .client
        .call_tool(fixture_call(&case.tool, &case.arguments))
        .await
        .unwrap();
    let differences = case_differences(&runtime.state, reply, &case.expected);
    runtime.stop().await;
    (!differences.is_empty()).then(|| format!("{}: {}", case.tool, differences.join("; ")))
}

pub async fn replay<P: SourceControlProvider + 'static>(
    provider: Provider,
    make: impl Fn(&str) -> P,
    source: &str,
) {
    let cases: Vec<Case> = serde_json::from_str(source).unwrap();
    let mut failures = Vec::new();
    let total = cases.len();
    for case in cases {
        failures.extend(replay_case(provider, &make, case).await);
    }
    println!(
        "{}: {}/{} provider wire contract cases passed",
        provider.id(),
        total - failures.len(),
        total
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn assert_catalog(tools: &[rmcp::model::Tool], baseline: &Value, expected: &Value) {
    let expected_tools = baseline["tools"]
        .as_array()
        .unwrap()
        .iter()
        .chain(expected["tools"].as_array().unwrap());
    let expected_map: std::collections::BTreeMap<_, _> = expected_tools
        .map(|v| (v["name"].as_str().unwrap(), v.clone()))
        .collect();
    let actual_map: std::collections::BTreeMap<_, _> = tools
        .iter()
        .map(|t| (t.name.as_ref(), serde_json::to_value(t).unwrap()))
        .collect();
    assert_eq!(actual_map, expected_map);
}

async fn assert_resource_listings(client: &FixtureClient, expected: &Value) {
    assert_eq!(
        serde_json::to_value(client.list_all_resources().await.unwrap()).unwrap(),
        expected["resources"]
    );
    assert_eq!(
        serde_json::to_value(client.list_all_resource_templates().await.unwrap()).unwrap(),
        expected["templates"]
    );
    assert_eq!(
        serde_json::to_value(client.list_all_prompts().await.unwrap()).unwrap(),
        expected["prompts"]
    );
}

async fn assert_resource_contents(client: &FixtureClient, expected: &Value) {
    for (uri, contents) in expected["contents"].as_object().unwrap() {
        let result = client
            .read_resource(ReadResourceRequestParams::new(uri))
            .await
            .unwrap();
        assert_eq!(&serde_json::to_value(result.contents).unwrap(), contents);
    }
}

async fn assert_workflow_reply(client: &FixtureClient, expected: &Value) {
    let result = client
        .call_tool(CallToolRequestParams::new("read_project_workflow"))
        .await
        .unwrap();
    assert_eq!(
        result.structured_content.as_ref(),
        Some(&expected["workflow"])
    );
    assert_eq!(
        serde_json::to_value(&result.content[0]).unwrap()["text"],
        expected["text"]
    );
}

async fn assert_workflow_prompt(client: &FixtureClient, expected: &Value) {
    let prompt = client
        .get_prompt(GetPromptRequestParams::new("project_workflow"))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(prompt.messages).unwrap(),
        expected["prompt"]["messages"]
    );
    assert_eq!(
        prompt.description.as_deref(),
        expected["prompt"]["description"].as_str()
    );
}

async fn assert_cross_path_rejected(client: &FixtureClient, provider: Provider) {
    assert!(
        client
            .read_resource(ReadResourceRequestParams::new(format!(
                "skill://{}-repository-workflow/../../Cargo.toml",
                provider.id()
            )))
            .await
            .is_err()
    );
}

async fn assert_public_accounts(client: &FixtureClient) {
    let accounts = client
        .call_tool(CallToolRequestParams::new("accounts"))
        .await
        .unwrap();
    assert!(!accounts.is_error.unwrap_or(false));
    let public = accounts.structured_content.unwrap();
    assert_eq!(public["count"], 2);
    assert!(!public.to_string().contains("fixture-token"));
}

fn action_description(tools: &[rmcp::model::Tool]) -> Option<std::borrow::Cow<'_, str>> {
    tools
        .iter()
        .find(|t| t.name == "create_branch")
        .unwrap()
        .description
        .clone()
}

fn policy_mutation_checks() -> [(&'static str, Value); 3] {
    [
        (
            "create_branch",
            json!({"account_id":"fixture","repository":"team/repo","branch":"feature"}),
        ),
        (
            "authorize_local_git",
            json!({"account_id":"fixture","repository":"team/repo","destination":"projects/repo"}),
        ),
        (
            "push_local_git",
            json!({"account_id":"fixture","repository":"team/repo","destination":"projects/repo"}),
        ),
    ]
}

async fn assert_policy_denials(client: &FixtureClient, state: &Fixture) {
    let before = state.account_requests.load(Ordering::SeqCst);
    for (name, args) in policy_mutation_checks() {
        let reply = client.call_tool(fixture_call(name, &args)).await.unwrap();
        assert!(
            reply.is_error.unwrap_or(false),
            "{name} bypassed live policy"
        );
    }
    assert_eq!(state.account_requests.load(Ordering::SeqCst), before);
}

async fn assert_disabled_account_denied(
    client: &FixtureClient,
    state: &Fixture,
    provider: Provider,
) {
    state.account_enabled.store(false, Ordering::SeqCst);
    let (name, args) = match provider {
        Provider::GitHub => (
            "get_file",
            json!({"account_id":"fixture","repository":"team/repo","path":"file.txt"}),
        ),
        Provider::GitLab => (
            "project_status",
            json!({"account_id":"fixture","project":"team/repo"}),
        ),
    };
    let denied = client.call_tool(fixture_call(name, &args)).await.unwrap();
    assert!(denied.is_error.unwrap_or(false));
}

fn assert_no_legacy_callbacks(state: &Fixture) {
    assert!(state.differences.lock().unwrap().is_empty());
    assert_eq!(
        state.panel_requests.load(Ordering::SeqCst),
        0,
        "Gateway owns public MCP audit; no Panel callback should be emitted"
    );
}

async fn assert_surface_workflow(client: &FixtureClient, expected: &Value, provider: Provider) {
    assert_resource_listings(client, expected).await;
    assert_resource_contents(client, expected).await;
    assert_workflow_reply(client, expected).await;
    assert_workflow_prompt(client, expected).await;
    assert_cross_path_rejected(client, provider).await;
    assert_public_accounts(client).await;
}

async fn assert_enforced_surface(runtime: &FixtureRuntime, tools: &[rmcp::model::Tool]) {
    let state = &runtime.state;
    let client = &runtime.client;
    state.policy_enabled.store(false, Ordering::SeqCst);
    let updated = client.list_all_tools().await.unwrap();
    assert_ne!(action_description(tools), action_description(&updated));
    assert_policy_denials(client, state).await;
    assert_disabled_account_denied(client, state, state.provider).await;
    assert_no_legacy_callbacks(state);
}

/// The baseline records the public MCP contract, not executable retired code.
/// Exercise the real provider adapter with independent owner policy and Gateway-owned audit.
pub async fn surface<P: SourceControlProvider + 'static>(
    provider: Provider,
    make: impl Fn(&str) -> P,
    catalog: &str,
    workflow: &str,
) {
    let runtime = start_fixture(provider, &make, VecDeque::new()).await;
    let expected: Value = serde_json::from_str(workflow).unwrap();
    let baseline: Value = serde_json::from_str(catalog).unwrap();
    let tools = runtime.client.list_all_tools().await.unwrap();
    assert_catalog(&tools, &baseline, &expected);
    assert_surface_workflow(&runtime.client, &expected, provider).await;
    assert_enforced_surface(&runtime, &tools).await;
    runtime.stop().await;
}
