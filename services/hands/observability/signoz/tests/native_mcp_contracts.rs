//! Complete offline SigNoz MCP, audit, alert-policy and telemetry wire contract.
//! Uses the real binary and disposable local panel/provider/collector fixtures.
#![cfg(unix)]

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
    writes: bool,
    delivery: bool,
    logical_failure: bool,
    create_status: u16,
}
impl FixtureState {
    fn new() -> Self {
        Self {
            provider_url: String::new(),
            requests: Vec::new(),
            otlp: Vec::new(),
            writes: false,
            delivery: false,
            logical_failure: false,
            create_status: 201,
        }
    }
}
#[derive(Clone, Copy)]
enum Role {
    Panel,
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
        .insert("account_id".into(), json!("test-id"));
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
            json!({
                "status":"error", "error":{"message":"synthetic-private-upstream-error"}
            }),
        );
    }
    if state.logical_failure {
        return respond(
            StatusCode::OK,
            json!({
                "status":"error", "error":{"message":"must-not-leak-logical-error"}
            }),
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
async fn handler(
    State(HandlerState { role, shared }): State<HandlerState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path();
    if let Role::Collector = role {
        let captured = OtlpCapture {
            path: path.into(),
            len: body.len(),
            authorized: headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                == Some(OTLP_BEARER),
            secret_found: contains(&body, KEY.as_bytes())
                || contains(&body, PANEL_TOKEN.as_bytes())
                || contains(&body, b"severity_text = "),
            logs: if path == "/v1/logs" {
                decode_logs(&body)
            } else {
                Vec::new()
            },
        };
        shared.lock().unwrap().otlp.push(captured);
        return StatusCode::OK.into_response();
    }
    let authorized = match role {
        Role::Panel => {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                == Some("Bearer synthetic-panel-token")
        }
        Role::Provider => headers.get("signoz-api-key").and_then(|v| v.to_str().ok()) == Some(KEY),
        Role::Collector => unreachable!(),
    };
    if !authorized {
        return respond(StatusCode::UNAUTHORIZED, json!({}));
    }
    let value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).expect("synthetic JSON fixture request")
    };
    let mut state = shared.lock().unwrap();
    state.requests.push(Request {
        method: method.to_string(),
        path: uri.to_string(),
        payload: value.clone(),
    });
    match (role, method) {
        (Role::Panel, Method::GET) => {
            let account = json!({"id":"test-id","alias":"fixture","provider":"signoz",
                "auth_type":"signoz_api_key","base_url":state.provider_url,
                "credential":KEY,"verify_tls":true,"enabled":true,
                "created_at":"created","updated_at":"updated"});
            match path {
                "/internal/accounts" => {
                    respond(StatusCode::OK, json!({"accounts":[account],"count":1}))
                }
                "/internal/accounts/test-id/resolve" => respond(StatusCode::OK, account),
                "/internal/runtime-settings/signoz" => respond(
                    StatusCode::OK,
                    json!({
                        "account_id":"test-id","account_revision":"updated",
                        "writes_enabled":state.writes,"test_notifications_enabled":state.delivery
                    }),
                ),
                _ => respond(StatusCode::NOT_FOUND, json!({})),
            }
        }
        (Role::Provider, Method::GET) => {
            if let Some(data) = alert_get(path) {
                respond(StatusCode::OK, data)
            } else if path.starts_with("/api/v1/fields/") {
                respond(StatusCode::OK, json!({"data":{"path":uri.to_string()}}))
            } else {
                respond(StatusCode::NOT_FOUND, json!({}))
            }
        }
        (Role::Panel, Method::POST) if path == "/internal/events/batch" => {
            StatusCode::NO_CONTENT.into_response()
        }
        (Role::Provider, Method::POST)
            if ["/api/v5/query_range", "/api/v1/services"].contains(&path) =>
        {
            respond(StatusCode::OK, json!({"data":{"request":value}}))
        }
        (Role::Provider, Method::POST) if path == "/api/v2/rules" => {
            mutation(&state, rule(), state.create_status)
        }
        (Role::Provider, Method::POST) if path == "/api/v2/rules/test" => respond(
            StatusCode::OK,
            json!({"status":"success","data":{"alertCount":1,"message":"notification sent"}}),
        ),
        (Role::Provider, Method::PATCH) => {
            let mut merged = rule();
            if let Some(patch) = value.as_object() {
                merged.as_object_mut().unwrap().extend(patch.clone());
            }
            mutation(&state, merged, 200)
        }
        (Role::Provider, Method::DELETE) => {
            if state.logical_failure {
                mutation(&state, Value::Null, 200)
            } else {
                StatusCode::NO_CONTENT.into_response()
            }
        }
        _ => respond(StatusCode::NOT_FOUND, json!({})),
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

fn mcp_json(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .find_map(|data| serde_json::from_str::<Value>(data).ok())
            .expect("MCP JSON/SSE frame")
    })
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
        let response = http
            .post(&url)
            .header("Accept", "application/json, text/event-stream")
            .json(
                &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                    "protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"native-signon-contract","version":"1"}
                }}),
            )
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "MCP init HTTP {}",
            response.status()
        );
        let session = response
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let result = mcp_json(&response.text().await.unwrap());
        assert_eq!(result["result"]["serverInfo"]["name"], "signoz");
        Self {
            http,
            url,
            session,
            next_id: 2,
        }
    }
    async fn request(&mut self, method: &str, params: Value) -> Value {
        let mut req = self
            .http
            .post(&self.url)
            .header("Accept", "application/json, text/event-stream");
        if let Some(session) = self.session.as_deref() {
            req = req.header("Mcp-Session-Id", session);
        }
        let id = self.next_id;
        self.next_id += 1;
        let response = req
            .json(&json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}))
            .send()
            .await
            .unwrap();
        assert!(
            response.status().is_success(),
            "{method} HTTP {}",
            response.status()
        );
        let parsed = mcp_json(&response.text().await.unwrap());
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
async fn check_catalog_and_wire(client: &mut McpClient) {
    let tools = client.request("tools/list", json!({})).await;
    let tools = tools["result"]["tools"].as_array().expect("19 MCP tools");
    let expected = [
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
    let writes = [
        "signoz_create_alert",
        "signoz_update_alert",
        "signoz_set_alert_enabled",
        "signoz_delete_alert",
        "signoz_test_alert_notification",
    ];
    let names: BTreeSet<&str> = tools
        .iter()
        .map(|t| t["name"].as_str().expect("named MCP tool"))
        .collect();
    assert_eq!(names, expected.into_iter().collect());
    for t in tools {
        let name = t["name"].as_str().unwrap();
        if name != "signoz_sources" {
            assert!(
                t["inputSchema"]["required"]
                    .as_array()
                    .is_some_and(|required| required.iter().any(|key| key == "account_id")),
                "account_id must be mandatory for {name}: {t}"
            );
        }
        let object_schema = json!({"type":"object","additionalProperties":{}});
        let wrapped_schema = json!({"type":"object","properties":{"result":{}},
            "required":["result"],"x-fastmcp-wrap-result":true});
        let expected_schema = if ["signoz_sources", "signoz_connection"].contains(&name) {
            object_schema
        } else {
            wrapped_schema
        };
        assert_eq!(t["outputSchema"], expected_schema, "output schema {name}");
        assert_eq!(
            t["annotations"]["readOnlyHint"],
            !writes.contains(&name),
            "readOnlyHint {name}"
        );
    }
    let sources = tool(client, "signoz_sources", json!({}), true).await;
    assert_eq!(structured(&sources)["count"], 1);
    let connection = tool(client, "signoz_connection", account_args(json!({})), true).await;
    assert_eq!(structured(&connection)["credential_configured"], true);

    let mut args = account_args(json!({
        "start_ms":100,"end_ms":200,"limit":17,"offset":2,
        "filter_expression":"severity_text = 'ERROR'"
    }));
    let logs = tool(client, "signoz_search_logs", args.clone(), true).await;
    let expected_logs: Value =
        serde_json::from_str(include_str!("fixtures/logs_query.json")).unwrap();
    assert_eq!(
        structured(&logs)["result"]["data"]["request"],
        expected_logs
    );
    args["filter_expression"] = json!("service.name = 'api'");
    let traces = tool(client, "signoz_search_traces", args, true).await;
    let expected_traces: Value =
        serde_json::from_str(include_str!("fixtures/traces_query.json")).unwrap();
    assert_eq!(
        structured(&traces)["result"]["data"]["request"],
        expected_traces
    );
    let raw = json!({"requestType":"raw","variables":{},"compositeQuery":{"queries":[]}});
    let query = tool(
        client,
        "signoz_query_telemetry",
        account_args(json!({"query":raw})),
        true,
    )
    .await;
    assert_eq!(structured(&query)["result"]["data"]["request"], raw);
    let services = tool(
        client,
        "signoz_list_services",
        account_args(json!({
            "start":"2026-11-11T00:00:00Z","end":"1794441600000"
        })),
        true,
    )
    .await;
    assert_eq!(
        structured(&services)["result"]["data"]["request"],
        json!({
            "start":"1794355200000000000","end":"1794441600000000000"
        })
    );
    let keys = tool(
        client,
        "signoz_field_keys",
        account_args(json!({
            "signal":"logs", "search_text":"http"
        })),
        true,
    )
    .await;
    assert!(
        structured(&keys)["result"]["data"]["path"]
            .as_str()
            .is_some_and(|p| p.contains("searchText=http"))
    );
    let values = tool(
        client,
        "signoz_field_values",
        account_args(json!({
            "signal":"logs", "name":"service.name"
        })),
        true,
    )
    .await;
    assert!(
        structured(&values)["result"]["data"]["path"]
            .as_str()
            .is_some_and(|p| p.contains("name=service.name"))
    );
    for response in [&logs, &traces, &query, &services, &keys, &values] {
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
    let inverted = tool(
        client,
        "signoz_search_logs",
        account_args(json!({
            "start_ms":200,"end_ms":100
        })),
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

async fn check_audit_and_otel(
    shared: &Arc<Mutex<FixtureState>>,
    http: &reqwest::Client,
    port: u16,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let events = loop {
        let events: Vec<Value> = shared
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|r| r.method == "POST" && r.path == "/internal/events/batch")
            .flat_map(|r| r.payload["events"].as_array().cloned().unwrap_or_default())
            .collect();
        if events.len() >= 10 {
            break events;
        }
        assert!(
            Instant::now() < deadline,
            "audit batches missing: {}",
            events.len()
        );
        sleep(Duration::from_millis(50)).await;
    };
    let health: Value = http
        .get(format!("http://127.0.0.1:{port}/health/observability"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["enabled"], true);
    assert_eq!(health["otel_enabled"], true);
    assert!(health["accepted_events"].as_u64().unwrap() >= 10);
    assert!(health["accepted_batches"].as_u64().unwrap() >= 1);
    for key in ["queued_events", "failed_batches", "dropped_events"] {
        assert_eq!(health[key], 0, "{key}");
    }
    for secret in [PANEL_TOKEN, KEY, "test-id", "logs", "provider"] {
        assert!(
            !health.to_string().contains(secret),
            "health exposes {secret}"
        );
    }
    let by_tool: BTreeMap<String, Value> = events
        .iter()
        .map(|event| (event["tool"].as_str().unwrap().to_owned(), event.clone()))
        .collect();
    for (name, status) in [
        ("signoz_search_logs", "error"),
        ("signoz_connection", "error"),
        ("signoz_sources", "success"),
        ("signoz_field_keys", "success"),
    ] {
        assert_eq!(by_tool[name]["status"], status, "audit {name}");
    }
    assert_eq!(by_tool["signoz_field_keys"]["account_id"], "test-id");
    for event in &events {
        assert_eq!(event["module"], "signoz");
        assert!(["success", "error"].contains(&event["status"].as_str().unwrap()));
        assert!(
            event["duration_ms"]
                .as_f64()
                .is_some_and(|value| value >= 0.0)
        );
        let args: Value = serde_json::from_str(event["arguments_json"].as_str().unwrap()).unwrap();
        assert_eq!(args["detail"], "Rust Hand arguments omitted from audit");
        if event["status"] == "success" {
            let result: Value =
                serde_json::from_str(event["result_json"].as_str().unwrap()).unwrap();
            assert_eq!(result["detail"], "Rust Hand result omitted from audit");
        }
    }
    let encoded = serde_json::to_string(&events).unwrap();
    for private in [
        PANEL_TOKEN,
        KEY,
        "severity_text = 'ERROR'",
        "service.name = 'api'",
        "\"requestType\":\"raw\"",
    ] {
        assert!(!encoded.contains(private), "sensitive event payload leaked");
    }
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let signals: BTreeSet<String> = shared
            .lock()
            .unwrap()
            .otlp
            .iter()
            .map(|request| request.path.clone())
            .collect();
        if ["/v1/traces", "/v1/logs", "/v1/metrics"]
            .iter()
            .all(|required| signals.contains(*required))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "missing OTLP signals: {signals:?}"
        );
        sleep(Duration::from_millis(60)).await;
    }
    let calls = shared.lock().unwrap().otlp.clone();
    for record in &calls {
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

async fn check_alert_permissions(client: &mut McpClient, shared: &Arc<Mutex<FixtureState>>) {
    let a = account_args(json!({}));
    let rules = tool(client, "signoz_list_alert_rules", a.clone(), true).await;
    assert_eq!(structured(&rules)["result"]["data"]["total"], 1);
    tool(
        client,
        "signoz_get_alert_rule",
        account_args(json!({"rule_id":RULE_ID})),
        true,
    )
    .await;
    let channels = tool(client, "signoz_list_notification_channels", a.clone(), true).await;
    assert!(!channels.to_string().contains("must-not-leak"));
    tool(client, "signoz_list_triggered_alerts", a.clone(), true).await;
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
            "rule":rule_payload(), "start_ms":1,"end_ms":2
        })),
        true,
    )
    .await;
    let original_mutations = provider_mutations(&shared.lock().unwrap()).len();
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
        account_args(json!({
            "rule":rule_payload(),"confirm":true
        })),
        false,
    )
    .await;
    assert_eq!(
        provider_mutations(&shared.lock().unwrap()).len(),
        original_mutations
    );

    shared.lock().unwrap().writes = true;
    tool(
        client,
        "signoz_set_alert_enabled",
        rule_args(json!({
            "expected_updated_at":"stale","enabled":true
        })),
        false,
    )
    .await;
    tool(
        client,
        "signoz_set_alert_enabled",
        rule_args(json!({
            "confirm":false,"enabled":true
        })),
        false,
    )
    .await;
    assert_eq!(
        provider_mutations(&shared.lock().unwrap()).len(),
        original_mutations
    );
    tool(
        client,
        "signoz_create_alert",
        account_args(json!({
            "rule":rule_payload(),"confirm":true
        })),
        true,
    )
    .await;
    tool(
        client,
        "signoz_update_alert",
        rule_args(json!({
            "patch":{"description":"fixture update"}
        })),
        true,
    )
    .await;
    tool(
        client,
        "signoz_set_alert_enabled",
        rule_args(json!({"enabled":true})),
        true,
    )
    .await;
    let delivery = rule_args(json!({
        "channel":"fixture-channel","request_id":TEST_REQUEST_ID
    }));
    tool(
        client,
        "signoz_test_alert_notification",
        delivery.clone(),
        false,
    )
    .await;
    assert_eq!(
        provider_mutations(&shared.lock().unwrap()).len(),
        original_mutations + 3
    );
    shared.lock().unwrap().delivery = true;
    tool(
        client,
        "signoz_test_alert_notification",
        delivery.clone(),
        true,
    )
    .await;
    tool(client, "signoz_test_alert_notification", delivery, false).await;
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
    tool(client, "signoz_delete_alert", rule_args(json!({})), true).await;
    assert_eq!(
        provider_mutations(&shared.lock().unwrap()).len(),
        original_mutations + 5
    );
    {
        let mut state = shared.lock().unwrap();
        state.writes = false;
        state.delivery = false;
    }
    tool(
        client,
        "signoz_set_alert_enabled",
        rule_args(json!({"enabled":true})),
        false,
    )
    .await;
    assert_eq!(
        provider_mutations(&shared.lock().unwrap()).len(),
        original_mutations + 5
    );
}

async fn check_mutation_failure_classification(
    client: &mut McpClient,
    shared: &Arc<Mutex<FixtureState>>,
) {
    {
        let mut state = shared.lock().unwrap();
        state.writes = true;
        state.logical_failure = true;
    }
    for (name, args) in [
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
    ] {
        tool(client, name, args, false).await;
    }
    shared.lock().unwrap().logical_failure = false;
    for code in [403, 400, 503] {
        shared.lock().unwrap().create_status = code;
        let result = tool(
            client,
            "signoz_create_alert",
            account_args(json!({
                "rule":rule_payload(), "confirm":true
            })),
            false,
        )
        .await;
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
    shared.lock().unwrap().create_status = 201;
    let before = provider_mutations(&shared.lock().unwrap()).len();
    let mut invalid_rule = rule_payload();
    invalid_rule["notificationSettings"]["usePolicy"] = json!(false);
    invalid_rule["condition"]["thresholds"]["spec"][0]["channels"] = json!([]);
    let invalid = tool(
        client,
        "signoz_create_alert",
        account_args(json!({
            "rule":invalid_rule, "confirm":true
        })),
        false,
    )
    .await;
    assert!(invalid.to_string().contains("requires a channel"));
    assert_eq!(provider_mutations(&shared.lock().unwrap()).len(), before);
    shared.lock().unwrap().writes = false;

    // Real OTLP log envelopes must classify caller rejection as WARNING and
    // provider failures as ERROR, never relabel forbidden as infrastructure.
    let expected = [
        ("WARNING", 13, "Forbidden", "caller_rejected"),
        ("ERROR", 17, "400", "error"),
        ("ERROR", 17, "503", "error"),
    ];
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let mut seen: BTreeSet<(String, i32, String, String)> = BTreeSet::new();
        for capture in &shared.lock().unwrap().otlp {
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
        if expected.iter().all(|(severity, number, kind, outcome)| {
            seen.contains(&(
                severity.to_string(),
                *number,
                kind.to_string(),
                outcome.to_string(),
            ))
        }) {
            assert!(!seen.contains(&("ERROR".into(), 17, "Forbidden".into(), "error".into())));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "typed SigNoz OTLP outcomes missing: {seen:?}"
        );
        sleep(Duration::from_millis(70)).await;
    }
}

#[tokio::test]
async fn real_synthetic_mcp_provider_alert_audit_and_otel_contracts() {
    let shared = Arc::new(Mutex::new(FixtureState::new()));
    let provider = FixtureServer::start(Role::Provider, Arc::clone(&shared)).await;
    shared.lock().unwrap().provider_url = provider.url.clone();
    let panel = FixtureServer::start(Role::Panel, Arc::clone(&shared)).await;
    let collector = FixtureServer::start(Role::Collector, Arc::clone(&shared)).await;
    let port = unused_port();
    let mut process = Process(
        Command::new(env!("CARGO_BIN_EXE_briareus-signoz"))
            .env_clear()
            .env("BRIAREUS_SERVICE_TOKEN", PANEL_TOKEN)
            .env("CONTROL_PANEL_URL", &panel.url)
            .env("PORT", port.to_string())
            .env("PRIVATE_MCP_ALLOWED_HOSTS", "127.0.0.1:*")
            .env("RUST_MCP_AUDIT_ENABLED", "true")
            .env("RUST_MCP_AUDIT_QUEUE_ENTRIES", "8")
            .env("OTEL_ENDPOINT", &collector.url)
            .env(
                "OTEL_BEARER_TOKEN",
                OTLP_BEARER.strip_prefix("Bearer ").unwrap(),
            )
            .env("OTEL_METRIC_EXPORT_INTERVAL_MS", "1000")
            .env("OTEL_SERVICE_NAME", "briareus-signoz-test")
            .env("DEPLOYMENT_ENVIRONMENT", "test")
            .env("RUST_MCP_DISCOVERY_ENABLED", "false")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap();
    let endpoint = format!("http://127.0.0.1:{port}");
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        assert!(
            process.0.try_wait().unwrap().is_none(),
            "SigNoz process exited early"
        );
        if let Ok(response) = http.get(format!("{endpoint}/health")).send().await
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
    let mut client = McpClient::connect(format!("{endpoint}/mcp")).await;
    check_catalog_and_wire(&mut client).await;
    check_audit_and_otel(&shared, &http, port).await;
    check_alert_permissions(&mut client, &shared).await;
    check_mutation_failure_classification(&mut client, &shared).await;
}
