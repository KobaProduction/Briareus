use super::*;
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Default)]
struct Fault {
    initialize: Arc<AtomicUsize>,
    offline: Arc<AtomicBool>,
    lose_reply: Arc<AtomicBool>,
}

async fn intercept(State(fault): State<Fault>, req: Request, next: Next) -> Response {
    if req.method() != Method::POST {
        return next.run(req).await;
    }
    let (parts, body) = req.into_parts();
    let bytes = to_bytes(body, 1024 * 1024).await.unwrap();
    let rpc: Value = serde_json::from_slice(&bytes).unwrap();
    if rpc["method"] == "initialize" {
        fault.initialize.fetch_add(1, Ordering::SeqCst);
        if fault.offline.load(Ordering::SeqCst) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    }
    let reply = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    intercept_reply(&fault, &rpc, reply).await
}

async fn intercept_reply(fault: &Fault, rpc: &Value, reply: Response) -> Response {
    if rpc["method"] == "tools/call" && fault.lose_reply.swap(false, Ordering::SeqCst) {
        // Consume the committed response before simulating a broken gateway.
        let bytes = to_bytes(reply.into_body(), 1024 * 1024).await.unwrap();
        assert!(!bytes.is_empty());
        fault.offline.store(true, Ordering::SeqCst);
        return StatusCode::BAD_GATEWAY.into_response();
    }
    reply
}

async fn start(fault: Fault) -> WireFixture {
    let native = Native::new();
    let router = private_mcp_router(
        native.clone(),
        service_identity("ghidra"),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    )
    .layer(from_fn_with_state(fault, intercept));
    let (url, upstream_task) = serve_loopback(router).await;
    let backend = Backend::new(url).unwrap();
    let (client, public_task) = start_public(backend.clone()).await;
    WireFixture {
        native,
        backend,
        client,
        public_task,
        upstream_task,
    }
}

async fn listing(wire: &WireFixture, tool: &'static str) -> CallToolResult {
    let args = json!({"kind":"list","project_id":"alpha","program":"a.elf"});
    tokio::time::timeout(Duration::from_secs(8), wire.invoke(tool, args))
        .await
        .expect("request must not wait for an extra reconnect")
}

fn assert_failure(result: CallToolResult, category: &str, retryable: bool) {
    assert_eq!(result.is_error, Some(true));
    let outcome = classify_native_result(&result);
    assert_eq!(failure_category(&result, &outcome), category);
    assert_eq!(result.structured_content.unwrap()["retryable"], retryable);
}

async fn lose_response(wire: &WireFixture, fault: &Fault) {
    fault.lose_reply.store(true, Ordering::SeqCst);
    assert_failure(
        listing(wire, "query_actions").await,
        "outcome_unknown",
        false,
    );
    assert_eq!(wire.native.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fault.initialize.load(Ordering::SeqCst), 1);
}

async fn check_outage(wire: &WireFixture, fault: &Fault) {
    assert_failure(
        listing(wire, "query_actions").await,
        "ghidra_unavailable",
        true,
    );
    assert_eq!(fault.initialize.load(Ordering::SeqCst), 2);
    assert!(wire.backend.known_metric("query_actions"));
    assert!(!wire.backend.known_metric("private_fixture"));
    assert!(!wire.backend.known_metric("list_functions"));
    assert_eq!(wire.native.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn lost_native_reply_never_replays_or_reconnects_for_hints() {
    let fault = Fault::default();
    let wire = start(fault.clone()).await;
    lose_response(&wire, &fault).await;
    check_outage(&wire, &fault).await;
    fault.offline.store(false, Ordering::SeqCst);
    let next = listing(&wire, "query_actions").await;
    assert_eq!(
        next.structured_content.unwrap()["actions"][0]["action_name"],
        "native_f"
    );
    assert_eq!(wire.native.calls.load(Ordering::SeqCst), 2);
    wire.shutdown().await;
}

async fn assert_standard_mode(wire: &WireFixture) {
    assert!(!wire.backend.known_metric("query_actions"));
    assert!(wire.backend.known_metric("query_functions"));
    let result = listing(wire, "query_functions").await;
    assert_eq!(
        result.structured_content.unwrap()["functions"][0]["function_name"],
        "native_f"
    );
    assert_eq!(wire.native.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn vocabulary_commit_during_reconnect_uses_the_new_session() {
    let fault = Fault::default();
    let wire = start(fault.clone()).await;
    let prepared = wire
        .backend
        .prepare_mode(VocabularyMode::Standard)
        .await
        .unwrap();
    lose_response(&wire, &fault).await;
    fault.offline.store(false, Ordering::SeqCst);
    wire.backend.connection().await.unwrap();
    wire.backend.activate_mode(prepared).await;
    assert_standard_mode(&wire).await;
    wire.shutdown().await;
}
