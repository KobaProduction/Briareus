//! Complete offline SigNoz MCP, audit, alert-policy and telemetry wire contract.
//! Uses the real binary and disposable local panel/provider/collector fixtures.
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
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use prost::Message;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::TcpListener as StdListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, task::JoinHandle, time::sleep};

const PANEL_TOKEN: &str = "synthetic-panel-token";
const KEY: &str = "synthetic-signoz-api-key";
const RULE_ID: &str = "018f0000-0000-7000-8000-000000000001";
const RULE_REV: &str = "2026-12-06T00:00:00Z";
const TEST_REQUEST_ID: &str = "18f00000-0000-4000-8000-000000000001";
const OTLP_BEARER: &str = "Bearer synthetic-otel-token";

// Decode the subset of OTLP wire tags asserted by this contract, rather than
// depending on the Python OpenTelemetry bindings or copying its runtime.
#[derive(Clone, PartialEq, Message)]
struct ExportLogsRequest {
    #[prost(message, repeated, tag = "1")]
    resource_logs: Vec<ResourceLogs>,
}
#[derive(Clone, PartialEq, Message)]
struct ResourceLogs {
    #[prost(message, repeated, tag = "2")]
    scope_logs: Vec<ScopeLogs>,
}
#[derive(Clone, PartialEq, Message)]
struct ScopeLogs {
    #[prost(message, repeated, tag = "2")]
    log_records: Vec<LogRecord>,
}
#[derive(Clone, PartialEq, Message)]
struct LogRecord {
    #[prost(int32, tag = "2")]
    severity_number: i32,
    #[prost(string, tag = "3")]
    severity_text: String,
    #[prost(message, repeated, tag = "6")]
    attributes: Vec<KeyValue>,
}
#[derive(Clone, PartialEq, Message)]
struct KeyValue {
    #[prost(string, tag = "1")]
    key: String,
    #[prost(message, optional, tag = "2")]
    value: Option<AnyString>,
}
#[derive(Clone, PartialEq, Message)]
struct AnyString {
    #[prost(string, tag = "1")]
    string_value: String,
}
#[derive(Clone, Debug)]
struct SeenLog {
    severity: String,
    number: i32,
    attrs: BTreeMap<String, String>,
}
#[derive(Clone, Debug)]
struct OtlpCapture {
    path: String,
    len: usize,
    authorized: bool,
    secret_found: bool,
    logs: Vec<SeenLog>,
}
#[derive(Clone, Debug)]
struct Request {
    method: String,
    path: String,
    payload: Value,
}
struct FixtureState {
    provider_url: String,
    requests: Vec<Request>,
    otlp: Vec<OtlpCapture>,
    logical_failure: bool,
    create_status: u16,
}
impl FixtureState {
    fn new() -> Self {
        Self {
            provider_url: String::new(),
            requests: Vec::new(),
            otlp: Vec::new(),
            logical_failure: false,
            create_status: 201,
        }
    }
}
#[derive(Clone, Copy)]
enum Role {
    Provider,
    Collector,
}
#[derive(Clone)]
struct HandlerState {
    role: Role,
    shared: Arc<Mutex<FixtureState>>,
}
fn rule() -> Value {
    json!({
        "id": RULE_ID,
        "updateAt": RULE_REV,
        "alert":"fixture",
        "alertType":"logs_based_alert",
        "ruleType":"threshold_rule",
        "schemaVersion":"v2alpha1",
        "disabled":true,
        "condition":{"compositeQuery":{"queries":[{"type":"builder_query",
            "spec":{"name":"A","signal":"logs"}}]},
            "thresholds":{"kind":"basic","spec":[{"name":"warning",
                "channels":["old"],"target":1,"op":"above","matchType":"atleast_once"}]}},
        "evaluation":{"kind":"rolling","spec":{"evalWindow":"5m","frequency":"1m"}},
        "notificationSettings":{"usePolicy":true}
    })
}
fn rule_payload() -> Value {
    let mut r = rule();
    r.as_object_mut().unwrap().remove("id");
    r.as_object_mut().unwrap().remove("updateAt");
    r
}
fn account_args(mut args: Value) -> Value {
    args.as_object_mut()
        .unwrap()
        .insert("account_id".into(), json!(owner_pg::ACCOUNT_ID));
    args
}
fn rule_args(args: Value) -> Value {
    let mut defaults = json!({
        "rule_id": RULE_ID,
        "expected_updated_at": RULE_REV,
        "confirm": true
    });
    defaults
        .as_object_mut()
        .unwrap()
        .extend(args.as_object().unwrap().clone());
    account_args(defaults)
}
fn respond(status: StatusCode, json_value: Value) -> Response {
    (status, axum::Json(json_value)).into_response()
}
fn mutation(state: &FixtureState, payload: Value, status: u16) -> Response {
    if status >= 400 {
        return respond(
            StatusCode::from_u16(status).unwrap(),
            json!({"status":"error","error":{"message":"synthetic-private-upstream-error"}}),
        );
    }
    if state.logical_failure {
        return respond(
            StatusCode::OK,
            json!({"status":"error","error":{"message":"must-not-leak-logical-error"}}),
        );
    }
    respond(
        StatusCode::from_u16(status).unwrap(),
        json!({"status":"success","data":payload}),
    )
}
fn alert_get(path: &str) -> Option<Value> {
    let response = match path {
        "/api/v2/rules" => json!([rule()]),
        p if p == format!("/api/v2/rules/{RULE_ID}") => rule(),
        p if p == format!("/api/v2/rules/{RULE_ID}/history/timeline") => {
            json!({"items":[],"total":0})
        }
        "/api/v1/alerts" => json!([]),
        "/api/v2/notification_channels" => json!({"channels":[{
            "id":"fixture", "displayName":"fixture-channel","kind":"telegram",
            "config":{"token":"must-not-leak"}}],"total":1}),
        _ => return None,
    };
    Some(json!({"status":"success","data":response}))
}
fn contains(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|window| window == needle)
}
fn decode_logs(bytes: &[u8]) -> Vec<SeenLog> {
    let parsed = ExportLogsRequest::decode(bytes).expect("OTLP logs protobuf wire");
    parsed
        .resource_logs
        .into_iter()
        .flat_map(|resource| resource.scope_logs)
        .flat_map(|scope| scope.log_records)
        .map(|record| SeenLog {
            severity: record.severity_text,
            number: record.severity_number,
            attrs: record
                .attributes
                .into_iter()
                .filter_map(|attr| attr.value.map(|v| (attr.key, v.string_value)))
                .collect(),
        })
        .collect()
}
fn collect_otlp(
    shared: &Arc<Mutex<FixtureState>>,
    path: &str,
    headers: &HeaderMap,
    body: &Bytes,
) -> Response {
    let capture = OtlpCapture {
        path: path.into(),
        len: body.len(),
        authorized: headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            == Some(OTLP_BEARER),
        secret_found: contains(body, KEY.as_bytes())
            || contains(body, PANEL_TOKEN.as_bytes())
            || contains(body, b"severity_text = "),
        logs: if path == "/v1/logs" {
            decode_logs(body)
        } else {
            Vec::new()
        },
    };
    shared.lock().unwrap().otlp.push(capture);
    StatusCode::OK.into_response()
}

fn provider_get_reply(path: &str, uri: &str) -> Response {
    if let Some(data) = alert_get(path) {
        respond(StatusCode::OK, data)
    } else if path.starts_with("/api/v1/fields/") {
        respond(StatusCode::OK, json!({"data":{"path":uri}}))
    } else {
        respond(StatusCode::NOT_FOUND, json!({}))
    }
}

fn provider_patch_reply(state: &FixtureState, value: &Value) -> Response {
    let mut merged = rule();
    if let Some(patch) = value.as_object() {
        merged.as_object_mut().unwrap().extend(patch.clone());
    }
    mutation(state, merged, 200)
}

fn provider_delete_reply(state: &FixtureState) -> Response {
    if state.logical_failure {
        mutation(state, Value::Null, 200)
    } else {
        StatusCode::NO_CONTENT.into_response()
    }
}

fn provider_reply(
    state: &FixtureState,
    method: Method,
    path: &str,
    uri: &str,
    value: &Value,
) -> Response {
    match method {
        Method::GET => provider_get_reply(path, uri),
        Method::POST if ["/api/v5/query_range", "/api/v1/services"].contains(&path) => {
            respond(StatusCode::OK, json!({"data":{"request":value}}))
        }
        Method::POST if path == "/api/v2/rules" => mutation(state, rule(), state.create_status),
        Method::POST if path == "/api/v2/rules/test" => respond(
            StatusCode::OK,
            json!({"status":"success","data":{"alertCount":1,"message":"notification sent"}}),
        ),
        Method::PATCH => provider_patch_reply(state, value),
        Method::DELETE => provider_delete_reply(state),
        _ => respond(StatusCode::NOT_FOUND, json!({})),
    }
}

fn handle_provider(
    shared: &Arc<Mutex<FixtureState>>,
    method: Method,
    uri: &axum::http::Uri,
    headers: &HeaderMap,
    body: &Bytes,
) -> Response {
    let authorized = headers.get("signoz-api-key").and_then(|v| v.to_str().ok()) == Some(KEY);
    if !authorized {
        return respond(StatusCode::UNAUTHORIZED, json!({}));
    }
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body).expect("synthetic JSON fixture request")
    };
    let mut state = shared.lock().unwrap();
    state.requests.push(Request {
        method: method.to_string(),
        path: uri.to_string(),
        payload: value.clone(),
    });
    provider_reply(&state, method, uri.path(), &uri.to_string(), &value)
}

async fn handler(
    State(HandlerState { role, shared }): State<HandlerState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match role {
        Role::Collector => collect_otlp(&shared, uri.path(), &headers, &body),
        Role::Provider => handle_provider(&shared, method, &uri, &headers, &body),
    }
}
struct FixtureServer {
    url: String,
    task: JoinHandle<()>,
}
impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl FixtureServer {
    async fn start(role: Role, shared: Arc<Mutex<FixtureState>>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .fallback(any(handler))
            .with_state(HandlerState { role, shared });
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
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

struct McpClient {
    http: reqwest::Client,
    url: String,
    session: Option<String>,
    next_id: u32,
}
impl McpClient {
    async fn connect(url: String) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap();
        let session = mcp_fixture::initialize(&http, &url, "native-signon-contract").await;
        Self {
            http,
            url,
            session,
            next_id: 2,
        }
    }
    async fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let response = mcp_fixture::post(&self.http, &self.url, self.session.as_deref())
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{method} HTTP {}",
            response.status()
        );
        let parsed = mcp_fixture::parse(&response.text().await.unwrap());
        assert_eq!(parsed["id"], id, "{method}: {parsed}");
        parsed
    }
    async fn call(&mut self, name: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name":name,"arguments":args}))
            .await
    }
}
fn success(response: &Value) -> bool {
    response["result"]["isError"] == false
}
fn assert_success(response: &Value, name: &str) {
    assert!(success(response), "{name} rejected: {response}");
}
fn assert_error(response: &Value, name: &str) {
    assert_eq!(
        response["result"]["isError"], true,
        "{name} unexpectedly succeeded: {response}"
    );
}
fn structured(response: &Value) -> &Value {
    &response["result"]["structuredContent"]
}
fn assert_private(response: &Value) {
    let encoded = response.to_string();
    assert!(
        !encoded.contains(PANEL_TOKEN),
        "panel token returned to MCP caller"
    );
    assert!(
        !encoded.contains(KEY),
        "provider credential returned to MCP caller"
    );
    assert!(
        !encoded.contains("must-not-leak"),
        "upstream private body returned to MCP caller"
    );
}
fn provider_mutations(state: &FixtureState) -> Vec<Request> {
    state
        .requests
        .iter()
        .filter(|r| {
            ["POST", "PATCH", "DELETE"].contains(&r.method.as_str())
                && r.path.starts_with("/api/v2/rules")
        })
        .cloned()
        .collect()
}
async fn tool(client: &mut McpClient, name: &str, args: Value, expect_ok: bool) -> Value {
    let result = client.call(name, args).await;
    if expect_ok {
        assert_success(&result, name);
    } else {
        assert_error(&result, name);
    }
    assert_private(&result);
    result
}
const EXPECTED_TOOLS: &[&str] = &[
    "get_help",
    "signoz_sources",
    "signoz_connection",
    "signoz_search_logs",
    "signoz_search_traces",
    "signoz_query_telemetry",
    "signoz_list_services",
    "signoz_field_keys",
    "signoz_field_values",
    "signoz_list_alert_rules",
    "signoz_get_alert_rule",
    "signoz_list_triggered_alerts",
    "signoz_get_alert_history",
    "signoz_list_notification_channels",
    "signoz_preview_alert",
    "signoz_create_alert",
    "signoz_update_alert",
    "signoz_set_alert_enabled",
    "signoz_delete_alert",
    "signoz_test_alert_notification",
];
const WRITE_TOOLS: &[&str] = &[
    "signoz_create_alert",
    "signoz_update_alert",
    "signoz_set_alert_enabled",
    "signoz_delete_alert",
    "signoz_test_alert_notification",
];

fn tool_output_schema(name: &str) -> Value {
    if name == "get_help" {
        json!({"$schema":"https://json-schema.org/draft/2020-12/schema"})
    } else if ["signoz_sources", "signoz_connection"].contains(&name) {
        json!({"type":"object","additionalProperties":{}})
    } else {
        json!({"type":"object","properties":{"result":{}},
            "required":["result"],"x-fastmcp-wrap-result":true})
    }
}

fn assert_account_id_required(tool: &Value, name: &str) {
    if matches!(name, "signoz_sources" | "get_help") {
        return;
    }
    assert!(
        tool["inputSchema"]["required"]
            .as_array()
            .is_some_and(|required| required.iter().any(|key| key == "account_id")),
        "account_id must be mandatory for {name}: {tool}"
    );
}

fn assert_tool_metadata(tool: &Value) {
    let name = tool["name"].as_str().expect("named MCP tool");
    assert_account_id_required(tool, name);
    assert_eq!(
        tool["outputSchema"],
        tool_output_schema(name),
        "output schema {name}"
    );
    assert_eq!(
        tool["annotations"]["readOnlyHint"],
        !WRITE_TOOLS.contains(&name),
        "readOnlyHint {name}"
    );
}

async fn check_tool_catalog(client: &mut McpClient) {
    let result = client.request("tools/list", json!({})).await;
    let tools = result["result"]["tools"]
        .as_array()
        .expect("SigNoz MCP tools");
    let names: BTreeSet<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("named MCP tool"))
        .collect();
    assert_eq!(tools.len(), EXPECTED_TOOLS.len());
    assert_eq!(names, EXPECTED_TOOLS.iter().copied().collect());
    for tool in tools {
        assert_tool_metadata(tool);
    }
}

async fn check_account_reads(client: &mut McpClient) {
    let sources = tool(client, "signoz_sources", json!({}), true).await;
    assert_eq!(structured(&sources)["count"], 1);
    let connection = tool(client, "signoz_connection", account_args(json!({})), true).await;
    assert_eq!(structured(&connection)["credential_configured"], true);
}

async fn check_log_wire(client: &mut McpClient) -> Value {
    let args = account_args(json!({
        "start_ms":100,"end_ms":200,"limit":17,"offset":2,
        "filter_expression":"severity_text = 'ERROR'"
    }));
    let response = tool(client, "signoz_search_logs", args, true).await;
    let expected: Value = serde_json::from_str(include_str!("fixtures/logs_query.json")).unwrap();
    assert_eq!(structured(&response)["result"]["data"]["request"], expected);
    response
}

async fn check_trace_wire(client: &mut McpClient) -> Value {
    let args = account_args(json!({
        "start_ms":100,"end_ms":200,"limit":17,"offset":2,
        "filter_expression":"service.name = 'api'"
    }));
    let response = tool(client, "signoz_search_traces", args, true).await;
    let expected: Value = serde_json::from_str(include_str!("fixtures/traces_query.json")).unwrap();
    assert_eq!(structured(&response)["result"]["data"]["request"], expected);
    response
}

async fn check_telemetry_query_wire(client: &mut McpClient) -> Value {
    let raw = json!({"requestType":"raw","variables":{},"compositeQuery":{"queries":[]}});
    let response = tool(
        client,
        "signoz_query_telemetry",
        account_args(json!({"query":raw})),
        true,
    )
    .await;
    assert_eq!(structured(&response)["result"]["data"]["request"], raw);
    response
}

async fn check_service_wire(client: &mut McpClient) -> Value {
    let response = tool(
        client,
        "signoz_list_services",
        account_args(json!({
            "start":"2026-11-11T00:00:00Z","end":"1794441600000"
        })),
        true,
    )
    .await;
    assert_eq!(
        structured(&response)["result"]["data"]["request"],
        json!({"start":"1794355200000000000","end":"1794441600000000000"})
    );
    response
}

async fn check_field_keys_wire(client: &mut McpClient) -> Value {
    let response = tool(
        client,
        "signoz_field_keys",
        account_args(json!({
            "signal":"logs","search_text":"http"
        })),
        true,
    )
    .await;
    assert!(
        structured(&response)["result"]["data"]["path"]
            .as_str()
            .is_some_and(|path| path.contains("searchText=http"))
    );
    response
}

async fn check_field_values_wire(client: &mut McpClient) -> Value {
    let response = tool(
        client,
        "signoz_field_values",
        account_args(json!({
            "signal":"logs","name":"service.name"
        })),
        true,
    )
    .await;
    assert!(
        structured(&response)["result"]["data"]["path"]
            .as_str()
            .is_some_and(|path| path.contains("name=service.name"))
    );
    response
}

async fn check_logs_and_traces(client: &mut McpClient) -> (Value, Value) {
    (check_log_wire(client).await, check_trace_wire(client).await)
}

async fn check_query_range_and_services(client: &mut McpClient) -> (Value, Value) {
    (
        check_telemetry_query_wire(client).await,
        check_service_wire(client).await,
    )
}

async fn check_field_endpoints(client: &mut McpClient) -> (Value, Value) {
    (
        check_field_keys_wire(client).await,
        check_field_values_wire(client).await,
    )
}

fn assert_raw_and_structured_match(response: &Value) {
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("raw result text");
    let decoded: Value = serde_json::from_str(text).unwrap();
    assert_eq!(
        decoded,
        structured(response)["result"],
        "raw and structured results must match"
    );
}

async fn check_invalid_read_requests(client: &mut McpClient) {
    let inverted = tool(
        client,
        "signoz_search_logs",
        account_args(json!({"start_ms":200,"end_ms":100})),
        false,
    )
    .await;
    assert_error(&inverted, "inverted query range");
    tool(
        client,
        "signoz_connection",
        json!({"account_id":"missing"}),
        false,
    )
    .await;
}

async fn check_catalog_and_wire(client: &mut McpClient) {
    check_tool_catalog(client).await;
    check_account_reads(client).await;
    let (logs, traces) = check_logs_and_traces(client).await;
    let (query, services) = check_query_range_and_services(client).await;
    let (keys, values) = check_field_endpoints(client).await;
    for response in [&logs, &traces, &query, &services, &keys, &values] {
        assert_raw_and_structured_match(response);
    }
    check_invalid_read_requests(client).await;
}

fn assert_no_panel_audit(shared: &Arc<Mutex<FixtureState>>) {
    let calls = shared.lock().unwrap();
    let events: Vec<_> = calls
        .requests
        .iter()
        .filter(|request| request.method == "POST" && request.path == "/internal/events/batch")
        .map(|request| request.payload.clone())
        .collect();
    assert!(
        events.is_empty(),
        "Hand must not publish MCP audit to Control Panel"
    );
}

fn assert_health_contract(health: &Value) {
    assert_eq!(health["audit_owner"], "gateway");
    assert_eq!(health["enabled"], false);
    assert_eq!(health["otel_enabled"], true);
    for key in [
        "queued_events",
        "accepted_events",
        "accepted_batches",
        "failed_batches",
        "dropped_events",
    ] {
        assert_eq!(health[key], 0, "{key}");
    }
    for secret in [PANEL_TOKEN, KEY, owner_pg::ACCOUNT_ID, "logs", "provider"] {
        assert!(
            !health.to_string().contains(secret),
            "health exposes {secret}"
        );
    }
}

fn available_otel_signals(shared: &Arc<Mutex<FixtureState>>) -> BTreeSet<String> {
    shared
        .lock()
        .unwrap()
        .otlp
        .iter()
        .map(|request| request.path.clone())
        .collect()
}

async fn assert_observability_health(http: &reqwest::Client, port: u16) {
    let health: Value = http
        .get(format!("http://127.0.0.1:{port}/health/observability"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_health_contract(&health);
}

async fn await_all_otel_signals(shared: &Arc<Mutex<FixtureState>>) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let signals = available_otel_signals(shared);
        if ["/v1/traces", "/v1/logs", "/v1/metrics"]
            .iter()
            .all(|required| signals.contains(*required))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "missing OTLP signals: {signals:?}"
        );
        sleep(Duration::from_millis(60)).await;
    }
}

fn assert_otel_transport(shared: &Arc<Mutex<FixtureState>>) {
    for record in &shared.lock().unwrap().otlp {
        assert!(record.len > 0, "empty OTLP {}", record.path);
        assert!(
            record.authorized,
            "bad collector authentication {}",
            record.path
        );
        assert!(
            !record.secret_found,
            "OTLP leaked filters/secrets {}",
            record.path
        );
    }
}

async fn check_audit_and_otel(
    shared: &Arc<Mutex<FixtureState>>,
    http: &reqwest::Client,
    port: u16,
) {
    // Gateway, never Panel, owns public MCP audit; Hand exports OTLP directly.
    assert_no_panel_audit(shared);
    assert_observability_health(http, port).await;
    await_all_otel_signals(shared).await;
    assert_otel_transport(shared);
}

async fn check_rule_catalog(client: &mut McpClient) {
    let rules = tool(
        client,
        "signoz_list_alert_rules",
        account_args(json!({})),
        true,
    )
    .await;
    assert_eq!(structured(&rules)["result"]["data"]["total"], 1);
    tool(
        client,
        "signoz_get_alert_rule",
        account_args(json!({"rule_id":RULE_ID})),
        true,
    )
    .await;
}

async fn check_channel_catalog(client: &mut McpClient) {
    let channels = tool(
        client,
        "signoz_list_notification_channels",
        account_args(json!({})),
        true,
    )
    .await;
    assert!(!channels.to_string().contains("must-not-leak"));
    tool(
        client,
        "signoz_list_triggered_alerts",
        account_args(json!({})),
        true,
    )
    .await;
}

async fn check_history_and_preview(client: &mut McpClient) {
    tool(
        client,
        "signoz_get_alert_history",
        account_args(json!({
            "rule_id":RULE_ID,"start_ms":1,"end_ms":2
        })),
        true,
    )
    .await;
    tool(
        client,
        "signoz_preview_alert",
        account_args(json!({
            "rule":rule_payload(),"start_ms":1,"end_ms":2
        })),
        true,
    )
    .await;
}

async fn submit_authorized_rules(client: &mut McpClient) {
    for (name, args) in [
        (
            "signoz_create_alert",
            account_args(json!({"rule":rule_payload(),"confirm":true})),
        ),
        (
            "signoz_update_alert",
            rule_args(json!({"patch":{"description":"fixture update"}})),
        ),
        (
            "signoz_set_alert_enabled",
            rule_args(json!({"enabled":true})),
        ),
    ] {
        tool(client, name, args, true).await;
    }
}

async fn check_alert_reads(client: &mut McpClient) {
    check_rule_catalog(client).await;
    check_channel_catalog(client).await;
    check_history_and_preview(client).await;
}

async fn check_pregrant_denials(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
) -> usize {
    let before = provider_mutations(&shared.lock().unwrap()).len();
    tool(
        client,
        "signoz_set_alert_enabled",
        rule_args(json!({"enabled":true})),
        false,
    )
    .await;
    tool(
        client,
        "signoz_create_alert",
        account_args(json!({"rule":rule_payload(),"confirm":true})),
        false,
    )
    .await;
    assert_eq!(provider_mutations(&shared.lock().unwrap()).len(), before);
    before
}

async fn check_stale_and_unconfirmed(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    before: usize,
) {
    for args in [
        rule_args(json!({"expected_updated_at":"stale","enabled":true})),
        rule_args(json!({"confirm":false,"enabled":true})),
    ] {
        tool(client, "signoz_set_alert_enabled", args, false).await;
    }
    assert_eq!(provider_mutations(&shared.lock().unwrap()).len(), before);
}

async fn check_authorized_rule_writes(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    before: usize,
) -> Value {
    submit_authorized_rules(client).await;
    let delivery = rule_args(json!({"channel":"fixture-channel","request_id":TEST_REQUEST_ID}));
    tool(
        client,
        "signoz_test_alert_notification",
        delivery.clone(),
        false,
    )
    .await;
    assert_eq!(
        provider_mutations(&shared.lock().unwrap()).len(),
        before + 3
    );
    delivery
}

fn assert_direct_test_delivery(shared: &Arc<Mutex<FixtureState>>) {
    let mutations = provider_mutations(&shared.lock().unwrap());
    let dispatched = mutations.last().expect("notification sent");
    assert_eq!(dispatched.path, "/api/v2/rules/test");
    assert_ne!(dispatched.payload["alert"], rule()["alert"]);
    assert_eq!(
        dispatched.payload["notificationSettings"]["usePolicy"],
        false
    );
    assert_eq!(
        dispatched.payload["condition"]["thresholds"]["spec"][0]["channels"],
        json!(["fixture-channel"])
    );
}

async fn check_notification_delivery(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    owner: &owner_pg::PgTestFixture,
    delivery: Value,
    before: usize,
) {
    owner
        .set_signoz_grant(owner_pg::SignozGrantMode::RulesAndNotifications)
        .await;
    tool(
        client,
        "signoz_test_alert_notification",
        delivery.clone(),
        true,
    )
    .await;
    tool(client, "signoz_test_alert_notification", delivery, false).await;
    assert_direct_test_delivery(shared);
    tool(client, "signoz_delete_alert", rule_args(json!({})), true).await;
    assert_eq!(
        provider_mutations(&shared.lock().unwrap()).len(),
        before + 5
    );
}

async fn check_revoked_write_denial(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    owner: &owner_pg::PgTestFixture,
    before: usize,
) {
    owner
        .set_signoz_grant(owner_pg::SignozGrantMode::Denied)
        .await;
    tool(
        client,
        "signoz_set_alert_enabled",
        rule_args(json!({"enabled":true})),
        false,
    )
    .await;
    assert_eq!(
        provider_mutations(&shared.lock().unwrap()).len(),
        before + 5
    );
}

async fn check_alert_permissions(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    owner: &owner_pg::PgTestFixture,
) {
    check_alert_reads(client).await;
    let before = check_pregrant_denials(client, shared).await;
    owner
        .set_signoz_grant(owner_pg::SignozGrantMode::RulesOnly)
        .await;
    check_stale_and_unconfirmed(client, shared, before).await;
    let delivery = check_authorized_rule_writes(client, shared, before).await;
    check_notification_delivery(client, shared, owner, delivery, before).await;
    check_revoked_write_denial(client, shared, owner, before).await;
}

fn rejected_mutations() -> [(&'static str, Value); 4] {
    [
        (
            "signoz_create_alert",
            account_args(json!({"rule":rule_payload(),"confirm":true})),
        ),
        (
            "signoz_update_alert",
            rule_args(json!({"patch":{"description":"fixture"}})),
        ),
        (
            "signoz_set_alert_enabled",
            rule_args(json!({"enabled":true})),
        ),
        ("signoz_delete_alert", rule_args(json!({}))),
    ]
}

fn assert_provider_status(result: &Value, code: u16) {
    assert!(
        result.to_string().contains(&format!("HTTP {code}")),
        "status {code}: {result}"
    );
    assert!(
        !result
            .to_string()
            .contains("synthetic-private-upstream-error")
    );
}

async fn check_logical_rejection(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    owner: &owner_pg::PgTestFixture,
) {
    shared.lock().unwrap().logical_failure = true;
    owner
        .set_signoz_grant(owner_pg::SignozGrantMode::RulesOnly)
        .await;
    for (name, args) in rejected_mutations() {
        tool(client, name, args, false).await;
    }
    shared.lock().unwrap().logical_failure = false;
}

async fn check_provider_status_rejections(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
) {
    for code in [403, 400, 503] {
        shared.lock().unwrap().create_status = code;
        let result = tool(
            client,
            "signoz_create_alert",
            account_args(json!({"rule":rule_payload(),"confirm":true})),
            false,
        )
        .await;
        assert_provider_status(&result, code);
    }
    shared.lock().unwrap().create_status = 201;
}

async fn check_invalid_channel_rejection(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    owner: &owner_pg::PgTestFixture,
) {
    let before = provider_mutations(&shared.lock().unwrap()).len();
    let mut invalid_rule = rule_payload();
    invalid_rule["notificationSettings"]["usePolicy"] = json!(false);
    invalid_rule["condition"]["thresholds"]["spec"][0]["channels"] = json!([]);
    let invalid = tool(
        client,
        "signoz_create_alert",
        account_args(json!({
            "rule":invalid_rule,"confirm":true
        })),
        false,
    )
    .await;
    assert!(invalid.to_string().contains("requires a channel"));
    assert_eq!(provider_mutations(&shared.lock().unwrap()).len(), before);
    owner
        .set_signoz_grant(owner_pg::SignozGrantMode::Denied)
        .await;
}

fn observed_create_outcomes(shared: &Arc<Mutex<FixtureState>>) -> BTreeSet<OtelOutcome> {
    let state = shared.lock().unwrap();
    let mut seen = BTreeSet::new();
    for capture in &state.otlp {
        for log in &capture.logs {
            if log.attrs.get("mcp.tool").map(String::as_str) == Some("signoz_create_alert") {
                seen.insert((
                    log.severity.clone(),
                    log.number,
                    log.attrs.get("error.type").cloned().unwrap_or_default(),
                    log.attrs.get("mcp.outcome").cloned().unwrap_or_default(),
                ));
            }
        }
    }
    seen
}

type OtelOutcome = (String, i32, String, String);

fn required_otel_outcomes_seen(seen: &BTreeSet<OtelOutcome>) -> bool {
    [
        ("WARNING", 13, "Forbidden", "caller_rejected"),
        ("ERROR", 17, "400", "error"),
        ("ERROR", 17, "503", "error"),
    ]
    .iter()
    .all(|(severity, number, kind, outcome)| {
        seen.contains(&(
            severity.to_string(),
            *number,
            kind.to_string(),
            outcome.to_string(),
        ))
    })
}

async fn wait_for_typed_otel_outcomes(shared: &Arc<Mutex<FixtureState>>) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let seen = observed_create_outcomes(shared);
        if required_otel_outcomes_seen(&seen) {
            assert!(!seen.contains(&("ERROR".into(), 17, "Forbidden".into(), "error".into())));
            return;
        }
        assert!(
            Instant::now() < deadline,
            "typed SigNoz OTLP outcomes missing: {seen:?}"
        );
        sleep(Duration::from_millis(70)).await;
    }
}

async fn check_mutation_failure_classification(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
    owner: &owner_pg::PgTestFixture,
) {
    check_logical_rejection(client, shared, owner).await;
    check_provider_status_rejections(client, shared).await;
    check_invalid_channel_rejection(client, shared, owner).await;
    wait_for_typed_otel_outcomes(shared).await;
}

struct WireHarness {
    shared: Arc<Mutex<FixtureState>>,
    owner: owner_pg::PgTestFixture,
    _provider: FixtureServer,
    _collector: FixtureServer,
    _process: Process,
    http: reqwest::Client,
    port: u16,
}

async fn owner_fixture(url: &str) -> owner_pg::PgTestFixture {
    owner_pg::PgTestFixture::start(
        ProviderHand::Signoz,
        Some(owner_pg::Account {
            id: owner_pg::ACCOUNT_ID,
            alias: "fixture",
            base_url: url,
            credential: KEY,
        }),
    )
    .await
}

fn spawn_signoz(owner: &owner_pg::PgTestFixture, collector: &FixtureServer, port: u16) -> Process {
    let bearer = OTLP_BEARER.strip_prefix("Bearer ").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-signoz"));
    command
        .env_clear()
        .envs(owner.envs())
        .env("BRIAREUS_SERVICE_TOKEN", PANEL_TOKEN)
        .env("PORT", port.to_string())
        .env("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*")
        .env("OTEL_ENDPOINT", &collector.url)
        .env("OTEL_BEARER_TOKEN", bearer)
        .env("OTEL_METRIC_EXPORT_INTERVAL_MS", "1000")
        .env("OTEL_SERVICE_NAME", "briareus-signoz-test")
        .env("DEPLOYMENT_ENVIRONMENT", "test")
        .env("RUST_MCP_DISCOVERY_ENABLED", "false")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Process(command.spawn().unwrap())
}

async fn await_wire_health(process: &mut Process, http: &reqwest::Client, port: u16) {
    let endpoint = format!("http://127.0.0.1:{port}/health");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "SigNoz process exited early"
        );
        if let Ok(response) = http.get(&endpoint).send().await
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

impl WireHarness {
    async fn fixtures(
        shared: &Arc<Mutex<FixtureState>>,
    ) -> (FixtureServer, FixtureServer, owner_pg::PgTestFixture) {
        let provider = FixtureServer::start(Role::Provider, Arc::clone(shared)).await;
        shared.lock().unwrap().provider_url = provider.url.clone();
        let collector = FixtureServer::start(Role::Collector, Arc::clone(shared)).await;
        let owner = owner_fixture(&provider.url).await;
        (provider, collector, owner)
    }

    fn http_client() -> reqwest::Client {
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap()
    }

    async fn start() -> Self {
        let shared = Arc::new(Mutex::new(FixtureState::new()));
        let (provider, collector, owner) = Self::fixtures(&shared).await;
        let port = unused_port();
        let mut process = spawn_signoz(&owner, &collector, port);
        let http = Self::http_client();
        await_wire_health(&mut process, &http, port).await;
        Self {
            shared,
            owner,
            _provider: provider,
            _collector: collector,
            _process: process,
            http,
            port,
        }
    }

    fn assert_panel_account_independence(&self) {
        assert!(
            !self
                .shared
                .lock()
                .unwrap()
                .requests
                .iter()
                .any(|request| request.path.starts_with("/internal/accounts")),
            "SigNoz account resolution unexpectedly requested Panel credentials"
        );
    }

    fn mcp_url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }
}

#[tokio::test]
async fn real_synthetic_mcp_provider_alert_audit_and_otel_contracts() {
    let harness = WireHarness::start().await;
    let mut client = McpClient::connect(harness.mcp_url()).await;
    check_catalog_and_wire(&mut client).await;
    check_audit_and_otel(&harness.shared, &harness.http, harness.port).await;
    check_alert_permissions(&mut client, &harness.shared, &harness.owner).await;
    check_mutation_failure_classification(&mut client, &harness.shared, &harness.owner).await;
    harness.assert_panel_account_independence();
}
