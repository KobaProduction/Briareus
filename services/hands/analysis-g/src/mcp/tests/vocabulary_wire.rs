//! Analyzer-G vocabulary switches over ordinary MCP and private settings HTTP.
use super::*;
use crate::settings::{MANAGEMENT_PATH, Snapshot, Store};
use rmcp::model::Tool;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

const FIXTURE_BEARER: &str = "local-vocabulary-test-only";

struct VocabularyWire {
    wire: WireFixture,
    public_url: String,
    owner_url: reqwest::Url,
    http: reqwest::Client,
}

impl VocabularyWire {
    async fn start() -> Self {
        let native = Native::new();
        let (backend, upstream_task) = start_upstream(native.clone()).await;
        let router = vocabulary_router(backend.clone());
        let (public_url, public_task) = serve_loopback(router).await;
        let client = connect_public_client(public_url.clone()).await;
        let wire = WireFixture {
            native,
            backend,
            client,
            public_task,
            upstream_task,
        };
        Self::from_fixture(wire, public_url)
    }

    fn from_fixture(wire: WireFixture, public_url: String) -> Self {
        let owner_url = fixture_owner_url(&public_url);
        Self {
            wire,
            public_url,
            owner_url,
            http: reqwest::Client::new(),
        }
    }

    async fn read(&self) -> Snapshot {
        let reply = self
            .http
            .get(self.owner_url.clone())
            .bearer_auth(FIXTURE_BEARER)
            .send()
            .await
            .unwrap();
        decode_snapshot(reply).await
    }

    async fn write(&self, expected_revision: i64, vocabulary: VocabularyMode) -> reqwest::Response {
        let body = json!({"expected_revision":expected_revision,"vocabulary":vocabulary});
        self.http
            .put(self.owner_url.clone())
            .bearer_auth(FIXTURE_BEARER)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
            .send()
            .await
            .unwrap()
    }
}

fn fixture_owner_url(public_url: &str) -> reqwest::Url {
    reqwest::Url::parse(public_url)
        .unwrap()
        .join(MANAGEMENT_PATH)
        .unwrap()
}

fn vocabulary_router(backend: Backend) -> axum::Router {
    let owner = Store::Fixture(Arc::new(Mutex::new(Snapshot {
        revision: 1,
        vocabulary: VocabularyMode::Command,
    })));
    let management = owner
        .private_router(backend.clone(), FIXTURE_BEARER)
        .unwrap();
    let handler = Analyzer {
        backend,
        telemetry: fixture_telemetry(),
        guidance: Default::default(),
    };
    private_mcp_router(
        handler,
        service_identity("analysis-g"),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    )
    .merge(management)
}

async fn decode_snapshot(reply: reqwest::Response) -> Snapshot {
    let bytes = reply.error_for_status().unwrap().bytes().await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn assert_setting(value: Snapshot, revision: i64, vocabulary: VocabularyMode) {
    assert_eq!(value.revision, revision);
    assert_eq!(value.vocabulary, vocabulary);
}

#[derive(Debug, PartialEq, Eq)]
struct CatalogMeasure {
    count: usize,
    json_bytes: usize,
    signature_sha256: String,
}

fn measure(tools: Vec<Tool>) -> CatalogMeasure {
    let signature: Vec<_> = tools.iter().map(tool_signature).collect();
    let data = serde_json::to_vec(&signature).unwrap();
    let signature_sha256 = Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    CatalogMeasure {
        count: tools.len(),
        json_bytes: serialize_list_result(tools).len(),
        signature_sha256,
    }
}

fn tool_signature(tool: &Tool) -> Value {
    let item = serde_json::to_value(tool).unwrap();
    json!({
        "name": item["name"],
        "inputSchema": item["inputSchema"],
        "outputSchema": item["outputSchema"],
    })
}

async fn metadata_help(wire: &WireFixture, alias: &str, old: &str) -> (CatalogMeasure, Value) {
    let tools = wire.client.peer().list_all_tools().await.unwrap();
    let tool = tools.iter().find(|tool| tool.name == alias).unwrap();
    assert!(!tools.iter().any(|tool| tool.name == old));

    let help = wire
        .structured("diagnostics", json!({"topic":"help","subject":alias}))
        .await;
    assert_eq!(help["input_schema"], json!(tool.input_schema.as_ref()));
    assert_eq!(
        wire.structured("get_help", json!({"tool":alias})).await,
        help
    );
    let stale = wire
        .structured("diagnostics", json!({"topic":"check","subject":old}))
        .await;
    assert_eq!(stale["results"][old]["status"], "not_found");
    let operation = help["operation_id"].clone();
    assert!(operation.is_string());
    (measure(tools), operation)
}

async fn assert_reconnect(url: String, expected: &CatalogMeasure) {
    let mut client = connect_public_client(url).await;
    let tools = client.peer().list_all_tools().await.unwrap();
    assert_eq!(&measure(tools), expected);
    let _ = client.close_with_timeout(Duration::from_secs(2)).await;
}

async fn assert_stale_write_keeps_standard(fixture: &VocabularyWire, expected: &CatalogMeasure) {
    let reply = fixture.write(1, VocabularyMode::Command).await;
    assert_eq!(reply.status().as_u16(), 409);
    assert_setting(fixture.read().await, 2, VocabularyMode::Standard);
    let tools = fixture.wire.client.peer().list_all_tools().await.unwrap();
    assert_eq!(&measure(tools), expected);
}

async fn assert_client_mode(wire: &WireFixture, accepted: VocabularyMode) {
    let mode = wire
        .structured("diagnostics", json!({"topic":"mode"}))
        .await;
    assert_eq!(mode["mode"], accepted.as_str());
}

async fn assert_only_owner_can_change_vocabulary(fixture: &VocabularyWire) {
    let reply = fixture
        .http
        .put(fixture.owner_url.clone())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(json!({"expected_revision":1,"vocabulary":"standard"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status().as_u16(), 401);
    assert_setting(fixture.read().await, 1, VocabularyMode::Command);
}

async fn switch_to_standard(
    fixture: &VocabularyWire,
    command: &CatalogMeasure,
    route: &Value,
) -> CatalogMeasure {
    let reply = fixture.write(1, VocabularyMode::Standard).await;
    assert_setting(decode_snapshot(reply).await, 2, VocabularyMode::Standard);
    assert_client_mode(&fixture.wire, VocabularyMode::Standard).await;
    let (standard, current) =
        metadata_help(&fixture.wire, "query_functions", "query_actions").await;
    assert_eq!(&current, route);
    assert_eq!(standard.count, command.count);
    assert_ne!(standard.signature_sha256, command.signature_sha256);
    assert_reconnect(fixture.public_url.clone(), &standard).await;
    assert_stale_write_keeps_standard(fixture, &standard).await;
    standard
}

async fn reset_to_command(fixture: &VocabularyWire) {
    let reset = fixture.write(2, VocabularyMode::Command).await;
    assert_setting(decode_snapshot(reset).await, 3, VocabularyMode::Command);
}

#[tokio::test]
async fn vocabulary_owner_revision_refreshes_client_metadata_without_native_calls() {
    let fixture = VocabularyWire::start().await;
    assert_only_owner_can_change_vocabulary(&fixture).await;
    assert_client_mode(&fixture.wire, VocabularyMode::Command).await;
    let (command, route) = metadata_help(&fixture.wire, "query_actions", "query_functions").await;
    let standard = switch_to_standard(&fixture, &command, &route).await;

    reset_to_command(&fixture).await;
    assert_client_mode(&fixture.wire, VocabularyMode::Command).await;
    let rolled_back = metadata_help(&fixture.wire, "query_actions", "query_functions").await;
    assert_eq!(rolled_back, (command, route));
    assert_eq!(fixture.wire.native.calls.load(Ordering::SeqCst), 0);
    println!(
        "inert fixture command={:?}; standard={standard:?}",
        rolled_back.0
    );
    fixture.wire.shutdown().await;
}

async fn fixture_page_signature(wire: &WireFixture) -> Value {
    // The local provider returns one complete fixture page in both modes.
    let peer = wire.client.peer();
    let page = peer.list_tools(None).await.unwrap();
    assert!(page.next_cursor.is_none());
    assert_eq!(page.tools, peer.list_all_tools().await.unwrap());
    assert_eq!(page.tools.len(), 7);
    let diagnostics = page
        .tools
        .iter()
        .find(|tool| tool.name == "diagnostics")
        .unwrap();
    tool_signature(diagnostics)
}

#[tokio::test]
async fn fixture_catalog_is_complete_and_diagnostics_signature_is_mode_invariant() {
    let fixture = VocabularyWire::start().await;
    let command = fixture_page_signature(&fixture.wire).await;

    let update = fixture.write(1, VocabularyMode::Standard).await;
    assert_setting(decode_snapshot(update).await, 2, VocabularyMode::Standard);
    assert_eq!(fixture_page_signature(&fixture.wire).await, command);

    reset_to_command(&fixture).await;
    assert_eq!(fixture_page_signature(&fixture.wire).await, command);

    assert_eq!(fixture.wire.native.calls.load(Ordering::SeqCst), 0);
    fixture.wire.shutdown().await;
}

fn assert_link_selector_schema(tools: &[Tool], mode: VocabularyMode) {
    let (name, retired, selector, previous_selector) = match mode {
        VocabularyMode::Command => (
            "query_action_links",
            "query_function_calls",
            "action",
            "function",
        ),
        VocabularyMode::Standard => (
            "query_function_calls",
            "query_action_links",
            "function",
            "action",
        ),
    };
    let tool = tools.iter().find(|tool| tool.name == name).unwrap();
    assert!(!tools.iter().any(|tool| tool.name == retired));
    assert_required_selector_schema(tool, selector, previous_selector);
}

fn assert_required_selector_schema(tool: &Tool, selector: &str, previous_selector: &str) {
    let schema = tool.input_schema.as_ref();
    let required = json!(["project_id", "program", "direction", selector]);
    assert_eq!(schema.get("required"), Some(&required));
    let properties = schema["properties"].as_object().unwrap();
    assert_eq!(properties[selector]["type"], "string");
    assert!(!properties.contains_key(previous_selector));
}

async fn assert_explicit_refresh_keeps_one_required_selector(
    fixture: &VocabularyWire,
    stale: &[Tool],
    fresh: Vec<Tool>,
) {
    assert_link_selector_schema(stale, VocabularyMode::Command);
    assert_link_selector_schema(&fresh, VocabularyMode::Standard);
    let (actual, _) =
        metadata_help(&fixture.wire, "query_function_calls", "query_action_links").await;
    assert_eq!(actual, measure(fresh));
}

#[tokio::test]
async fn two_cached_clients_refresh_alias_required_selector_without_native_calls() {
    let fixture = VocabularyWire::start().await;
    let mut second = connect_public_client(fixture.public_url.clone()).await;
    let stale = fixture.wire.client.peer().list_all_tools().await.unwrap();
    let initial = measure(second.peer().list_all_tools().await.unwrap());
    assert_eq!(initial, measure(stale.clone()));

    let update = fixture.write(1, VocabularyMode::Standard).await;
    assert_setting(decode_snapshot(update).await, 2, VocabularyMode::Standard);
    let fresh = second.peer().list_all_tools().await.unwrap();
    assert_explicit_refresh_keeps_one_required_selector(&fixture, &stale, fresh).await;

    reset_to_command(&fixture).await;
    let restored = second.peer().list_all_tools().await.unwrap();
    assert_link_selector_schema(&restored, VocabularyMode::Command);
    assert_eq!(measure(restored), initial);
    assert_eq!(fixture.wire.native.calls.load(Ordering::SeqCst), 0);
    let _ = second.close_with_timeout(Duration::from_secs(2)).await;
    fixture.wire.shutdown().await;
}
