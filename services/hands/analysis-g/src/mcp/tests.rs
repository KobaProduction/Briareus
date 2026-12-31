mod guidance_wire;
mod reconnect;
mod vocabulary_wire;

use super::*;
use crate::catalog::tests::native_tool;
use briareus_hand_core::{ServiceIdentity, TelemetryConfig};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use rmcp::{
    ServiceExt,
    model::Tool,
    service::{RoleClient, RunningService},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::task::JoinHandle;

fn error_result(kind: &str, owner: bool) -> CallToolResult {
    let mut result = CallToolResult::error(vec![ContentBlock::text("opaque error")]);
    let mut meta = rmcp::model::MetaObject::default();
    meta.0.insert("briareus.outcome".into(), json!(kind));
    meta.0
        .insert("briareus.diagnostic_owner".into(), json!(owner));
    result.meta = Some(meta);
    result
}

#[test]
fn forwarded_outcome_is_typed_and_diagnostic_ownership_is_explicit() {
    for (kind, owner, caller_rejected, backend_reported) in [
        ("caller_rejected", true, true, true),
        ("caller_rejected", false, true, false),
        ("runtime_error", true, false, true),
        ("runtime_error", false, false, false),
        ("unknown", true, false, false),
    ] {
        let expected = ForwardedFailure {
            caller_rejected,
            backend_reported,
        };
        assert_eq!(forwarded_error(&error_result(kind, owner)), expected);
    }
}

#[test]
fn opaque_error_text_never_claims_native_diagnostic_ownership() {
    let result = CallToolResult::error(vec![ContentBlock::text("caller rejected")]);
    assert_eq!(
        forwarded_error(&result),
        ForwardedFailure {
            caller_rejected: false,
            backend_reported: false
        },
    );
}

#[test]
fn lightweight_vocabulary_diagnostics_do_not_reprobe_native_ghidra() {
    for topic in ["mode", "vocabulary", "health", "connection"] {
        let args = json!({"topic":topic}).as_object().unwrap().clone();
        let request = CallToolRequestParams::new("diagnostics").with_arguments(args);
        assert!(!needs_catalog_refresh(&request), "{topic}");
    }
    for topic in ["capabilities", "help", "search", "check"] {
        let args = json!({"topic":topic}).as_object().unwrap().clone();
        let request = CallToolRequestParams::new("diagnostics").with_arguments(args);
        assert!(needs_catalog_refresh(&request), "{topic}");
    }
    assert!(!needs_catalog_refresh(&CallToolRequestParams::new(
        "action_behavior"
    )));
}

fn serialize_list_result(tools: Vec<rmcp::model::Tool>) -> Vec<u8> {
    serde_json::to_vec(&ListToolsResult::with_all_items(tools)).unwrap()
}

async fn empty_catalog_metrics(fixture: &WireFixture) -> (usize, usize, usize) {
    let client_tools = fixture.client.peer().list_all_tools().await.unwrap();
    let diagnostics = client_tools
        .iter()
        .find(|tool| tool.name == "diagnostics")
        .unwrap();
    let request = json!({"topic":"help","subject":"diagnostics"});
    let help = fixture.structured("diagnostics", request).await;
    assert_eq!(help["name"], "diagnostics");
    let schema = json!(diagnostics.input_schema.as_ref());
    assert_eq!(help["input_schema"], schema);
    let count = client_tools.len();
    let client_json = serialize_list_result(client_tools);
    let server_tools = fixture.backend.refresh_catalog().await.unwrap().tools();
    assert_eq!(client_json, serialize_list_result(server_tools));
    let help_bytes = serde_json::to_vec(&help).unwrap().len();
    (count, client_json.len(), help_bytes)
}

#[tokio::test]
async fn help_resource_and_tool_share_guide_without_invoking_operations() {
    let fixture = WireFixture::start().await;
    assert_guide_resource(&fixture).await;
    assert_public_get_help_contract(&fixture).await;
    fixture.shutdown().await;
}

async fn assert_guide_resource(fixture: &WireFixture) {
    let peer = fixture.client.peer();
    assert_eq!(
        peer.list_all_resources().await.unwrap(),
        vec![GUIDE.resource()]
    );
    let resource = peer
        .read_resource(ReadResourceRequestParams::new(GUIDE.uri))
        .await
        .unwrap();
    let guide = fixture.structured("get_help", json!({})).await;
    assert_eq!(guide["guide"], json!(resource.contents)[0]["text"]);
    assert_eq!(guide["uri"], GUIDE.uri);
    assert_invalid_guide_resource(peer).await;
}

async fn assert_invalid_guide_resource(peer: &rmcp::service::Peer<RoleClient>) {
    assert!(
        peer.read_resource(ReadResourceRequestParams::new(
            "skill://analyzer-g/../private"
        ))
        .await
        .is_err()
    );
}

async fn assert_public_get_help_contract(fixture: &WireFixture) {
    let tools = fixture.client.peer().list_all_tools().await.unwrap();
    let advertised = tools.iter().find(|t| t.name == "get_help").unwrap();
    assert_eq!(json!(advertised)["annotations"]["readOnlyHint"], true);
    let info = fixture
        .structured("get_help", json!({"tool":"get_help"}))
        .await;
    assert_eq!(info["name"], "get_help");
    assert_eq!(info["annotations"]["readOnlyHint"], true);
    assert_eq!(info["inputSchema"], json!(advertised.input_schema));
    assert_eq!(fixture.native.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn help_rejects_unpublished_and_invalid_selectors_without_dispatch() {
    let fixture = WireFixture::start().await;
    for args in invalid_help_selectors() {
        let response = fixture
            .client
            .peer()
            .call_tool(WireFixture::request("get_help", args))
            .await;
        assert!(response.is_err() || response.is_ok_and(|r| r.is_error == Some(true)));
    }
    assert_eq!(fixture.native.calls.load(Ordering::SeqCst), 0);
    fixture.shutdown().await;
}

fn invalid_help_selectors() -> Vec<Value> {
    vec![
        json!({"operation":"close_project"}),
        json!({"tool":"firmware_read"}),
        json!({"tool":"diagnostics","operation":"bogus"}),
        json!({"tool":"list_functions"}),
        json!({"tool":" "}),
        json!({"tool":2}),
        json!({"tool":"x".repeat(129)}),
        json!({"tool":"get_help","project_id":"other"}),
    ]
}

#[tokio::test]
async fn empty_session_tool_list_and_help_never_dispatch_to_native() {
    let fixture = WireFixture::start().await;
    let (count, list_bytes, help_bytes) = empty_catalog_metrics(&fixture).await;
    assert_eq!(
        (count, list_bytes, help_bytes),
        empty_catalog_metrics(&fixture).await
    );
    assert_eq!(fixture.native.calls.load(Ordering::SeqCst), 0);
    println!("fixture tools={count}; list JSON bytes={list_bytes}; help JSON bytes={help_bytes}");
    fixture.shutdown().await;
}

mod native;
mod wire;
use native::Native;
use wire::WireFixture;
fn service_identity(id: &str) -> ServiceIdentity {
    let name = match id {
        "ghidra" => "Ghidra",
        "analysis-g" => "Analyzer-G",
        _ => panic!("unexpected fixture identity"),
    };
    ServiceIdentity::new(id, name, "analysis").unwrap()
}

const DIAGNOSTIC_FIXTURES: &[&str] = &[
    "project_locked",
    "read_only",
    "engine_rejected",
    "save_failed",
    "queue_timeout",
    "program_not_open",
    "program_not_found",
    "journal_unavailable",
    "shutting_down",
    "request_too_large",
    "cancelled",
    "transfer_incomplete",
    "invalid_argument",
    "configuration",
    "function_not_found",
    "untrusted /fixture",
];

#[test]
fn diagnostics_only_export_known_failure_labels() {
    let runtime = Err(HandError::Runtime("upstream failure"));
    let batch = CallToolResult::structured_error(json!({"save_error": "fixture"}));
    assert_eq!(failure_category(&batch, &runtime), "save_failed");
    for &category in DIAGNOSTIC_FIXTURES {
        let result = CallToolResult::structured_error(json!({"failure_category": category}));
        let expected = if category.contains('/') {
            "native_failure"
        } else {
            category
        };
        assert_eq!(failure_category(&result, &runtime), expected);
    }
}

#[test]
fn reopen_hint_is_only_for_an_unopened_handle() {
    for (category, expected) in [("program_not_open", true), ("program_not_found", false)] {
        let mut result = CallToolResult::structured_error(json!({"failure_category":category}));
        let count = result.content.len();
        append_program_hint(&mut result, VocabularyMode::Command);
        assert_eq!(result.content.len() > count, expected);
    }
}

fn fixture_telemetry() -> Telemetry {
    Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "analyzer-g-test".into(),
        scope: "analysis-g".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

async fn serve_loopback(router: axum::Router) -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, task)
}

async fn connect_public_client(url: String) -> RunningService<RoleClient, ()> {
    let transport = StreamableHttpClientTransport::with_client(
        reqwest::Client::new(),
        StreamableHttpClientTransportConfig::with_uri(url).reinit_on_expired_session(false),
    );
    ().serve(transport).await.unwrap()
}

async fn start_delayed_native(address: std::net::SocketAddr) -> JoinHandle<()> {
    let router = private_mcp_router(
        Native::new(),
        service_identity("ghidra"),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let listener = tokio::net::TcpListener::bind(address).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
}

fn probe_catalog(backend: Backend) -> JoinHandle<anyhow::Result<()>> {
    tokio::spawn(async move {
        crate::runtime::await_catalog(&backend, &fixture_telemetry(), Duration::from_millis(20))
            .await
    })
}

async fn assert_catalog_recovered(probe: JoinHandle<anyhow::Result<()>>) {
    tokio::time::timeout(Duration::from_secs(8), probe)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn startup_retries_unavailable_catalog_until_upstream_ready() {
    let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = reservation.local_addr().unwrap();
    drop(reservation);
    let backend = Backend::new(format!("http://{address}/mcp")).unwrap();
    let probe = probe_catalog(backend.clone());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !probe.is_finished(),
        "transient outages must not terminate startup"
    );
    let native = start_delayed_native(address).await;
    assert_catalog_recovered(probe).await;
    assert!(backend.catalog().await.is_ok());
    backend.close().await;
    native.abort();
}

async fn start_upstream(native: Native) -> (Backend, JoinHandle<()>) {
    let router = private_mcp_router(
        native,
        service_identity("ghidra"),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let (url, task) = serve_loopback(router).await;
    (Backend::new(url).unwrap(), task)
}

async fn start_public(backend: Backend) -> (RunningService<RoleClient, ()>, JoinHandle<()>) {
    let handler = Analyzer {
        backend,
        telemetry: fixture_telemetry(),
        guidance: Default::default(),
    };
    let router = private_mcp_router(
        handler,
        service_identity("analysis-g"),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let (url, task) = serve_loopback(router).await;
    (connect_public_client(url).await, task)
}

async fn start_vocabulary_backends() -> (Native, Backend, Backend, JoinHandle<()>) {
    let native = Native::new();
    let router = private_mcp_router(
        native.clone(),
        service_identity("ghidra"),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let (url, native_task) = serve_loopback(router).await;
    let command = Backend::new(url.clone()).unwrap();
    let standard = Backend::with_mode(url, VocabularyMode::Standard).unwrap();
    (native, command, standard, native_task)
}

async fn assert_vocabulary_facade_names(
    client_a: &RunningService<RoleClient, ()>,
    client_b: &RunningService<RoleClient, ()>,
) {
    let names_a = client_a.peer().list_all_tools().await.unwrap();
    let names_b = client_b.peer().list_all_tools().await.unwrap();
    assert!(names_a.iter().any(|tool| tool.name == "query_actions"));
    assert!(!names_a.iter().any(|tool| tool.name == "query_functions"));
    assert!(names_b.iter().any(|tool| tool.name == "query_functions"));
    assert!(!names_b.iter().any(|tool| tool.name == "query_actions"));
}

fn vocabulary_fixture_requests() -> (CallToolRequestParams, CallToolRequestParams) {
    let args = json!({"kind":"list","project_id":"alpha","program":"a.elf"});
    let request_a = CallToolRequestParams::new("query_actions")
        .with_arguments(args.as_object().unwrap().clone());
    let request_b = CallToolRequestParams::new("query_functions")
        .with_arguments(args.as_object().unwrap().clone());
    (request_a, request_b)
}

async fn assert_vocabulary_facade_calls(
    client_a: &RunningService<RoleClient, ()>,
    client_b: &RunningService<RoleClient, ()>,
) {
    let (request_a, request_b) = vocabulary_fixture_requests();
    let (a, b) = tokio::join!(
        client_a.peer().call_tool(request_a),
        client_b.peer().call_tool(request_b)
    );
    assert_eq!(
        a.unwrap().structured_content.unwrap()["actions"][0]["action_name"],
        "native_f"
    );
    assert_eq!(
        b.unwrap().structured_content.unwrap()["functions"][0]["function_name"],
        "native_f"
    );
}

#[tokio::test]
async fn command_and_standard_facades_use_same_native_owner_without_cross_talk() {
    let (native, command, standard, native_task) = start_vocabulary_backends().await;
    let (mut client_a, task_a) = start_public(command.clone()).await;
    let (mut client_b, task_b) = start_public(standard.clone()).await;
    assert_vocabulary_facade_names(&client_a, &client_b).await;
    assert_vocabulary_facade_calls(&client_a, &client_b).await;
    assert_eq!(native.calls.load(Ordering::SeqCst), 2);
    let _ = client_a.close_with_timeout(Duration::from_secs(2)).await;
    let _ = client_b.close_with_timeout(Duration::from_secs(2)).await;
    command.close().await;
    standard.close().await;
    task_a.abort();
    task_b.abort();
    native_task.abort();
}

#[tokio::test]
async fn two_independent_mcp_services_forward_once_and_keep_concurrency() {
    let fixture = WireFixture::start().await;
    fixture.assert_initial_catalog().await;
    fixture
        .assert_retired_and_incomplete_calls_never_reach_native()
        .await;
    fixture.assert_catalog_added().await;
    fixture.assert_group_views().await;
    fixture
        .assert_catalog_removed_without_native_dispatch()
        .await;
    fixture.assert_concurrent_native_forwarding().await;
    fixture.assert_opaque_jobs_and_native_name_denial().await;
    fixture.assert_read_only_reference_families().await;
    fixture.shutdown().await;
}
