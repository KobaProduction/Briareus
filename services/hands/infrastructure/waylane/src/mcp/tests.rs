use super::*;
use crate::api::tests::{ID, wire_fixture};
use briareus_hand_core::TelemetryConfig;
use std::time::Duration;

const PROTOCOL_VERSION: &str = "2025-11-25";

struct Session {
    endpoint: String,
    client: reqwest::Client,
    session: Option<String>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn telemetry() -> Telemetry {
    Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-waylane-test".into(),
        scope: "waylane".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(1),
    })
    .unwrap()
}
async fn test_router(available: bool) -> Router {
    let api = wire_fixture(available).await;
    let server = WayLaneHand::new(api, telemetry());
    let catalog = server.guidance_tools();
    let change = catalog
        .iter()
        .find(|t| t.name == "waylane_node_change")
        .unwrap();
    assert_eq!(change.operations, ["rename", "reconnect", "assign_xray"]);
    let settings = PrivateMcpSettings::from_csv(Some("127.0.0.1:*"), None);
    router(server, settings, "test".into())
}

impl Session {
    async fn start(available: bool) -> Self {
        let app = test_router(available).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut session = Self {
            endpoint,
            task,
            session: None,
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(8))
                .build()
                .unwrap(),
        };
        session.initialize().await;
        session
    }
    async fn initialize(&mut self) {
        let info = self
            .request(
                1,
                "initialize",
                json!({
                    "protocolVersion":PROTOCOL_VERSION,"capabilities":{},
                    "clientInfo":{"name":"waylane-contracts","version":"1"}
                }),
            )
            .await;
        assert_eq!(info["instructions"], STARTUP);
        assert_eq!(info["protocolVersion"], PROTOCOL_VERSION);
        self.notify_initialized().await;
    }
    async fn notify_initialized(&self) {
        let response = self
            .post()
            .json(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
    }

    fn post(&self) -> reqwest::RequestBuilder {
        let mut request = self
            .client
            .post(&self.endpoint)
            .header("Accept", "application/json, text/event-stream")
            .header("MCP-Protocol-Version", PROTOCOL_VERSION);
        if let Some(session) = &self.session {
            request = request.header("Mcp-Session-Id", session);
        }
        request
    }

    async fn request(&mut self, id: u32, method: &str, params: Value) -> Value {
        let response = self
            .post()
            .json(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        if let Some(session) = response.headers().get("Mcp-Session-Id") {
            self.session = Some(session.to_str().unwrap().to_owned());
        }
        let body = response.text().await.unwrap();
        decode_response(&body, id, method)
    }
    async fn call(&mut self, id: u32, tool: &str, args: Value, failed: bool) -> Value {
        let result = self
            .request(id, "tools/call", json!({"name":tool, "arguments":args}))
            .await;
        assert_eq!(result["isError"], failed, "{tool}");
        assert!(result["content"].is_array(), "{tool}");
        assert_eq!(result.get("structuredContent").is_none(), failed, "{tool}");
        assert!(!result.to_string().contains("private-test-key"), "{tool}");
        result["structuredContent"].clone()
    }
}

fn decode_response(body: &str, id: u32, method: &str) -> Value {
    let frame: Value = serde_json::from_str(body).unwrap_or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|response| response["id"] == id)
            .expect("MCP JSON/SSE response")
    });
    assert_eq!(frame["id"], id);
    assert!(frame.get("error").is_none(), "{method}");
    frame["result"].clone()
}

type Call = (&'static str, Value);

fn account_calls() -> [Call; 4] {
    [
        (
            "get_help",
            json!({"tool":"waylane_node_change","operation":"reconnect"}),
        ),
        ("waylane_accounts", json!({})),
        ("waylane_access", json!({"account_id":ID})),
        (
            "waylane_inventory",
            json!({"account_id":ID,"resource":"blazecore","offset":1}),
        ),
    ]
}
fn read_calls() -> [Call; 3] {
    [
        (
            "waylane_node_status",
            json!({"account_id":ID,"node_uuid":ID}),
        ),
        (
            "waylane_subscription_find",
            json!({"account_id":ID,"uuid_prefix":"a952"}),
        ),
        (
            "waylane_subscription_inspect",
            json!({"account_id":ID,"include_devices":true}),
        ),
    ]
}
fn active_calls() -> [Call; 3] {
    [
        (
            "waylane_node_latency",
            json!({"account_id":ID,"node_uuid":ID,"engine":"xray","config_id":ID,"expected_generation":2,"tags":["test"]}),
        ),
        (
            "waylane_node_change",
            json!({"account_id":ID,"node_uuid":ID,"operation":"reconnect","expected_generation":2,"confirm":true}),
        ),
        (
            "waylane_diagnose",
            json!({"account_id":ID,"device":"mobile","confirm_device_registration":true}),
        ),
    ]
}

fn calls() -> Vec<Call> {
    account_calls()
        .into_iter()
        .chain(read_calls())
        .chain(active_calls())
        .collect()
}

fn check_help(value: &Value) {
    let schema = &value["inputSchema"];
    assert_eq!(value["selected_operation"], "reconnect");
    assert_eq!(
        schema["properties"]["operation"]["enum"],
        json!(["rename", "reconnect", "assign_xray"])
    );
}
fn check_status(value: &Value) {
    assert_eq!(value["xray"]["generation_matches"], true);
    assert_eq!(value["xray"]["runtime_status"], "error");
    assert_eq!(value["xray"]["has_error"], true);
    assert_eq!(value["xray"]["image_version"], "1.0");
    assert_eq!(value["xray"]["source_core_id"], 7);
    assert!(!value.to_string().contains("private"));
}
fn check_tool(name: &str, tool: &Value, value: &Value) {
    match name {
        "get_help" => check_help(value),
        "waylane_node_change" => {
            assert!(tool["inputSchema"]["properties"]["operation"]["enum"].is_array());
            assert_eq!(value["receipt"]["generation"], 3);
        }
        "waylane_inventory" => {
            assert_eq!(value["items"][0]["xray_compatible"], true);
            assert_eq!(value["next_offset"], 2);
        }
        "waylane_node_status" => check_status(value),
        "waylane_diagnose" => {
            assert_eq!(value["traffic_checked"], false);
            assert!(!value.to_string().contains("private"));
        }
        _ => {}
    }
}
#[tokio::test]
async fn published_tools_have_success_and_business_error_envelopes() {
    let mut online = Session::start(true).await;
    let mut offline = Session::start(false).await;
    let list = online.request(2, "tools/list", json!({})).await;
    let tools = list["tools"].as_array().unwrap();
    assert_eq!(tools.len(), calls().len());
    for (index, (name, args)) in calls().into_iter().enumerate() {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let id = index as u32 + 3;
        let value = online.call(id, name, args.clone(), false).await;
        check_tool(name, tool, &value);
        let mut denied = args;
        if name == "get_help" {
            denied["operation"] = json!("unsupported");
        }
        offline.call(id, name, denied, true).await;
    }
}
