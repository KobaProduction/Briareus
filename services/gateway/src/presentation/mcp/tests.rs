use super::*;
use crate::presentation::auth::bearer_token;
use axum::{
    Json, Router,
    body::{Bytes, to_bytes},
    routing::any,
};
use std::{
    convert::Infallible,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

fn principal(subject: &str, client_id: &str, lifetime: u64) -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: subject.into(),
        client_id: client_id.into(),
        username: subject.into(),
        display_name: subject.into(),
        roles: vec!["fixture-node".into()],
        scopes: vec![],
        expires_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + lifetime,
    }
}
fn service() -> ServiceIdentity {
    ServiceIdentity::new("github", "Fixture Hand", "svc").unwrap()
}
fn request(method: Method, session: Option<&str>, body: &'static str) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri("/svc/github/mcp?fixture=one%20two")
        .header("host", "public.example")
        .header("origin", "https://public.example")
        .header("authorization", "Bearer never-forward-fixture")
        .header("cookie", "private=fixture")
        .header("x-forwarded-user", "untrusted")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2026-07-28");
    if let Some(id) = session {
        builder = builder.header(SESSION_HEADER, id);
    }
    builder.body(Body::from(body)).unwrap()
}
async fn server(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

// Each isolated transport test owns a unique durable journal and cleans it
// up only after its Gateway has released the file lock.
struct TestJournalDir(std::path::PathBuf);

impl TestJournalDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self(std::env::temp_dir().join(format!(
            "briareus-gateway-audit-fixture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestJournalDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const FORWARDING_INIT: &str =
    r#"{ "jsonrpc":"2.0", "id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#;
const FORWARDING_NEW: &str =
    r#"{"jsonrpc":"2.0","id":2,"method":"future/extension","params":{"unknown":[1,2]}}"#;
const FORWARDING_RESULT: &str =
    r#"{ "jsonrpc":"2.0", "id":2,"result":{"resultType":"complete","unknown":"preserved"}}"#;

async fn assert_guidance_proof(gateway: &McpGateway, url: &str, name: &str) {
    let user = principal("alice", "fixture", 60);
    let mut req = request(Method::POST, None, FORWARDING_INIT);
    req.headers_mut().insert(
        briareus_guidance::HEADER,
        header::HeaderValue::from_static("forged"),
    );
    let service = ServiceIdentity::new(name, "Fixture", "svc").unwrap();
    let response = gateway.handle(service, url.to_owned(), &user, req).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    let proof = std::str::from_utf8(&body).unwrap();
    assert!(!proof.contains("alice"));
    let authority = briareus_guidance::Authority::new("fixture-token", "fixture", name).unwrap();
    assert!(authority.verify(proof).is_some());
}

#[tokio::test]
async fn guidance_headers_only_reach_opted_in_hand_and_ignore_client_claims() {
    let journal = TestJournalDir::new();
    let gateway = McpGateway::new(journal.path(), journal::MAX_BYTES)
        .unwrap()
        .with_guidance(Some(("fixture-token".into(), "fixture".into())));
    let app = Router::new().route(
        "/mcp",
        any(|headers: HeaderMap| async move {
            headers
                .get(briareus_guidance::HEADER)
                .map(|h| h.to_str().unwrap().to_owned())
                .unwrap_or_default()
        }),
    );
    let (url, server) = server(app).await;
    for name in ["github", "analysis-g"] {
        assert_guidance_proof(&gateway, &url, name).await;
    }
    server.abort();
}

fn forwarding_provider(calls: Arc<AtomicUsize>) -> Router {
    Router::new().route(
        "/mcp",
        any(move |request: Request<Body>| {
            let calls = calls.clone();
            async move { forward_request(request, calls).await }
        }),
    )
}

async fn forward_request(request: Request<Body>, calls: Arc<AtomicUsize>) -> Response {
    assert_forwarding_request(&request);
    let index = calls.fetch_add(1, Ordering::SeqCst);
    let (parts, body) = request.into_parts();
    let raw = to_bytes(body, 65536).await.unwrap();
    forwarding_response(index, &parts.headers, &raw)
}

fn assert_forwarding_request(request: &Request<Body>) {
    assert_eq!(request.uri().query(), Some("fixture=one%20two"));
    for header in ["authorization", "cookie", "origin", "x-forwarded-user"] {
        assert!(!request.headers().contains_key(header), "{header}");
    }
    assert_ne!(request.headers()["host"], "public.example");
    assert_eq!(request.headers()["mcp-protocol-version"], "2026-07-28");
}

fn forwarding_response(index: usize, headers: &axum::http::HeaderMap, raw: &[u8]) -> Response {
    match index {
        0 => forwarding_initialize_response(headers, raw),
        1 => forwarding_tool_response(headers, raw),
        2 => forwarding_backend_gone_response(raw),
        _ => panic!("unexpected dispatch"),
    }
}

fn forwarding_initialize_response(headers: &axum::http::HeaderMap, raw: &[u8]) -> Response {
    assert_eq!(raw, FORWARDING_INIT.as_bytes());
    assert!(!headers.contains_key(SESSION_HEADER));
    Response::builder()
        .status(StatusCode::OK)
        .header(SESSION_HEADER, "hand-session")
        .header("content-type", "application/json")
        .header("set-cookie", "private=upstream")
        .body(Body::from(
            "{\"result\":{\"serverInfo\":{\"name\":\"Hand\"}}}",
        ))
        .unwrap()
}

fn forwarding_tool_response(headers: &axum::http::HeaderMap, raw: &[u8]) -> Response {
    assert_eq!(raw, FORWARDING_NEW.as_bytes());
    assert_eq!(headers[SESSION_HEADER], "hand-session");
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/json")
        .body(Body::from(FORWARDING_RESULT))
        .unwrap()
}

fn forwarding_backend_gone_response(raw: &[u8]) -> Response {
    assert_eq!(raw, FORWARDING_NEW.as_bytes());
    (StatusCode::NOT_FOUND, "backend gone").into_response()
}

struct ForwardingScenario {
    gateway: McpGateway,
    identity: ServiceIdentity,
    url: String,
    owner: VerifiedPrincipal,
    calls: Arc<AtomicUsize>,
    server_task: tokio::task::JoinHandle<()>,
    _journal: TestJournalDir,
}

impl ForwardingScenario {
    async fn new() -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let (url, server_task) = server(forwarding_provider(calls.clone())).await;
        let journal = TestJournalDir::new();
        let gateway = McpGateway::new(journal.path(), journal::MAX_BYTES).unwrap();
        Self {
            gateway,
            identity: service(),
            url,
            owner: principal("alice", "client", 60),
            calls,
            server_task,
            _journal: journal,
        }
    }

    async fn gateway_request(
        &self,
        owner: &VerifiedPrincipal,
        session: Option<&str>,
        body: &'static str,
    ) -> Response {
        self.gateway
            .handle(
                self.identity.clone(),
                self.url.clone(),
                owner,
                request(Method::POST, session, body),
            )
            .await
    }

    async fn assert_initialization(&self) {
        let response = self
            .gateway_request(&self.owner, None, FORWARDING_INIT)
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[SESSION_HEADER], "hand-session");
        assert!(!response.headers().contains_key("set-cookie"));
        let _ = to_bytes(response.into_body(), 65536).await.unwrap();
    }

    async fn assert_foreign_authorities_rejected(&self) {
        for wrong in [
            principal("bob", "client", 60),
            principal("alice", "other-client", 60),
        ] {
            assert_eq!(
                self.gateway_request(&wrong, Some("hand-session"), FORWARDING_NEW)
                    .await
                    .status(),
                StatusCode::NOT_FOUND
            );
        }
    }

    async fn assert_duplicate_session_header_rejected(&self) {
        let mut duplicate = request(Method::POST, Some("hand-session"), FORWARDING_NEW);
        duplicate
            .headers_mut()
            .append(SESSION_HEADER, "other".parse().unwrap());
        let response = self
            .gateway
            .handle(
                self.identity.clone(),
                self.url.clone(),
                &self.owner,
                duplicate,
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(self.calls.load(Ordering::SeqCst), 1);
    }

    async fn assert_authority_and_header_binding(&self) {
        self.assert_foreign_authorities_rejected().await;
        self.assert_duplicate_session_header_rejected().await;
    }

    async fn assert_valid_call_after_token_rotation(&self) {
        let renewed = principal("alice", "client", 120);
        let response = self
            .gateway_request(&renewed, Some("hand-session"), FORWARDING_NEW)
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), 65536).await.unwrap(),
            FORWARDING_RESULT
        );
    }

    async fn assert_backend_failure_not_replayed(&self) {
        let response = self
            .gateway_request(&self.owner, Some("hand-session"), FORWARDING_NEW)
            .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            to_bytes(response.into_body(), 65536).await.unwrap(),
            "backend gone"
        );
        let retry = self
            .gateway_request(&self.owner, Some("hand-session"), FORWARDING_NEW)
            .await;
        assert_eq!(retry.status(), StatusCode::NOT_FOUND);
        assert_eq!(self.calls.load(Ordering::SeqCst), 3);
    }
}

impl Drop for ForwardingScenario {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

#[tokio::test]
async fn forwards_exact_bytes_and_backend_session_no_replay_or_authority_leak() {
    let scenario = ForwardingScenario::new().await;
    scenario.assert_initialization().await;
    scenario.assert_authority_and_header_binding().await;
    scenario.assert_valid_call_after_token_rotation().await;
    scenario.assert_backend_failure_not_replayed().await;
}

struct McpTestServer {
    gateway: McpGateway,
    url: String,
    server_task: tokio::task::JoinHandle<()>,
    _journal: TestJournalDir,
}

impl McpTestServer {
    async fn new(app: Router) -> Self {
        Self::start(app, None, journal::MAX_BYTES).await
    }

    async fn observed(app: Router) -> Self {
        Self::start(app, Some(GatewayTelemetry::default()), journal::MAX_BYTES).await
    }

    async fn with_journal_limit(app: Router, journal_limit: u64) -> Self {
        Self::start(app, None, journal_limit).await
    }

    async fn start(app: Router, telemetry: Option<GatewayTelemetry>, journal_limit: u64) -> Self {
        let (url, server_task) = server(app).await;
        let journal = TestJournalDir::new();
        let gateway = McpGateway::new(journal.path(), journal_limit).unwrap();
        let gateway = match telemetry {
            Some(value) => gateway.with_audit_telemetry(value),
            None => gateway,
        };
        Self {
            gateway,
            url,
            server_task,
            _journal: journal,
        }
    }

    fn journal_path(&self) -> &std::path::Path {
        self._journal.path()
    }

    async fn handle(&self, principal: &VerifiedPrincipal, request: Request<Body>) -> Response {
        self.gateway
            .handle(service(), self.url.clone(), principal, request)
            .await
    }
}

impl Drop for McpTestServer {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

fn expiring_event_stream_provider() -> Router {
    Router::new().route(
        "/mcp",
        any(|request: Request<Body>| async move {
            assert_eq!(request.method(), Method::GET);
            let event = Bytes::from_static(b"id: 1\ndata: {\"resultType\":\"complete\"}\n\n");
            let body = futures_util::stream::once(async { Ok::<_, Infallible>(event) })
                .chain(futures_util::stream::pending());
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(body))
                .unwrap()
        }),
    )
}

async fn assert_event_stream_expires(response: Response) {
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let mut stream = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(first, "id: 1\ndata: {\"resultType\":\"complete\"}\n\n");
    assert!(
        tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn streaming_response_is_not_buffered_and_expires_at_admitting_token() {
    let fixture = McpTestServer::new(expiring_event_stream_provider()).await;
    let owner = principal("alice", "client", 2);
    let response = tokio::time::timeout(
        Duration::from_secs(1),
        fixture.handle(&owner, request(Method::GET, None, "")),
    )
    .await
    .unwrap();
    assert_event_stream_expires(response).await;
}

fn delayed_post_provider(calls: Arc<AtomicUsize>) -> Router {
    Router::new().route(
        "/mcp",
        any(move || {
            let calls = calls.clone();
            async move { delayed_hand_response(calls).await }
        }),
    )
}

async fn delayed_hand_response(calls: Arc<AtomicUsize>) -> (StatusCode, &'static str) {
    calls.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(3)).await;
    (StatusCode::OK, "hand result")
}

async fn assert_delayed_post_completes(
    fixture: &McpTestServer,
    owner: &VerifiedPrincipal,
    calls: &AtomicUsize,
) {
    let response = fixture
        .handle(owner, request(Method::POST, None, "{}"))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 65536).await.unwrap(),
        "hand result"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

async fn assert_expired_post_rejected(fixture: &McpTestServer, calls: &AtomicUsize) {
    let expired = principal("alice", "client", 1);
    let response = fixture
        .handle(&expired, request(Method::POST, None, "{}"))
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!((1..=2).contains(&calls.load(Ordering::SeqCst)));
}

#[tokio::test]
async fn post_completes_without_control_panel_or_global_call_deadline() {
    let calls = Arc::new(AtomicUsize::new(0));
    let fixture = McpTestServer::new(delayed_post_provider(calls.clone())).await;
    let owner = principal("alice", "client", 60);
    assert_delayed_post_completes(&fixture, &owner, &calls).await;
    assert_expired_post_rejected(&fixture, &calls).await;
}

fn unavailable_hand_provider() -> Router {
    Router::new().route(
        "/mcp",
        any(|| async { (StatusCode::SERVICE_UNAVAILABLE, "fixture unavailable") }),
    )
}

async fn assert_upstream_http_failure(fixture: &McpTestServer, owner: &VerifiedPrincipal) {
    let response = fixture
        .handle(owner, request(Method::POST, None, "{}"))
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.extensions().get::<ProxyFailure>(),
        Some(&ProxyFailure::UpstreamHttp)
    );
    assert_eq!(
        to_bytes(response.into_body(), 65536).await.unwrap(),
        "fixture unavailable"
    );
}

async fn assert_local_capacity_failure(fixture: &mut McpTestServer, owner: &VerifiedPrincipal) {
    fixture.gateway.in_flight = Arc::new(Semaphore::new(0));
    let response = fixture
        .handle(owner, request(Method::POST, None, "{}"))
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.extensions().get::<ProxyFailure>(),
        Some(&ProxyFailure::McpExchangeCapacity)
    );
    assert!(
        to_bytes(response.into_body(), 65536)
            .await
            .unwrap()
            .is_empty()
    );
}

fn assert_session_failure_categories() {
    assert_eq!(
        session_failure(StatusCode::BAD_GATEWAY)
            .extensions()
            .get::<ProxyFailure>(),
        Some(&ProxyFailure::McpSessionConflict)
    );
    assert_eq!(
        session_failure(StatusCode::SERVICE_UNAVAILABLE)
            .extensions()
            .get::<ProxyFailure>(),
        Some(&ProxyFailure::McpSessionUnavailable)
    );
    assert!(
        session_failure(StatusCode::NOT_FOUND)
            .extensions()
            .get::<ProxyFailure>()
            .is_none()
    );
}

#[tokio::test]
async fn upstream_http_and_local_capacity_have_distinct_failure_categories() {
    let mut fixture = McpTestServer::new(unavailable_hand_provider()).await;
    let owner = principal("alice", "client", 60);
    assert_upstream_http_failure(&fixture, &owner).await;
    assert_local_capacity_failure(&mut fixture, &owner).await;
    assert_session_failure_categories();
}

#[test]
fn private_skills_administration_headers_are_never_forwarded_from_clients() {
    let mut headers = HeaderMap::new();
    headers.insert("x-briareus-skill-identity", "forged".parse().unwrap());
    headers.insert(
        briareus_skills_contracts::SKILLS_OPERATOR_HEADER,
        "forged".parse().unwrap(),
    );
    assert!(transport_headers(&headers).is_empty());
}

const PASSIVE_TOOL_CALL: &str = r#"{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"list_actions","arguments":{"opaque":"keep exact"}}}"#;
const PASSIVE_TOOL_SSE: &str = concat!(
    "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\n",
    "id: 42\r\nevent: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":42,\"result\":{\"isError\":true,\"content\":[{\"type\":\"text\",\"text\":\"secret response remains private\"}]}}\r\n\r\n"
);

fn passive_tool_observation_provider() -> Router {
    Router::new().route(
        "/mcp",
        any(|request: Request<Body>| async move {
            let raw = to_bytes(request.into_body(), 65536).await.unwrap();
            assert_eq!(raw.as_ref(), PASSIVE_TOOL_CALL.as_bytes());
            let chunks = PASSIVE_TOOL_SSE
                .as_bytes()
                .chunks(2)
                .map(|part| Ok::<_, Infallible>(Bytes::copy_from_slice(part)))
                .collect::<Vec<_>>();
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(futures_util::stream::iter(chunks)))
                .unwrap()
        }),
    )
}

fn streamed_tool_call_request() -> Request<Body> {
    let chunks = PASSIVE_TOOL_CALL
        .as_bytes()
        .chunks(1)
        .map(|part| Ok::<_, Infallible>(Bytes::copy_from_slice(part)))
        .collect::<Vec<_>>();
    Request::builder()
        .method(Method::POST)
        .uri("/svc/github/mcp")
        .header("content-type", "application/json")
        .body(Body::from_stream(futures_util::stream::iter(chunks)))
        .unwrap()
}

async fn assert_streamed_tool_result(response: Response) {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let received = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(received.as_ref(), PASSIVE_TOOL_SSE.as_bytes());
}

#[tokio::test]
async fn passive_tool_observation_preserves_json_rpc_request_and_sse_response_bytes() {
    let fixture = McpTestServer::observed(passive_tool_observation_provider()).await;
    let owner = principal("alice", "client", 60);
    let response = fixture.handle(&owner, streamed_tool_call_request()).await;
    assert_streamed_tool_result(response).await;
}

const DROPPED_STREAM_CALL: &str = r#"{"jsonrpc":"2.0","id":61,"method":"tools/call","params":{"name":"browser_open","arguments":{}}}"#;

fn pending_tool_provider() -> Router {
    Router::new().route(
        "/mcp",
        any(|request: Request<Body>| async move {
            let _ = to_bytes(request.into_body(), 65536).await.unwrap();
            let body = futures_util::stream::pending::<Result<Bytes, Infallible>>();
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(body))
                .unwrap()
        }),
    )
}

async fn assert_processing_audit(gateway: &McpGateway) {
    let pending = gateway.audit_recent(None, 1).await.unwrap();
    assert_eq!(pending["records"][0]["phase"], "processing");
    assert_eq!(pending["records"][0]["tool"], "browser_open");
}

async fn assert_interrupted_audit(gateway: &McpGateway) {
    let interrupted = gateway.audit_recent(None, 1).await.unwrap();
    assert_eq!(interrupted["records"][0]["phase"], "interrupted");
    assert_eq!(interrupted["records"][0]["mcp_outcome"], "interrupted");
    assert_eq!(
        interrupted["records"][0]["http_status"],
        serde_json::Value::Null
    );
    assert_eq!(interrupted["total_calls"], 1);
    assert!(!interrupted.to_string().contains("alice"));
}

#[tokio::test]
async fn dropped_stream_ends_processing_as_durable_interruption() {
    let fixture = McpTestServer::new(pending_tool_provider()).await;
    let owner = principal("alice", "client", 60);
    let response = fixture
        .handle(&owner, request(Method::POST, None, DROPPED_STREAM_CALL))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_processing_audit(&fixture.gateway).await;
    drop(response);
    assert_interrupted_audit(&fixture.gateway).await;
}

async fn assert_connection_failure(gateway: &McpGateway, url: String) {
    const CALL: &str = r#"{"jsonrpc":"2.0","id":65,"method":"tools/call","params":{"name":"browser_open","arguments":{}}}"#;
    let response = gateway
        .handle(
            service(),
            url,
            &principal("alice", "client", 60),
            request(Method::POST, None, CALL),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let recent = gateway.audit_recent(None, 1).await.unwrap();
    assert!(recent["records"].as_array().unwrap().is_empty());
    assert_eq!(recent["total_calls"], 0);
    let raw = gateway.audit_page(0, 65536).await.unwrap();
    assert_eq!(raw["records"][1]["http_status"], 502);
}

#[tokio::test]
async fn upstream_connection_failure_is_recorded_as_http_error_not_interrupted() {
    let (url, server_task) = server(Router::new()).await;
    server_task.abort();
    let _ = server_task.await;
    let audit_root = TestJournalDir::new();
    let gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES).unwrap();
    assert_connection_failure(&gateway, url).await;
    drop(gateway);
}

const OWNED_JOURNAL_CALL: &str = r#"{"jsonrpc":"2.0","id":"42","method":"tools/call","params":{"name":"list_actions","arguments":{"sensitive":"never store"}}}"#;
const OWNED_JOURNAL_RESULT: &str = r#"{"jsonrpc":"2.0","id":"42","result":{"isError":true,"content":[{"type":"text","text":"secret output"}]}}"#;

fn owned_journal_provider() -> Router {
    Router::new().route(
        "/mcp",
        any(|request: Request<Body>| async move {
            let raw = to_bytes(request.into_body(), 65536).await.unwrap();
            assert_eq!(raw.as_ref(), OWNED_JOURNAL_CALL.as_bytes());
            Response::builder()
                .header("content-type", "application/json")
                .body(Body::from(OWNED_JOURNAL_RESULT))
                .unwrap()
        }),
    )
}

fn owned_journal_request() -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri("/svc/github/mcp")
        .header("content-type", "application/json")
        .body(Body::from(OWNED_JOURNAL_CALL))
        .unwrap()
}

fn read_owned_journal_records(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path.join("events.ndjson"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn assert_owned_journal_privacy(records: &[serde_json::Value]) {
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["subject"], "alice");
    assert_eq!(records[0]["service"], "github");
    assert_eq!(records[1]["event"], "identified");
    assert_eq!(records[1]["tool"], "list_actions");
    assert_eq!(records[2]["mcp_outcome"], "tool_error");
    assert_eq!(records[2]["tool"], "list_actions");
    let encoded = serde_json::to_string(records).unwrap();
    assert!(!encoded.contains("never store"));
    assert!(!encoded.contains("secret output"));
}

#[tokio::test]
async fn owned_gateway_journal_retains_tool_outcome_with_no_panel_api() {
    let fixture = McpTestServer::with_journal_limit(owned_journal_provider(), 65536).await;
    let owner = principal("alice", "client", 60);
    let response = fixture.handle(&owner, owned_journal_request()).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 65536).await.unwrap(),
        OWNED_JOURNAL_RESULT
    );
    assert_owned_journal_privacy(&read_owned_journal_records(fixture.journal_path()));
}

fn large_result_provider() -> Router {
    Router::new().route(
        "/mcp",
        any(|request: Request<Body>| async move {
            let bytes = to_bytes(request.into_body(), 65536).await.unwrap();
            let rpc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let tool = rpc["params"]["name"].as_str().unwrap();
            let result = large_tool_result(tool);
            let body = serde_json::json!({
                "jsonrpc":"2.0","id":rpc["id"],"result":result
            })
            .to_string();
            Response::builder()
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap()
        }),
    )
}

fn large_tool_result(tool: &str) -> serde_json::Value {
    match tool {
        "coolify_list_applications" => large_applications_result(),
        "get_mobile_screenshot" => large_screenshot_result(),
        other => panic!("unexpected large-result tool: {other}"),
    }
}

fn large_applications_result() -> serde_json::Value {
    let applications = vec![
        serde_json::json!({
            "name":"fixture","status":"running","details":"x".repeat(900)
        });
        80
    ];
    serde_json::json!({
        "content":[{"type":"text","text":serde_json::to_string(&applications).unwrap()}],
        "structuredContent":{"result":applications},
        "isError":false
    })
}

fn large_screenshot_result() -> serde_json::Value {
    serde_json::json!({
        "content":[{
            "type":"image","data":"A".repeat(2*1024*1024),"mimeType":"image/png"
        }],
        "isError":false
    })
}

fn large_tool_call_request(name: &str, request_id: usize) -> Request<Body> {
    let call = serde_json::json!({
        "jsonrpc":"2.0","id":request_id,"method":"tools/call",
        "params":{"name":name,"arguments":{}}
    });
    Request::builder()
        .method(Method::POST)
        .uri("/svc/github/mcp")
        .header("content-type", "application/json")
        .body(Body::from(call.to_string()))
        .unwrap()
}

async fn assert_large_tool_call(
    fixture: &McpTestServer,
    owner: &VerifiedPrincipal,
    name: &str,
    request_id: usize,
) {
    let response = fixture
        .handle(owner, large_tool_call_request(name, request_id))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    assert!(body.len() > 100_000);
    let rpc: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(rpc["result"]["isError"], false);
}

async fn assert_large_tool_audit(fixture: &McpTestServer) {
    let recent = fixture.gateway.audit_recent(None, 2).await.unwrap();
    assert_eq!(recent["total_calls"], 2);
    assert_eq!(recent["records"][0]["tool"], "get_mobile_screenshot");
    assert_eq!(recent["records"][0]["mcp_outcome"], "succeeded");
    assert_eq!(recent["records"][1]["tool"], "coolify_list_applications");
    assert_eq!(recent["records"][1]["mcp_outcome"], "succeeded");
    let raw = std::fs::read_to_string(fixture.journal_path().join("events.ndjson")).unwrap();
    assert!(raw.len() < 4096, "audit must not retain output bytes");
}

#[tokio::test]
async fn large_native_tool_results_reach_client_and_audit_with_exact_outcomes() {
    let fixture = McpTestServer::new(large_result_provider()).await;
    let owner = principal("alice", "fixture-client", 60);
    assert_large_tool_call(&fixture, &owner, "coolify_list_applications", 1).await;
    assert_large_tool_call(&fixture, &owner, "get_mobile_screenshot", 2).await;
    assert_large_tool_audit(&fixture).await;
}

#[cfg(unix)]
fn prepare_full_journal(path: &std::path::Path) {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    std::fs::create_dir_all(path).unwrap();
    let file = path.join("events.ndjson");
    let mut output = std::fs::File::create(&file).unwrap();
    let mut payload = serde_json::to_string(&serde_json::json!({
        "fixture":"a".repeat(200)
    }))
    .unwrap()
    .into_bytes();
    payload.push(b'\n');
    let mut length = 0usize;
    while length + payload.len() <= 65536 - 250 {
        output.write_all(&payload).unwrap();
        length += payload.len();
    }
    output.sync_all().unwrap();
    drop(output);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[cfg(unix)]
fn counting_hand_provider(calls: Arc<AtomicUsize>) -> Router {
    Router::new().route(
        "/mcp",
        any(move || {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                StatusCode::OK
            }
        }),
    )
}

#[cfg(unix)]
struct FullJournalScenario {
    gateway: McpGateway,
    url: String,
    calls: Arc<AtomicUsize>,
    server_task: tokio::task::JoinHandle<()>,
    _journal: TestJournalDir,
}

#[cfg(unix)]
impl FullJournalScenario {
    async fn new() -> Self {
        let journal = TestJournalDir::new();
        prepare_full_journal(journal.path());
        let calls = Arc::new(AtomicUsize::new(0));
        let (url, server_task) = server(counting_hand_provider(calls.clone())).await;
        let gateway = McpGateway::new(journal.path(), 65536).unwrap();
        Self {
            gateway,
            url,
            calls,
            server_task,
            _journal: journal,
        }
    }

    async fn attempt_call(&self) -> Response {
        self.gateway
            .handle(
                service(),
                self.url.clone(),
                &principal("alice", "client", 60),
                request(Method::POST, None, "{}"),
            )
            .await
    }

    fn dispatched_calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[cfg(unix)]
impl Drop for FullJournalScenario {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

#[cfg(unix)]
#[tokio::test]
async fn full_gateway_audit_refuses_dispatch_before_native_call() {
    let scenario = FullJournalScenario::new().await;
    let response = scenario.attempt_call().await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.extensions().get::<ProxyFailure>(),
        Some(&ProxyFailure::McpAuditUnavailable)
    );
    assert_eq!(scenario.dispatched_calls(), 0);
}

// Native replacement for the legacy transparent relay fixture. Exercise two
// independently owned Hands and both MCP protocol revisions without running
// the upstream Python FastMCP implementation or a Control Panel service.
#[derive(Default)]
struct WireSessions {
    serial: AtomicUsize,
    active: std::sync::Mutex<std::collections::HashSet<String>>,
}

fn wire_provider(name: &'static str) -> Router {
    let sessions = Arc::new(WireSessions::default());
    Router::new().route(
        "/mcp",
        any(move |request| wire_request(request, name, sessions.clone())),
    )
}

fn wire_session_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn assert_wire_request_headers(headers: &HeaderMap) {
    for name in ["authorization", "cookie", "origin", "x-forwarded-user"] {
        assert!(!headers.contains_key(name), "{name}");
    }
    assert!(headers.get("host").is_some());
}

fn delete_wire_session(session: Option<String>, sessions: &WireSessions) -> Response {
    let Some(session) = session else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if sessions.active.lock().unwrap().remove(&session) {
        StatusCode::OK.into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    }
}

fn parse_wire_call(raw: &[u8]) -> serde_json::Value {
    serde_json::from_slice(raw).unwrap()
}

fn initialize_wire_session(
    input: &serde_json::Value,
    name: &str,
    sessions: &WireSessions,
) -> Response {
    let id = sessions.serial.fetch_add(1, Ordering::SeqCst);
    let handle = format!("fixture-wire-{name}-{id}").replace(' ', "-");
    sessions.active.lock().unwrap().insert(handle.clone());
    let reply = serde_json::json!({
        "jsonrpc":"2.0", "id":input["id"],
        "result": {
            "protocolVersion":input["params"]["protocolVersion"],
            "capabilities":{"tools":{},"resources":{},"prompts":{}},
            "serverInfo":{"name":name,"version":"1"}
        }
    });
    Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .header(SESSION_HEADER, handle)
        .body(Body::from(reply.to_string()))
        .unwrap()
}

fn wire_tool_result(input: &serde_json::Value, name: &str) -> serde_json::Value {
    match input["params"]["name"].as_str() {
        Some("identify_fixture") => {
            serde_json::json!({"content":[{"type":"text","text":name}],"isError":false})
        }
        Some("add_numbers") => {
            let left = input["params"]["arguments"]["left"].as_i64().unwrap();
            let right = input["params"]["arguments"]["right"].as_i64().unwrap();
            serde_json::json!({"content":[{"type":"text","text":(left+right).to_string()}],"structuredContent":{"result":left+right},"isError":false})
        }
        _ => panic!("unsupported synthetic tool"),
    }
}

fn wire_resource_result(input: &serde_json::Value, name: &str) -> serde_json::Value {
    match input["method"].as_str().unwrap_or("") {
        "resources/list" => {
            serde_json::json!({"resources":[{"uri":"fixture://marker", "name":"Fixture marker"}]})
        }
        "resources/read" => {
            serde_json::json!({"contents":[{"uri":input["params"]["uri"],"mimeType":"text/plain","text":format!("Resource from {name}") }]})
        }
        other => panic!("unexpected resource method: {other}"),
    }
}

fn wire_prompt_result(input: &serde_json::Value, name: &str) -> serde_json::Value {
    match input["method"].as_str().unwrap_or("") {
        "prompts/list" => {
            serde_json::json!({"prompts":[{"name":"fixture_prompt", "description":"Synthetic provider prompt"}]})
        }
        "prompts/get" => {
            serde_json::json!({"description":format!("Prompt from {name}"),"messages":[{"role":"user","content":{"type":"text","text":name}}]})
        }
        other => panic!("unexpected prompt method: {other}"),
    }
}

fn wire_method_result(input: &serde_json::Value, name: &str) -> serde_json::Value {
    match input["method"].as_str().unwrap_or("") {
        "tools/list" => serde_json::json!({"tools":[
            {"name":"identify_fixture", "inputSchema":{"type":"object","properties":{}}},
            {"name":"add_numbers", "inputSchema":{"type":"object","properties":{
                "left":{"type":"integer"}, "right":{"type":"integer"}},"required":["left","right"]}}
        ]}),
        "tools/call" => wire_tool_result(input, name),
        "resources/list" | "resources/read" => wire_resource_result(input, name),
        "prompts/list" | "prompts/get" => wire_prompt_result(input, name),
        other => panic!("unexpected MCP wire method: {other}"),
    }
}

async fn wire_post(
    request: Request<Body>,
    session: Option<String>,
    name: &str,
    sessions: &WireSessions,
) -> Response {
    assert_eq!(request.method(), Method::POST);
    let raw = to_bytes(request.into_body(), 65536).await.unwrap();
    let input = parse_wire_call(&raw);
    if input["method"] == "initialize" {
        assert!(session.is_none());
        return initialize_wire_session(&input, name, sessions);
    }
    if !session
        .as_ref()
        .is_some_and(|id| sessions.active.lock().unwrap().contains(id))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    if input["method"] == "notifications/initialized" {
        return StatusCode::ACCEPTED.into_response();
    }
    Json(serde_json::json!({"jsonrpc":"2.0", "id":input["id"], "result":wire_method_result(&input, name)})).into_response()
}

async fn wire_request(request: Request<Body>, name: &str, sessions: Arc<WireSessions>) -> Response {
    let method = request.method().clone();
    let session = wire_session_id(request.headers());
    assert_wire_request_headers(request.headers());
    if method == Method::DELETE {
        return delete_wire_session(session, &sessions);
    }
    wire_post(request, session, name, &sessions).await
}

fn relay_mcp_request(
    method: Method,
    version: &str,
    session: Option<&str>,
    body: serde_json::Value,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri("/svc/github/mcp")
        .header("host", "briareus.example")
        .header("origin", "https://briareus.example")
        .header("authorization", "Bearer private-fixture-token")
        .header("cookie", "not-for-the-hand=1")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", version);
    if let Some(session) = session {
        builder = builder.header(SESSION_HEADER, session);
    }
    builder.body(Body::from(body.to_string())).unwrap()
}

fn wire_initialization(protocol: &str) -> serde_json::Value {
    serde_json::json!({"jsonrpc":"2.0", "id":1,"method":"initialize",
        "params":{"protocolVersion":protocol,"capabilities":{},
            "clientInfo":{"name":"gateway-relay-contract","version":"1"}}})
}

async fn initialize_direct_session(
    direct: &reqwest::Client,
    url: &str,
    protocol: &str,
) -> (String, serde_json::Value) {
    let response = direct
        .post(url)
        .header("accept", "application/json, text/event-stream")
        .json(&wire_initialization(protocol))
        .send()
        .await
        .unwrap();
    let session = response.headers()[SESSION_HEADER]
        .to_str()
        .unwrap()
        .to_string();
    (session, response.json().await.unwrap())
}

async fn initialize_relayed_session(
    gateway: &McpGateway,
    identity: &ServiceIdentity,
    url: &str,
    owner: &VerifiedPrincipal,
    protocol: &str,
) -> (String, serde_json::Value) {
    let response = gateway
        .handle(
            identity.clone(),
            url.to_owned(),
            owner,
            relay_mcp_request(Method::POST, protocol, None, wire_initialization(protocol)),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let session = response.headers()[SESSION_HEADER]
        .to_str()
        .unwrap()
        .to_string();
    let body = to_bytes(response.into_body(), 65536).await.unwrap();
    (session, serde_json::from_slice(&body).unwrap())
}

struct WireContext<'a> {
    gateway: &'a McpGateway,
    direct: &'a reqwest::Client,
    identity: &'a ServiceIdentity,
    url: &'a str,
    owner: &'a VerifiedPrincipal,
    protocol: &'a str,
}

#[derive(Clone, Copy)]
struct WireSessionPair<'a> {
    direct: &'a str,
    relay: &'a str,
}

async fn assert_initialization_parity(context: &WireContext<'_>) -> (String, String) {
    let (direct, expected) =
        initialize_direct_session(context.direct, context.url, context.protocol).await;
    let (relay, actual) = initialize_relayed_session(
        context.gateway,
        context.identity,
        context.url,
        context.owner,
        context.protocol,
    )
    .await;
    assert_eq!(actual, expected);
    assert_eq!(actual["result"]["protocolVersion"], context.protocol);
    (direct, relay)
}

async fn direct_initialized_status(
    context: &WireContext<'_>,
    session: &str,
    message: &serde_json::Value,
) -> StatusCode {
    context
        .direct
        .post(context.url)
        .header(SESSION_HEADER, session)
        .json(message)
        .send()
        .await
        .unwrap()
        .status()
}

async fn relayed_initialized_status(
    context: &WireContext<'_>,
    session: &str,
    message: serde_json::Value,
) -> StatusCode {
    context
        .gateway
        .handle(
            context.identity.clone(),
            context.url.to_owned(),
            context.owner,
            relay_mcp_request(Method::POST, context.protocol, Some(session), message),
        )
        .await
        .status()
}

async fn assert_initialized_parity(context: &WireContext<'_>, sessions: WireSessionPair<'_>) {
    let message = serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    let expected = direct_initialized_status(context, sessions.direct, &message).await;
    let actual = relayed_initialized_status(context, sessions.relay, message).await;
    assert_eq!(actual, expected);
}

fn wire_tool_cases() -> [(u64, &'static str, serde_json::Value); 3] {
    [
        (100, "tools/list", serde_json::json!({})),
        (
            101,
            "tools/call",
            serde_json::json!({"name":"identify_fixture","arguments":{}}),
        ),
        (
            102,
            "tools/call",
            serde_json::json!({"name":"add_numbers","arguments":{"left":4,"right":7}}),
        ),
    ]
}

fn wire_resource_cases() -> [(u64, &'static str, serde_json::Value); 2] {
    [
        (103, "resources/list", serde_json::json!({})),
        (
            104,
            "resources/read",
            serde_json::json!({"uri":"fixture://marker"}),
        ),
    ]
}

fn wire_prompt_cases() -> [(u64, &'static str, serde_json::Value); 2] {
    [
        (105, "prompts/list", serde_json::json!({})),
        (
            106,
            "prompts/get",
            serde_json::json!({"name":"fixture_prompt","arguments":{}}),
        ),
    ]
}

fn wire_operation_cases() -> Vec<(u64, &'static str, serde_json::Value)> {
    wire_tool_cases()
        .into_iter()
        .chain(wire_resource_cases())
        .chain(wire_prompt_cases())
        .collect()
}

async fn direct_wire_response(
    context: &WireContext<'_>,
    session: &str,
    case: (u64, &'static str, serde_json::Value),
) -> (StatusCode, serde_json::Value) {
    let message = serde_json::json!({"jsonrpc":"2.0","id":case.0,"method":case.1,"params":case.2});
    let response = context
        .direct
        .post(context.url)
        .header(SESSION_HEADER, session)
        .header("mcp-protocol-version", context.protocol)
        .json(&message)
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap())
}

async fn relayed_wire_response(
    context: &WireContext<'_>,
    session: &str,
    case: (u64, &'static str, serde_json::Value),
) -> Response {
    let message = serde_json::json!({"jsonrpc":"2.0","id":case.0,"method":case.1,"params":case.2});
    context
        .gateway
        .handle(
            context.identity.clone(),
            context.url.to_owned(),
            context.owner,
            relay_mcp_request(Method::POST, context.protocol, Some(session), message),
        )
        .await
}

async fn assert_wire_operation(
    context: &WireContext<'_>,
    sessions: WireSessionPair<'_>,
    case: (u64, &'static str, serde_json::Value),
) {
    let (status, expected) = direct_wire_response(context, sessions.direct, case.clone()).await;
    let actual = relayed_wire_response(context, sessions.relay, case).await;
    assert_eq!(actual.status(), status);
    let body = to_bytes(actual.into_body(), 65536).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
        expected
    );
}

async fn assert_wire_operations(context: &WireContext<'_>, sessions: WireSessionPair<'_>) {
    for case in wire_operation_cases() {
        assert_wire_operation(context, sessions, case).await;
    }
}

async fn direct_wire_delete(context: &WireContext<'_>, session: &str) -> StatusCode {
    context
        .direct
        .delete(context.url)
        .header(SESSION_HEADER, session)
        .send()
        .await
        .unwrap()
        .status()
}

async fn relayed_wire_delete(context: &WireContext<'_>, session: &str) -> StatusCode {
    context
        .gateway
        .handle(
            context.identity.clone(),
            context.url.to_owned(),
            context.owner,
            relay_mcp_request(
                Method::DELETE,
                context.protocol,
                Some(session),
                serde_json::json!({}),
            ),
        )
        .await
        .status()
}

async fn assert_wire_delete_parity(context: &WireContext<'_>, sessions: WireSessionPair<'_>) {
    assert_eq!(
        relayed_wire_delete(context, sessions.relay).await,
        direct_wire_delete(context, sessions.direct).await
    );
}

fn closed_wire_session_request(protocol: &str, session: &str) -> Request<Body> {
    relay_mcp_request(
        Method::POST,
        protocol,
        Some(session),
        serde_json::json!({"jsonrpc":"2.0","id":750,"method":"tools/list","params":{}}),
    )
}

async fn assert_wire_session_closed(context: &WireContext<'_>, session: &str) {
    let response = context
        .gateway
        .handle(
            context.identity.clone(),
            context.url.to_owned(),
            context.owner,
            closed_wire_session_request(context.protocol, session),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "closed sessions are not replayed"
    );
}

async fn compare_wire_protocol(context: WireContext<'_>) {
    let (direct, relay) = assert_initialization_parity(&context).await;
    let sessions = WireSessionPair {
        direct: &direct,
        relay: &relay,
    };
    assert_initialized_parity(&context, sessions).await;
    assert_wire_operations(&context, sessions).await;
    assert_wire_delete_parity(&context, sessions).await;
    assert_wire_session_closed(&context, sessions.relay).await;
}

async fn compare_hand_protocols(
    gateway: &McpGateway,
    direct: &reqwest::Client,
    owner: &VerifiedPrincipal,
    identity: &ServiceIdentity,
    url: &str,
) {
    for protocol in ["2025-03-26", "2025-11-25"] {
        compare_wire_protocol(WireContext {
            gateway,
            direct,
            identity,
            url,
            owner,
            protocol,
        })
        .await;
    }
}

#[tokio::test]
async fn transparent_tools_resources_prompts_and_sessions_match_direct_hands() {
    let first = server(wire_provider("GitHub Synthetic")).await;
    let second = server(wire_provider("SigNoz Synthetic")).await;
    let journal = TestJournalDir::new();
    let gateway = McpGateway::new(journal.path(), journal::MAX_BYTES).unwrap();
    let owner = principal("fixture-user", "fixture-client", 120);
    let direct = reqwest::Client::builder().no_proxy().build().unwrap();
    let github = ServiceIdentity::new("github", "Synthetic Hand", "svc").unwrap();
    let signoz = ServiceIdentity::new("signoz", "Synthetic Hand", "observability").unwrap();
    compare_hand_protocols(&gateway, &direct, &owner, &github, &first.0).await;
    compare_hand_protocols(&gateway, &direct, &owner, &signoz, &second.0).await;
    first.1.abort();
    second.1.abort();
}

fn mcp_oidc_settings() -> briareus_oidc_verifier_rs::OidcSettings {
    use briareus_oidc_verifier_rs::{OidcSettings, RolesFormat};
    OidcSettings {
        issuer: "http://127.0.0.1:12345".into(),
        audience: "synthetic-project".into(),
        required_role: "fixture-node".into(),
        roles_claim_path: vec!["roles".into()],
        roles_format: RolesFormat::List,
        roles_organization_id: String::new(),
        algorithms: vec!["RS256".into()],
    }
}

fn mcp_origin_auth() -> crate::presentation::auth::GatewayAuth {
    let identity = crate::config::IdentityConfig {
        settings: mcp_oidc_settings(),
        origin: crate::domain::PublicOrigin::parse("https://briareus.example").unwrap(),
        strategy: crate::config::VerificationStrategy::Jwt,
    };
    crate::presentation::auth::GatewayAuth::new(Some(identity)).unwrap()
}

fn mcp_origin_headers(host: &str, origins: &[&str]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("host", host.parse().unwrap());
    for origin in origins {
        headers.append("origin", origin.parse().unwrap());
    }
    headers
}

fn assert_mcp_origin_contract(
    auth: &crate::presentation::auth::GatewayAuth,
    host: &str,
    origins: &[&str],
    expected: Result<(), StatusCode>,
) {
    assert_eq!(
        auth.validate_mcp_headers(&mcp_origin_headers(host, origins)),
        expected
    );
}

const HOST_ORIGIN_CASES: [(&str, &[&str], Result<(), StatusCode>); 5] = [
    ("briareus.example", &[], Ok(())),
    ("briareus.example", &["https://briareus.example"], Ok(())),
    (
        "untrusted.example",
        &[],
        Err(StatusCode::MISDIRECTED_REQUEST),
    ),
    (
        "briareus.example",
        &["https://untrusted.example"],
        Err(StatusCode::FORBIDDEN),
    ),
    (
        "briareus.example",
        &["https://briareus.example", "https://briareus.example"],
        Err(StatusCode::FORBIDDEN),
    ),
];

#[test]
fn gateway_mcp_host_origin_contract_does_not_trust_external_headers() {
    let auth = mcp_origin_auth();
    for (host, origins, expected) in HOST_ORIGIN_CASES {
        assert_mcp_origin_contract(&auth, host, origins, expected);
    }
}

async fn initialize_relay_wire_session(
    gateway: &McpGateway,
    identity: &ServiceIdentity,
    backend: &str,
    owner: &VerifiedPrincipal,
    id: usize,
) -> Response {
    gateway
        .handle(
            identity.clone(),
            backend.to_owned(),
            owner,
            relay_mcp_request(
                Method::POST,
                "2025-03-26",
                None,
                serde_json::json!({"jsonrpc":"2.0","id":id,"method":"initialize",
                "params":{"protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"concurrent-wire-fixture","version":"1"}}}),
            ),
        )
        .await
}

async fn open_wire_session(
    gateway: &McpGateway,
    identity: &ServiceIdentity,
    backend: &str,
    owner: &VerifiedPrincipal,
    id: usize,
) -> String {
    let reply = initialize_relay_wire_session(gateway, identity, backend, owner, id).await;
    assert_eq!(reply.status(), StatusCode::OK, "initialize {id}");
    let session = reply.headers()[SESSION_HEADER]
        .to_str()
        .unwrap()
        .to_string();
    let _ = to_bytes(reply.into_body(), 65536).await.unwrap();
    session
}

const CONCURRENT_WIRE_SESSIONS: usize = 6;
const CALLS_PER_WIRE_SESSION: usize = 8;

struct ConcurrentWireScenario {
    gateway: McpGateway,
    identity: ServiceIdentity,
    backend_url: String,
    owner: VerifiedPrincipal,
    server_task: tokio::task::JoinHandle<()>,
    _journal: TestJournalDir,
}

impl ConcurrentWireScenario {
    async fn new() -> Self {
        let (backend_url, server_task) = server(wire_provider("GitHub Synthetic")).await;
        let journal = TestJournalDir::new();
        let gateway = McpGateway::new(journal.path(), journal::MAX_BYTES).unwrap();
        Self {
            gateway,
            identity: service(),
            backend_url,
            owner: principal("fixture-user", "fixture-client", 240),
            server_task,
            _journal: journal,
        }
    }

    async fn open_sessions(&self) -> Vec<String> {
        let sessions = futures_util::future::join_all((0..CONCURRENT_WIRE_SESSIONS).map(|id| {
            open_wire_session(
                &self.gateway,
                &self.identity,
                &self.backend_url,
                &self.owner,
                id,
            )
        }))
        .await;
        assert_eq!(sessions.len(), CONCURRENT_WIRE_SESSIONS);
        let unique: std::collections::HashSet<_> = sessions.iter().collect();
        assert_eq!(
            unique.len(),
            CONCURRENT_WIRE_SESSIONS,
            "sessions must never alias"
        );
        sessions
    }

    async fn run_calls(&self, sessions: &[String]) -> Vec<ConcurrentWireResult> {
        let calls = (0..CONCURRENT_WIRE_SESSIONS)
            .flat_map(|index| (0..CALLS_PER_WIRE_SESSION).map(move |item| (index, item)))
            .map(|(index, item)| self.call_tool(&sessions[index], index, item));
        tokio::time::timeout(
            Duration::from_secs(30),
            futures_util::future::join_all(calls),
        )
        .await
        .expect("48 interleaved calls must finish with bounded concurrent sessions")
    }

    async fn call_tool(
        &self,
        session: &str,
        session_index: usize,
        call_index: usize,
    ) -> ConcurrentWireResult {
        let call = ConcurrentWireCall::new(session_index, call_index);
        let response = self
            .gateway_request(
                &self.owner,
                Method::POST,
                Some(session),
                call.request_body(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 65536).await.unwrap();
        ConcurrentWireResult {
            call,
            body: serde_json::from_slice(&body).unwrap(),
        }
    }

    async fn gateway_request(
        &self,
        principal: &VerifiedPrincipal,
        method: Method,
        session: Option<&str>,
        body: serde_json::Value,
    ) -> Response {
        self.gateway
            .handle(
                self.identity.clone(),
                self.backend_url.clone(),
                principal,
                relay_mcp_request(method, "2025-03-26", session, body),
            )
            .await
    }

    async fn tools_list_status(
        &self,
        principal: &VerifiedPrincipal,
        session: &str,
        request_id: usize,
    ) -> StatusCode {
        self.gateway_request(
            principal,
            Method::POST,
            Some(session),
            serde_json::json!({
                "jsonrpc":"2.0","id":request_id,"method":"tools/list","params":{}
            }),
        )
        .await
        .status()
    }

    async fn revoke_first_session(&self, sessions: &[String]) {
        assert_eq!(self.delete_session(&sessions[0]).await, StatusCode::OK);
        self.assert_session_isolation(sessions).await;
    }
}

impl ConcurrentWireScenario {
    async fn delete_session(&self, session: &str) -> StatusCode {
        self.gateway_request(
            &self.owner,
            Method::DELETE,
            Some(session),
            serde_json::json!({}),
        )
        .await
        .status()
    }

    async fn assert_session_isolation(&self, sessions: &[String]) {
        for (index, session) in sessions.iter().enumerate() {
            let status = self
                .tools_list_status(&self.owner, session, 500 + index)
                .await;
            let expected = if index == 0 {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            };
            assert_eq!(
                status, expected,
                "closing client 0 must not change session {index}"
            );
        }
    }

    async fn assert_owner_binding(&self, session: &str) {
        self.assert_foreign_owners_rejected(session).await;
        self.assert_bearer_rotation_accepted(session).await;
    }

    async fn assert_foreign_owners_rejected(&self, session: &str) {
        let changed_user = principal("other-user", "fixture-client", 300);
        let changed_client = principal("fixture-user", "another-client", 300);
        for stranger in [&changed_user, &changed_client] {
            for method in [Method::POST, Method::GET, Method::DELETE] {
                let label = method.clone();
                let response = self
                    .gateway_request(
                        stranger,
                        method,
                        Some(session),
                        serde_json::json!({"jsonrpc":"2.0","id":600,"method":"tools/list","params":{}}),
                    )
                    .await;
                assert_eq!(response.status(), StatusCode::NOT_FOUND, "foreign {label}");
            }
        }
    }

    async fn assert_bearer_rotation_accepted(&self, session: &str) {
        let renewed = principal("fixture-user", "fixture-client", 300);
        assert_eq!(
            self.tools_list_status(&renewed, session, 700).await,
            StatusCode::OK,
            "bearer rotation does not change session owner"
        );
    }

    async fn reject_duplicate_session_header(&self, session: &str) {
        let response = self
            .gateway
            .handle(
                self.identity.clone(),
                self.backend_url.clone(),
                &self.owner,
                duplicate_session_request(session),
            )
            .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

impl Drop for ConcurrentWireScenario {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

struct ConcurrentWireCall {
    session_index: usize,
    call_index: usize,
    request_id: usize,
    left: usize,
    expected_result: usize,
}

impl ConcurrentWireCall {
    fn new(session_index: usize, call_index: usize) -> Self {
        let left = session_index * 1000 + call_index;
        Self {
            session_index,
            call_index,
            request_id: session_index * 100 + call_index + 2,
            left,
            expected_result: left + 9,
        }
    }

    fn request_body(&self) -> serde_json::Value {
        serde_json::json!({
            "jsonrpc":"2.0","id":self.request_id,"method":"tools/call",
            "params":{"name":"add_numbers","arguments":{"left":self.left,"right":9}}
        })
    }
}

struct ConcurrentWireResult {
    call: ConcurrentWireCall,
    body: serde_json::Value,
}

fn duplicate_session_request(session: &str) -> Request<Body> {
    let mut request = relay_mcp_request(
        Method::POST,
        "2025-03-26",
        Some(session),
        serde_json::json!({"jsonrpc":"2.0","id":701,"method":"tools/list","params":{}}),
    );
    request
        .headers_mut()
        .append(SESSION_HEADER, session.parse().unwrap());
    request
}

fn assert_concurrent_wire_results(results: Vec<ConcurrentWireResult>) {
    assert_eq!(
        results.len(),
        CONCURRENT_WIRE_SESSIONS * CALLS_PER_WIRE_SESSION
    );
    for result in results {
        assert_eq!(
            result.body["id"], result.call.request_id,
            "client {}, call {}",
            result.call.session_index, result.call.call_index
        );
        assert_eq!(
            result.body["result"]["structuredContent"]["result"],
            result.call.expected_result
        );
        assert_eq!(result.body["result"]["isError"], false);
    }
}

#[tokio::test]
async fn concurrent_wire_sessions_keep_all_48_tool_calls_isolated_and_revocable() {
    let scenario = ConcurrentWireScenario::new().await;
    let sessions = scenario.open_sessions().await;
    let results = scenario.run_calls(&sessions).await;
    assert_concurrent_wire_results(results);
    scenario.revoke_first_session(&sessions).await;
    scenario.assert_owner_binding(&sessions[1]).await;
    scenario.reject_duplicate_session_header(&sessions[1]).await;
}

struct CapacityScenario {
    gateway: McpGateway,
    first: ServiceIdentity,
    first_url: String,
    second: ServiceIdentity,
    second_url: String,
    owner: VerifiedPrincipal,
    first_task: tokio::task::JoinHandle<()>,
    second_task: tokio::task::JoinHandle<()>,
    _journal: TestJournalDir,
}

impl CapacityScenario {
    async fn new() -> Self {
        let (first_url, first_task) = server(wire_provider("GitHub Synthetic")).await;
        let (second_url, second_task) = server(wire_provider("SigNoz Synthetic")).await;
        let journal = TestJournalDir::new();
        let gateway = McpGateway::new(journal.path(), journal::MAX_BYTES).unwrap();
        Self {
            gateway,
            first: service(),
            first_url,
            second: ServiceIdentity::new("signoz", "Fixture Hand", "observability").unwrap(),
            second_url,
            owner: principal("fixture-user", "fixture-client", 240),
            first_task,
            second_task,
            _journal: journal,
        }
    }

    async fn open_session(
        &self,
        identity: &ServiceIdentity,
        url: &str,
        request_id: usize,
    ) -> String {
        open_wire_session(&self.gateway, identity, url, &self.owner, request_id).await
    }

    async fn delete_session(
        &self,
        identity: &ServiceIdentity,
        url: &str,
        session: &str,
    ) -> StatusCode {
        self.gateway
            .handle(
                identity.clone(),
                url.to_owned(),
                &self.owner,
                relay_mcp_request(
                    Method::DELETE,
                    "2025-03-26",
                    Some(session),
                    serde_json::json!({}),
                ),
            )
            .await
            .status()
    }

    async fn fill_first_hand_capacity(&self) -> Vec<String> {
        let mut sessions = Vec::with_capacity(128);
        for batch in 0..16 {
            let opened =
                futures_util::future::join_all((0..8).map(|index| {
                    self.open_session(&self.first, &self.first_url, batch * 8 + index)
                }))
                .await;
            sessions.extend(opened);
        }
        let unique: std::collections::HashSet<_> = sessions.iter().collect();
        assert_eq!(unique.len(), 128);
        sessions
    }

    async fn assert_first_hand_is_full(&self) {
        let response = self
            .gateway
            .handle(
                self.first.clone(),
                self.first_url.clone(),
                &self.owner,
                capacity_probe_request(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    async fn assert_second_hand_is_independent(&self) {
        let session = self.open_session(&self.second, &self.second_url, 140).await;
        assert_eq!(
            self.delete_session(&self.second, &self.second_url, &session)
                .await,
            StatusCode::OK
        );
    }

    async fn release_and_reuse_slot(&self, sessions: &mut Vec<String>) {
        let removed = sessions.pop().unwrap();
        assert_eq!(
            self.delete_session(&self.first, &self.first_url, &removed)
                .await,
            StatusCode::OK
        );
        sessions.push(self.open_session(&self.first, &self.first_url, 141).await);
    }

    async fn close_first_hand_sessions(&self, sessions: &[String]) {
        for batch in sessions.chunks(8) {
            let results = futures_util::future::join_all(
                batch
                    .iter()
                    .map(|session| self.delete_session(&self.first, &self.first_url, session)),
            )
            .await;
            assert!(results.into_iter().all(|status| status == StatusCode::OK));
        }
    }
}

impl Drop for CapacityScenario {
    fn drop(&mut self) {
        self.first_task.abort();
        self.second_task.abort();
    }
}

fn capacity_probe_request() -> Request<Body> {
    relay_mcp_request(
        Method::POST,
        "2025-03-26",
        None,
        serde_json::json!({"jsonrpc":"2.0","id":129,"method":"initialize","params":{}}),
    )
}

#[tokio::test]
async fn each_hand_enforces_128_sessions_then_delete_recovers_capacity() {
    let scenario = CapacityScenario::new().await;
    let mut sessions = scenario.fill_first_hand_capacity().await;
    scenario.assert_first_hand_is_full().await;
    scenario.assert_second_hand_is_independent().await;
    scenario.release_and_reuse_slot(&mut sessions).await;
    scenario.close_first_hand_sessions(&sessions).await;
}

#[derive(Default)]
struct FaultedWire {
    init_attempts: AtomicUsize,
    business_posts: AtomicUsize,
    committed_effects: AtomicUsize,
}
fn interrupted_initialize_response() -> Response {
    Response::builder()
        .status(200)
        .header("content-type", "text/event-stream")
        .body(Body::empty())
        .unwrap()
}

fn successful_faulted_initialize(call: &serde_json::Value, count: usize) -> Response {
    let reply = serde_json::json!({
        "jsonrpc":"2.0", "id":call["id"],"result":{
            "protocolVersion":"2025-03-26","capabilities":{},
            "serverInfo":{"name":"Fault Wire","version":"1"}
        }
    });
    Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .header(SESSION_HEADER, format!("fault-session-{count}"))
        .body(Body::from(reply.to_string()))
        .unwrap()
}

fn faulted_initialize(call: &serde_json::Value, state: &FaultedWire) -> Response {
    let count = state.init_attempts.fetch_add(1, Ordering::SeqCst);
    if count == 0 {
        return interrupted_initialize_response();
    }
    successful_faulted_initialize(call, count)
}

fn faulted_business_call(state: &FaultedWire) -> Response {
    let posts = state.business_posts.fetch_add(1, Ordering::SeqCst);
    if posts == 0 {
        state.committed_effects.fetch_add(1, Ordering::SeqCst);
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(serde_json::json!({"jsonrpc":"2.0","id":2,
        "result":{"structuredContent":{"result":19},"isError":false}}))
    .into_response()
}

async fn faulted_wire_request(request: Request<Body>, state: Arc<FaultedWire>) -> Response {
    let session = wire_session_id(request.headers());
    let body = to_bytes(request.into_body(), 65536).await.unwrap();
    let call: serde_json::Value = serde_json::from_slice(&body).unwrap();
    if call["method"] == "initialize" {
        return faulted_initialize(&call, &state);
    }
    assert!(
        session.is_some(),
        "business call requires explicit active session"
    );
    if call["method"] == "tools/call" {
        return faulted_business_call(&state);
    }
    StatusCode::ACCEPTED.into_response()
}

fn faulted_wire_provider(state: Arc<FaultedWire>) -> Router {
    Router::new().route(
        "/mcp",
        any(move |request| faulted_wire_request(request, state.clone())),
    )
}

struct FaultedWireScenario {
    gateway: McpGateway,
    identity: ServiceIdentity,
    url: String,
    owner: VerifiedPrincipal,
    state: Arc<FaultedWire>,
    server_task: tokio::task::JoinHandle<()>,
    _journal: TestJournalDir,
}

impl FaultedWireScenario {
    async fn new() -> Self {
        let state = Arc::new(FaultedWire::default());
        let (url, server_task) = server(faulted_wire_provider(state.clone())).await;
        let journal = TestJournalDir::new();
        let gateway = McpGateway::new(journal.path(), journal::MAX_BYTES).unwrap();
        Self {
            gateway,
            identity: service(),
            url,
            owner: principal("fixture", "client", 120),
            state,
            server_task,
            _journal: journal,
        }
    }

    async fn gateway_request(&self, session: Option<&str>, body: serde_json::Value) -> Response {
        self.gateway
            .handle(
                self.identity.clone(),
                self.url.clone(),
                &self.owner,
                relay_mcp_request(Method::POST, "2025-03-26", session, body),
            )
            .await
    }

    async fn initialize(&self) -> Response {
        self.gateway_request(
            None,
            serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
        )
        .await
    }

    async fn open_session(&self, request_id: usize) -> String {
        open_wire_session(
            &self.gateway,
            &self.identity,
            &self.url,
            &self.owner,
            request_id,
        )
        .await
    }

    async fn business_call(&self, session: &str, request_id: usize) -> Response {
        self.gateway_request(Some(session), faulted_business_call_request(request_id))
            .await
    }

    async fn assert_initialization_not_replayed(&self) -> String {
        let initial = self.initialize().await;
        assert_eq!(initial.status(), StatusCode::OK);
        assert!(!initial.headers().contains_key(SESSION_HEADER));
        assert!(
            to_bytes(initial.into_body(), 65536)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(self.state.init_attempts.load(Ordering::SeqCst), 1);
        let session = self.open_session(2).await;
        assert_eq!(
            self.state.init_attempts.load(Ordering::SeqCst),
            2,
            "Gateway never auto-retries initialization"
        );
        session
    }

    async fn assert_ambiguous_business_post_not_replayed(&self, session: &str) {
        let first = self.business_call(session, 3).await;
        assert_eq!(first.status(), StatusCode::NOT_FOUND);
        assert_eq!(self.state.business_posts.load(Ordering::SeqCst), 1);
        assert_eq!(self.state.committed_effects.load(Ordering::SeqCst), 1);
        let second = self.business_call(session, 4).await;
        assert_eq!(second.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            self.state.business_posts.load(Ordering::SeqCst),
            1,
            "dispatched POST must never be replayed"
        );
    }

    async fn assert_restarted_session_succeeds(&self) {
        let restarted = self.open_session(5).await;
        assert_eq!(self.state.init_attempts.load(Ordering::SeqCst), 3);
        let successful = self.business_call(&restarted, 6).await;
        assert_eq!(successful.status(), StatusCode::OK);
        assert_eq!(self.state.business_posts.load(Ordering::SeqCst), 2);
    }
}

impl Drop for FaultedWireScenario {
    fn drop(&mut self) {
        self.server_task.abort();
    }
}

fn faulted_business_call_request(request_id: usize) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc":"2.0","id":request_id,"method":"tools/call",
        "params":{"name":"add_numbers","arguments":{"left":request_id,"right":9}}
    })
}

#[tokio::test]
async fn interrupted_initialize_and_ambiguous_committed_404_never_replay() {
    let scenario = FaultedWireScenario::new().await;
    let session = scenario.assert_initialization_not_replayed().await;
    scenario
        .assert_ambiguous_business_post_not_replayed(&session)
        .await;
    scenario.assert_restarted_session_succeeds().await;
}

fn assert_malformed_bearer_values(headers: &mut HeaderMap) {
    for value in [
        "Basic token",
        "Bearer ",
        "Bearer token-a,token-b",
        "Bearer token a",
    ] {
        headers.insert("authorization", value.parse().unwrap());
        assert_eq!(bearer_token(headers), None, "malformed bearer {value:?}");
    }
}

#[test]
fn public_mcp_bearer_parser_rejects_duplicate_or_ambiguous_authorization() {
    use crate::presentation::auth::bearer_token;
    let mut headers = HeaderMap::new();
    assert_eq!(bearer_token(&headers), None);
    headers.insert("authorization", "Bearer synthetic-access".parse().unwrap());
    assert_eq!(bearer_token(&headers), Some("synthetic-access"));
    headers.append("authorization", "Bearer another-token".parse().unwrap());
    assert_eq!(
        bearer_token(&headers),
        None,
        "duplicate bearer must deny authentication"
    );
    headers.remove("authorization");
    assert_malformed_bearer_values(&mut headers);
}
