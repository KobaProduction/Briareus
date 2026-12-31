use briareus_radare2::backend::{Backend, Failure, OPEN_FILE_REQUIRED, ProviderConfig};
use rmcp::model::{CallToolRequestParams, CallToolResult, Tool};
use serde_json::{Value, json};
use std::time::Duration;

const TOKEN: &str = "fixture-secret-with-at-least-32-bytes";
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
    routing::{get, post},
};
use briareus_hand_core::{ServiceIdentity, Telemetry, TelemetryConfig};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_radare2::mcp::Radare2;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

fn allowed(headers: &HeaderMap) -> bool {
    headers.get("Authorization").and_then(|v| v.to_str().ok())
        == Some("Bearer fixture-secret-with-at-least-32-bytes")
}

async fn catalog_reply(headers: HeaderMap) -> Json<Value> {
    assert!(allowed(&headers));
    let tools = [
        "open_file",
        "list_files",
        "use_decompiler",
        "show_info",
        "set_comment",
        "failure",
        "hang",
        "malformed",
        "wrong_id",
        "large",
    ];
    Json(json!({"Ok":tools.iter().map(|name|
        json!({"name":name,"inputSchema":{"type":"object","properties":{}}})
    ).collect::<Vec<_>>()}))
}

async fn provider_reply(
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> (StatusCode, Json<Value>) {
    assert!(allowed(&headers));
    if request["name"] == "list_files" {
        (
            StatusCode::OK,
            Json(json!({"Err":{"kind":"protocol","code":-32611,
            "message":OPEN_FILE_REQUIRED}})),
        )
    } else {
        (
            StatusCode::OK,
            Json(json!({"Ok":{"content":[{"type":"text","text":"ok"}],
            "isError":false}})),
        )
    }
}

fn fixture_router() -> Router {
    Router::new()
        .route("/v1/tools", get(catalog_reply))
        .route("/v1/call", post(provider_reply))
}

async fn start_server(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (origin, server)
}

fn fixture_telemetry() -> Telemetry {
    Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-radare2".into(),
        scope: "radare2".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

fn wire_router(backend: Backend) -> Router {
    private_mcp_router(
        Radare2 {
            backend,
            telemetry: fixture_telemetry(),
            user_guidance: None,
        },
        ServiceIdentity::new("radare2", "radare2", "analysis").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    )
}

fn wire_builder(session: Option<&str>, proxy: bool) -> axum::http::request::Builder {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("Host", "localhost:8000")
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(session) = session {
        builder = builder
            .header("Mcp-Session-Id", session)
            .header("MCP-Protocol-Version", "2025-11-25");
    }
    if proxy {
        builder = builder.header("x-koba-proxy-origin", "analysis-r");
    }
    builder
}

async fn wire_request(
    router: &Router,
    session: Option<&str>,
    body: Value,
    proxy: bool,
) -> (StatusCode, Option<String>, Value) {
    let request = wire_builder(session, proxy)
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let session = response
        .headers()
        .get("Mcp-Session-Id")
        .map(|value| value.to_str().unwrap().to_owned());
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let data = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, session, data)
}

fn initialization_request() -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize",
        "params":{"protocolVersion":"2025-11-25","capabilities":{},
        "clientInfo":{"name":"fixture","version":"1"}}})
}

async fn wire_session(router: &Router) -> Option<String> {
    let (status, session, _) = wire_request(router, None, initialization_request(), false).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = wire_request(
        router,
        session.as_deref(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        false,
    )
    .await;
    assert!(status.is_success());
    session
}

async fn assert_wire_tools(router: &Router, session: Option<&str>) {
    let (status, _, catalog) = wire_request(
        router,
        session,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let tools = catalog["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 11);
    assert!(tools.iter().any(|tool| tool["name"] == "get_help"));
}

async fn assert_wire_caller_rejection(router: &Router, session: Option<&str>) {
    for (id, proxy) in [(3, false), (4, true)] {
        let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":"list_files","arguments":{}}});
        let (status, _, reply) = wire_request(router, session, request, proxy).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(reply["result"]["content"][0]["text"], OPEN_FILE_REQUIRED);
    }
}

fn redirected_call(received: Arc<AtomicUsize>) -> axum::routing::MethodRouter {
    post(move || {
        let received = received.clone();
        async move {
            received.fetch_add(1, Ordering::SeqCst);
            (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, "/redirected")],
            )
        }
    })
}

fn redirected_sink(redirect: Arc<AtomicUsize>) -> axum::routing::MethodRouter {
    post(move || {
        let redirect = redirect.clone();
        async move {
            redirect.fetch_add(1, Ordering::SeqCst);
            StatusCode::OK
        }
    })
}

fn redirect_router(received: Arc<AtomicUsize>, redirect: Arc<AtomicUsize>) -> Router {
    Router::new()
        .route("/v1/call", redirected_call(received))
        .route("/redirected", redirected_sink(redirect))
}

fn oversized_router(count: Arc<AtomicUsize>) -> Router {
    Router::new().route(
        "/v1/call",
        post(move || {
            let count = count.clone();
            async move {
                count.fetch_add(1, Ordering::SeqCst);
                "a".repeat(17 * 1024 * 1024)
            }
        }),
    )
}

struct Fixture {
    backend: Backend,
    origin: String,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new() -> Self {
        let (origin, server) = start_server(fixture_router()).await;
        let backend = Backend::new(ProviderConfig::new(&origin, TOKEN).unwrap());
        Self {
            backend,
            origin,
            server,
        }
    }
}

async fn assert_remote_file_calls(backend: &Backend) {
    let response: CallToolResult = backend
        .call(CallToolRequestParams::new("open_file"))
        .await
        .unwrap();
    assert_eq!(response.content[0].as_text().unwrap().text, "ok");
    let error = backend
        .call(CallToolRequestParams::new("list_files"))
        .await
        .unwrap_err();
    assert!(matches!(error, Failure::Protocol { code: -32611, .. }));
}

#[tokio::test]
async fn remote_wire_catalog_and_error_are_preserved() {
    let f = Fixture::new().await;
    let tools: Vec<Tool> = f.backend.tools().await.unwrap();
    assert_eq!(tools.len(), 10);
    assert_remote_file_calls(&f.backend).await;
    // Replacing the client must not own or shut down the remote server.
    let replacement = Backend::new(ProviderConfig::new(&f.origin, TOKEN).unwrap());
    assert_eq!(replacement.tools().await.unwrap().len(), 10);
    f.server.abort();
}

#[test]
fn rejects_untrusted_origin_and_empty_token() {
    for origin in [
        "http://outside.example:8000",
        "http://radare2-provider:8000/else",
        "http://user@radare2-provider:8000",
        "http://radare2-provider:8000/?x=y",
    ] {
        assert!(ProviderConfig::new(origin, TOKEN).is_err());
    }
    assert!(ProviderConfig::new("http://radare2-provider:8000", "").is_err());
}

#[tokio::test]
async fn wire_error_with_gateway_owned_public_audit() {
    let f = Fixture::new().await;
    let router = wire_router(f.backend.clone());
    let session = wire_session(&router).await;
    assert_wire_tools(&router, session.as_deref()).await;
    assert_wire_caller_rejection(&router, session.as_deref()).await;
    f.server.abort();
}

#[tokio::test]
async fn ambiguous_call_is_not_replayed_or_redirected() {
    let received = Arc::new(AtomicUsize::new(0));
    let redirect = Arc::new(AtomicUsize::new(0));
    let router = redirect_router(received.clone(), redirect.clone());
    let (origin, server) = start_server(router).await;
    let backend = Backend::new(ProviderConfig::new(&origin, TOKEN).unwrap());
    assert!(matches!(
        backend
            .call(CallToolRequestParams::new("set_comment"))
            .await,
        Err(Failure::OutcomeUnknown)
    ));
    assert_eq!(received.load(Ordering::SeqCst), 1);
    assert_eq!(redirect.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn oversized_provider_result_is_rejected_without_retry() {
    let count = Arc::new(AtomicUsize::new(0));
    let (origin, server) = start_server(oversized_router(count.clone())).await;
    let backend = Backend::new(ProviderConfig::new(&origin, TOKEN).unwrap());
    assert!(matches!(
        backend
            .call(CallToolRequestParams::new("set_comment"))
            .await,
        Err(Failure::OutcomeUnknown)
    ));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    server.abort();
}
