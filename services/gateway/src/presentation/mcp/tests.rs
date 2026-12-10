use super::*;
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

#[tokio::test]
async fn forwards_exact_bytes_and_backend_session_no_replay_or_authority_leak() {
    const INIT: &str = r#"{ "jsonrpc":"2.0", "id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25"}}"#;
    const NEW: &str =
        r#"{"jsonrpc":"2.0","id":2,"method":"future/extension","params":{"unknown":[1,2]}}"#;
    const RESULT: &str =
        r#"{ "jsonrpc":"2.0", "id":2,"result":{"resultType":"complete","unknown":"preserved"}}"#;
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let app = Router::new().route(
        "/mcp",
        any(move |req: Request<Body>| {
            let observed = observed.clone();
            async move {
                let n = observed.fetch_add(1, Ordering::SeqCst);
                assert_eq!(req.uri().query(), Some("fixture=one%20two"));
                for h in ["authorization", "cookie", "origin", "x-forwarded-user"] {
                    assert!(!req.headers().contains_key(h), "{h}");
                }
                assert_ne!(req.headers()["host"], "public.example");
                assert_eq!(req.headers()["mcp-protocol-version"], "2026-07-28");
                let (parts, body) = req.into_parts();
                let raw = to_bytes(body, 65536).await.unwrap();
                match n {
                    0 => {
                        assert_eq!(raw, INIT);
                        assert!(!parts.headers.contains_key(SESSION_HEADER));
                        Response::builder()
                            .status(200)
                            .header(SESSION_HEADER, "hand-session")
                            .header("content-type", "application/json")
                            .header("set-cookie", "private=upstream")
                            .body(Body::from(
                                "{\"result\":{\"serverInfo\":{\"name\":\"Hand\"}}}",
                            ))
                            .unwrap()
                    }
                    1 => {
                        assert_eq!(raw, NEW);
                        assert_eq!(parts.headers[SESSION_HEADER], "hand-session");
                        Response::builder()
                            .status(200)
                            .header("content-type", "application/json")
                            .body(Body::from(RESULT))
                            .unwrap()
                    }
                    2 => {
                        assert_eq!(raw, NEW);
                        (StatusCode::NOT_FOUND, "backend gone").into_response()
                    }
                    _ => panic!("unexpected dispatch"),
                }
            }
        }),
    );
    let (url, task) = server(app).await;
    let audit_root = TestJournalDir::new();
    let gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES).unwrap();
    let owner = principal("alice", "client", 60);
    let result = gateway
        .handle(
            service(),
            url.clone(),
            &owner,
            request(Method::POST, None, INIT),
        )
        .await;
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(result.headers()[SESSION_HEADER], "hand-session");
    assert!(!result.headers().contains_key("set-cookie"));
    let _ = to_bytes(result.into_body(), 65536).await.unwrap();
    for wrong in [
        principal("bob", "client", 60),
        principal("alice", "other-client", 60),
    ] {
        assert_eq!(
            gateway
                .handle(
                    service(),
                    url.clone(),
                    &wrong,
                    request(Method::POST, Some("hand-session"), NEW)
                )
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
    }
    let mut duplicate = request(Method::POST, Some("hand-session"), NEW);
    duplicate
        .headers_mut()
        .append(SESSION_HEADER, "other".parse().unwrap());
    assert_eq!(
        gateway
            .handle(service(), url.clone(), &owner, duplicate)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let result = gateway
        .handle(
            service(),
            url.clone(),
            &principal("alice", "client", 120),
            request(Method::POST, Some("hand-session"), NEW),
        )
        .await;
    assert_eq!(result.status(), StatusCode::OK);
    assert_eq!(to_bytes(result.into_body(), 65536).await.unwrap(), RESULT);
    let result = gateway
        .handle(
            service(),
            url.clone(),
            &owner,
            request(Method::POST, Some("hand-session"), NEW),
        )
        .await;
    assert_eq!(result.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        to_bytes(result.into_body(), 65536).await.unwrap(),
        "backend gone"
    );
    assert_eq!(
        gateway
            .handle(
                service(),
                url,
                &owner,
                request(Method::POST, Some("hand-session"), NEW)
            )
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    task.abort();
}

#[tokio::test]
async fn streaming_response_is_not_buffered_and_expires_at_admitting_token() {
    let app = Router::new().route(
        "/mcp",
        any(|req: Request<Body>| async move {
            assert_eq!(req.method(), Method::GET);
            let body = futures_util::stream::once(async {
                Ok::<_, Infallible>(Bytes::from_static(
                    b"id: 1\ndata: {\"resultType\":\"complete\"}\n\n",
                ))
            })
            .chain(futures_util::stream::pending());
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(body))
                .unwrap()
        }),
    );
    let (url, task) = server(app).await;
    let audit_root = TestJournalDir::new();
    let gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES).unwrap();
    let owner = principal("alice", "client", 2);
    let response = tokio::time::timeout(
        Duration::from_secs(1),
        gateway.handle(service(), url, &owner, request(Method::GET, None, "")),
    )
    .await
    .unwrap();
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
    task.abort();
}

#[tokio::test]
async fn post_completes_without_control_panel_or_global_call_deadline() {
    // Only the Hand is running. A long call is not a transport failure.
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let app = Router::new().route(
        "/mcp",
        any(move || {
            let observed = observed.clone();
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_secs(3)).await;
                (StatusCode::OK, "hand result")
            }
        }),
    );
    let (url, task) = server(app).await;
    let audit_root = TestJournalDir::new();
    let gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES).unwrap();
    let owner = principal("alice", "client", 60);
    let response = gateway
        .handle(
            service(),
            url.clone(),
            &owner,
            request(Method::POST, None, "{}"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 65536).await.unwrap(),
        "hand result"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Removing the global timeout must not remove authority expiry.
    let expired = principal("alice", "client", 1);
    let response = gateway
        .handle(service(), url, &expired, request(Method::POST, None, "{}"))
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    // Under concurrent test load the 1s authority can expire before dispatch
    // (one upstream call) or during its 3s operation (two upstream calls).
    // Both must reject the request; neither may retry it after expiry.
    assert!((1..=2).contains(&calls.load(Ordering::SeqCst)));
    task.abort();
}

#[tokio::test]
async fn upstream_http_and_local_capacity_have_distinct_failure_categories() {
    let app = Router::new().route(
        "/mcp",
        any(|| async { (StatusCode::SERVICE_UNAVAILABLE, "fixture unavailable") }),
    );
    let (url, task) = server(app).await;
    let audit_root = TestJournalDir::new();
    let mut gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES).unwrap();
    let owner = principal("alice", "client", 60);
    let response = gateway
        .handle(
            service(),
            url.clone(),
            &owner,
            request(Method::POST, None, "{}"),
        )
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
    gateway.in_flight = Arc::new(Semaphore::new(0));
    let response = gateway
        .handle(service(), url, &owner, request(Method::POST, None, "{}"))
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
    task.abort();
}

#[test]
fn skills_assertions_are_private_and_bound_to_verified_principal() {
    let key = SkillsIdentityKey::new("fixture-token", "fixture-environment").unwrap();
    let audit_root = TestJournalDir::new();
    let gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES)
        .unwrap()
        .with_skills_identity(key.clone());
    let skills = ServiceIdentity::new("skills-manager", "Skills Manager", "knowledge").unwrap();
    let owner = principal("alice", "client", 60);
    let canonical = Url::parse("http://skills-manager-mcp-hand:8000/mcp").unwrap();
    let assertion = gateway
        .skills_context(&skills, &canonical, &Method::POST, &owner)
        .unwrap();
    assert_eq!(
        key.verify(&assertion).unwrap().client().id,
        briareus_skills_contracts::principal_key("alice", "client")
    );
    assert!(
        gateway
            .skills_context(&service(), &canonical, &Method::POST, &owner)
            .is_none()
    );
    assert!(
        gateway
            .skills_context(&skills, &canonical, &Method::GET, &owner)
            .is_none()
    );
    for url in [
        "https://skills-manager-mcp-hand:8000/mcp",
        "http://skills-manager-mcp-hand:9000/mcp",
        "http://another-hand:8000/mcp",
    ] {
        assert!(
            gateway
                .skills_context(&skills, &Url::parse(url).unwrap(), &Method::POST, &owner)
                .is_none()
        );
    }
    let mut headers = HeaderMap::new();
    headers.insert(SKILLS_IDENTITY_HEADER, "forged".parse().unwrap());
    headers.insert(
        briareus_skills_contracts::SKILLS_OPERATOR_HEADER,
        "forged".parse().unwrap(),
    );
    assert!(transport_headers(&headers).is_empty());
}

#[tokio::test]
async fn passive_tool_observation_preserves_json_rpc_request_and_sse_response_bytes() {
    const CALL: &str = r#"{"jsonrpc":"2.0","id":42,"method":"tools/call","params":{"name":"list_actions","arguments":{"opaque":"keep exact"}}}"#;
    const SSE: &str = concat!(
        "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\n",
        "id: 42\r\nevent: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":42,\"result\":{\"isError\":true,\"content\":[{\"type\":\"text\",\"text\":\"secret response remains private\"}]}}\r\n\r\n"
    );
    let app = Router::new().route(
        "/mcp",
        any(|req: Request<Body>| async move {
            let raw = to_bytes(req.into_body(), 65536).await.unwrap();
            assert_eq!(raw.as_ref(), CALL.as_bytes());
            let chunks: Vec<_> = SSE
                .as_bytes()
                .chunks(2)
                .map(|part| Ok::<_, Infallible>(Bytes::copy_from_slice(part)))
                .collect();
            Response::builder()
                .status(200)
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(futures_util::stream::iter(chunks)))
                .unwrap()
        }),
    );
    let (url, task) = server(app).await;
    let input: Vec<_> = CALL
        .as_bytes()
        .chunks(1)
        .map(|part| Ok::<_, Infallible>(Bytes::copy_from_slice(part)))
        .collect();
    let call = Request::builder()
        .method(Method::POST)
        .uri("/svc/github/mcp")
        .header("content-type", "application/json")
        .body(Body::from_stream(futures_util::stream::iter(input)))
        .unwrap();
    let audit_root = TestJournalDir::new();
    let gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES)
        .unwrap()
        .with_audit_telemetry(GatewayTelemetry::default());
    let response = gateway
        .handle(service(), url, &principal("alice", "client", 60), call)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    let received = to_bytes(response.into_body(), 65536).await.unwrap();
    assert_eq!(received.as_ref(), SSE.as_bytes());
    task.abort();
}

#[tokio::test]
async fn dropped_stream_ends_processing_as_durable_interruption() {
    const CALL: &str = r#"{"jsonrpc":"2.0","id":61,"method":"tools/call","params":{"name":"browser_open","arguments":{}}}"#;
    let app = Router::new().route(
        "/mcp",
        any(|req: Request<Body>| async move {
            let _ = to_bytes(req.into_body(), 65536).await.unwrap();
            Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(futures_util::stream::pending::<
                    Result<Bytes, Infallible>,
                >()))
                .unwrap()
        }),
    );
    let (url, task) = server(app).await;
    let audit_root = TestJournalDir::new();
    let gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES).unwrap();
    let response = gateway
        .handle(
            service(),
            url,
            &principal("alice", "client", 60),
            request(Method::POST, None, CALL),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let pending = gateway.audit_recent(None, 1).await.unwrap();
    assert_eq!(pending["records"][0]["phase"], "processing");
    assert_eq!(pending["records"][0]["tool"], "browser_open");
    drop(response);
    let interrupted = gateway.audit_recent(None, 1).await.unwrap();
    assert_eq!(interrupted["records"][0]["phase"], "interrupted");
    assert_eq!(interrupted["records"][0]["mcp_outcome"], "interrupted");
    assert_eq!(
        interrupted["records"][0]["http_status"],
        serde_json::Value::Null
    );
    assert_eq!(interrupted["total_calls"], 1);
    assert!(!interrupted.to_string().contains("alice"));
    drop(gateway);
    task.abort();
}

#[tokio::test]
async fn upstream_connection_failure_is_recorded_as_http_error_not_interrupted() {
    const CALL: &str = r#"{"jsonrpc":"2.0","id":65,"method":"tools/call","params":{"name":"browser_open","arguments":{}}}"#;
    let (url, server_task) = server(Router::new()).await;
    server_task.abort();
    let _ = server_task.await;
    let audit_root = TestJournalDir::new();
    let gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES).unwrap();
    let response = gateway
        .handle(
            service(),
            url,
            &principal("alice", "client", 60),
            request(Method::POST, None, CALL),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    // A failed TCP connection never consumes the request JSON; the raw
    // transport failure is still audited, but no tool name is invented.
    let recent = gateway.audit_recent(None, 1).await.unwrap();
    assert_eq!(recent["records"].as_array().unwrap().len(), 0);
    assert_eq!(recent["total_calls"], 0);
    let raw = gateway.audit_page(0, 65536).await.unwrap();
    assert_eq!(raw["records"][1]["http_status"], 502);
    drop(gateway);
}

#[tokio::test]
async fn owned_gateway_journal_retains_tool_outcome_with_no_panel_api() {
    const CALL: &str = r#"{"jsonrpc":"2.0","id":"42","method":"tools/call","params":{"name":"list_actions","arguments":{"sensitive":"never store"}}}"#;
    const RESULT: &str = r#"{"jsonrpc":"2.0","id":"42","result":{"isError":true,"content":[{"type":"text","text":"secret output"}]}}"#;
    let root = std::env::temp_dir().join(format!(
        "briareus-gateway-journal-fixture-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let app = Router::new().route(
        "/mcp",
        any(|req: Request<Body>| async move {
            let request = to_bytes(req.into_body(), 65536).await.unwrap();
            assert_eq!(request.as_ref(), CALL.as_bytes());
            Response::builder()
                .header("content-type", "application/json")
                .body(Body::from(RESULT))
                .unwrap()
        }),
    );
    let (url, task) = server(app).await;
    let gateway = McpGateway::new(&root, 65536).unwrap();
    let call = Request::builder()
        .method(Method::POST)
        .uri("/svc/github/mcp")
        .header("content-type", "application/json")
        .body(Body::from(CALL))
        .unwrap();
    let response = gateway
        .handle(service(), url, &principal("alice", "client", 60), call)
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(to_bytes(response.into_body(), 65536).await.unwrap(), RESULT);
    // The test has no Control Panel process. Admission, tool name and
    // completion are all synchronized before the final response is observed.
    let records = std::fs::read_to_string(root.join("events.ndjson")).unwrap();
    let records: Vec<serde_json::Value> = records
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["subject"], "alice");
    assert_eq!(records[0]["service"], "github");
    assert_eq!(records[1]["event"], "identified");
    assert_eq!(records[1]["tool"], "list_actions");
    assert_eq!(records[2]["mcp_outcome"], "tool_error");
    assert_eq!(records[2]["tool"], "list_actions");
    let encoded = serde_json::to_string(&records).unwrap();
    assert!(!encoded.contains("never store"));
    assert!(!encoded.contains("secret output"));
    drop(gateway);
    task.abort();
    std::fs::remove_dir_all(&root).unwrap();
}

#[tokio::test]
async fn large_native_tool_results_reach_client_and_audit_with_exact_outcomes() {
    let dir = TestJournalDir::new();
    let app = Router::new().route("/mcp", any(|request: Request<Body>| async move {
        let bytes = to_bytes(request.into_body(), 65536).await.unwrap();
        let rpc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let tool = rpc["params"]["name"].as_str().unwrap();
        let result = if tool == "coolify_list_applications" {
            let apps = vec![serde_json::json!({"name":"fixture","status":"running","details":"x".repeat(900)}); 80];
            serde_json::json!({"content":[{"type":"text","text":serde_json::to_string(&apps).unwrap()}],
                "structuredContent":{"result":apps},"isError":false})
        } else {
            assert_eq!(tool, "get_mobile_screenshot");
            serde_json::json!({"content":[{"type":"image","data":"A".repeat(2*1024*1024),
                "mimeType":"image/png"}],"isError":false})
        };
        let body = serde_json::json!({"jsonrpc":"2.0","id":rpc["id"],"result":result}).to_string();
        Response::builder().header("content-type","application/json")
            .body(Body::from(body)).unwrap()
    }));
    let (backend, task) = server(app).await;
    let gateway = McpGateway::new(dir.path(), journal::MAX_BYTES).unwrap();
    for (number, name) in ["coolify_list_applications", "get_mobile_screenshot"]
        .iter()
        .enumerate()
    {
        let call = serde_json::json!({"jsonrpc":"2.0","id":number + 1,
            "method":"tools/call","params":{"name":name,"arguments":{}}})
        .to_string();
        let request = Request::builder()
            .method(Method::POST)
            .uri("/svc/github/mcp")
            .header("content-type", "application/json")
            .body(Body::from(call))
            .unwrap();
        let response = gateway
            .handle(
                service(),
                backend.clone(),
                &principal("alice", "fixture-client", 60),
                request,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        assert!(body.len() > 100_000);
        let rpc: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rpc["result"]["isError"], false);
    }
    let recent = gateway.audit_recent(None, 2).await.unwrap();
    assert_eq!(recent["total_calls"], 2);
    assert_eq!(recent["records"][0]["tool"], "get_mobile_screenshot");
    assert_eq!(recent["records"][0]["mcp_outcome"], "succeeded");
    assert_eq!(recent["records"][1]["tool"], "coolify_list_applications");
    assert_eq!(recent["records"][1]["mcp_outcome"], "succeeded");
    let raw = std::fs::read_to_string(dir.path().join("events.ndjson")).unwrap();
    assert!(raw.len() < 4096, "audit must not retain output bytes");
    drop(gateway);
    task.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn full_gateway_audit_refuses_dispatch_before_native_call() {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let root = std::env::temp_dir().join(format!(
        "briareus-gateway-full-journal-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("events.ndjson");
    let mut output = std::fs::File::create(&file).unwrap();
    let mut payload = serde_json::to_string(&serde_json::json!({"fixture": "a".repeat(200)}))
        .unwrap()
        .into_bytes();
    payload.push(b'\n');
    let mut len = 0usize;
    while len + payload.len() <= 65536 - 250 {
        output.write_all(&payload).unwrap();
        len += payload.len();
    }
    output.sync_all().unwrap();
    drop(output);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let app = Router::new().route(
        "/mcp",
        any(move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                StatusCode::OK
            }
        }),
    );
    let (url, task) = server(app).await;
    let gateway = McpGateway::new(&root, 65536).unwrap();
    let response = gateway
        .handle(
            service(),
            url,
            &principal("alice", "client", 60),
            request(Method::POST, None, "{}"),
        )
        .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        response.extensions().get::<ProxyFailure>(),
        Some(&ProxyFailure::McpAuditUnavailable)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    task.abort();
    drop(gateway);
    std::fs::remove_dir_all(&root).unwrap();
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
        any(move |req: Request<Body>| {
            let sessions = sessions.clone();
            async move {
                let method = req.method().clone();
                let session = req
                    .headers()
                    .get(SESSION_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                for untrusted in ["authorization", "cookie", "origin", "x-forwarded-user"] {
                    assert!(!req.headers().contains_key(untrusted), "{untrusted}");
                }
                assert!(req.headers().get("host").is_some());
                if method == Method::DELETE {
                    let Some(session) = session else {
                        return StatusCode::NOT_FOUND.into_response();
                    };
                    if sessions.active.lock().unwrap().remove(&session) {
                        return StatusCode::OK.into_response();
                    }
                    return StatusCode::NOT_FOUND.into_response();
                }
                assert_eq!(method, Method::POST);
                let raw = to_bytes(req.into_body(), 65536).await.unwrap();
                let input: serde_json::Value = serde_json::from_slice(&raw).unwrap();
                let method = input["method"].as_str().unwrap_or("");
                if method == "initialize" {
                    assert!(session.is_none());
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
                    return Response::builder()
                        .status(200)
                        .header("content-type", "application/json")
                        .header(SESSION_HEADER, handle)
                        .body(Body::from(reply.to_string()))
                        .unwrap();
                }
                if !session.is_some_and(|s| sessions.active.lock().unwrap().contains(&s)) {
                    return StatusCode::NOT_FOUND.into_response();
                }
                if method == "notifications/initialized" {
                    return StatusCode::ACCEPTED.into_response();
                }
                let result = match method {
                    "tools/list" => serde_json::json!({"tools":[
                        {"name":"identify_fixture", "inputSchema":{"type":"object","properties":{}}},
                        {"name":"add_numbers", "inputSchema":{"type":"object","properties":{
                            "left":{"type":"integer"}, "right":{"type":"integer"}},
                            "required":["left","right"]}}
                    ]}),
                    "tools/call" => match input["params"]["name"].as_str() {
                        Some("identify_fixture") => serde_json::json!({
                            "content":[{"type":"text","text":name}],"isError":false
                        }),
                        Some("add_numbers") => {
                            let left = input["params"]["arguments"]["left"].as_i64().unwrap();
                            let right = input["params"]["arguments"]["right"].as_i64().unwrap();
                            serde_json::json!({"content":[{"type":"text","text":(left+right).to_string()}],"structuredContent":{"result":left+right},"isError":false})
                        }
                        _ => panic!("unsupported synthetic tool"),
                    },
                    "resources/list" => serde_json::json!({
                        "resources":[{"uri":"fixture://marker", "name":"Fixture marker"}]
                    }),
                    "resources/read" => serde_json::json!({
                        "contents":[{"uri":input["params"]["uri"],
                            "mimeType":"text/plain","text":format!("Resource from {name}")}]
                    }),
                    "prompts/list" => serde_json::json!({
                        "prompts":[{"name":"fixture_prompt", "description":"Synthetic provider prompt"}]
                    }),
                    "prompts/get" => serde_json::json!({
                        "description":format!("Prompt from {name}"),
                        "messages":[{"role":"user","content":{"type":"text","text":name}}]
                    }),
                    other => panic!("unexpected MCP wire method: {other}"),
                };
                Json(serde_json::json!({
                    "jsonrpc":"2.0", "id":input["id"], "result":result
                }))
                .into_response()
            }
        }),
    )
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

#[tokio::test]
async fn transparent_tools_resources_prompts_and_sessions_match_direct_hands() {
    let first = server(wire_provider("GitHub Synthetic")).await;
    let second = server(wire_provider("SigNoz Synthetic")).await;
    let audit_root = TestJournalDir::new();
    let gateway = McpGateway::new(audit_root.path(), journal::MAX_BYTES).unwrap();
    let owner = principal("fixture-user", "fixture-client", 120);
    let direct = reqwest::Client::builder().no_proxy().build().unwrap();
    let targets = [
        ("github", "svc", &first.0),
        ("signoz", "observability", &second.0),
    ];
    for (name, category, url) in targets {
        let identity = ServiceIdentity::new(name, "Synthetic Hand", category).unwrap();
        for protocol in ["2025-03-26", "2025-11-25"] {
            let init = serde_json::json!({
                "jsonrpc":"2.0", "id":1,"method":"initialize",
                "params":{"protocolVersion":protocol,"capabilities":{},
                    "clientInfo":{"name":"gateway-relay-contract","version":"1"}}
            });
            let direct_init = direct
                .post(url)
                .header("accept", "application/json, text/event-stream")
                .json(&init)
                .send()
                .await
                .unwrap();
            let direct_session = direct_init.headers()[SESSION_HEADER]
                .to_str()
                .unwrap()
                .to_string();
            let direct_result: serde_json::Value = direct_init.json().await.unwrap();
            let relayed_init = gateway
                .handle(
                    identity.clone(),
                    url.clone(),
                    &owner,
                    relay_mcp_request(Method::POST, protocol, None, init),
                )
                .await;
            assert_eq!(relayed_init.status(), StatusCode::OK);
            let relayed_session = relayed_init.headers()[SESSION_HEADER]
                .to_str()
                .unwrap()
                .to_string();
            let relay_json: serde_json::Value =
                serde_json::from_slice(&to_bytes(relayed_init.into_body(), 65536).await.unwrap())
                    .unwrap();
            assert_eq!(
                relay_json, direct_result,
                "provider={name}, protocol={protocol}"
            );
            assert_eq!(relay_json["result"]["protocolVersion"], protocol);
            let initialized =
                serde_json::json!({"jsonrpc":"2.0","method":"notifications/initialized"});
            let direct_ready = direct
                .post(url)
                .header(SESSION_HEADER, &direct_session)
                .json(&initialized)
                .send()
                .await
                .unwrap();
            let relayed_ready = gateway
                .handle(
                    identity.clone(),
                    url.clone(),
                    &owner,
                    relay_mcp_request(Method::POST, protocol, Some(&relayed_session), initialized),
                )
                .await;
            assert_eq!(
                relayed_ready.status().as_u16(),
                direct_ready.status().as_u16()
            );
            for (id, method, params) in [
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
                (103, "resources/list", serde_json::json!({})),
                (
                    104,
                    "resources/read",
                    serde_json::json!({"uri":"fixture://marker"}),
                ),
                (105, "prompts/list", serde_json::json!({})),
                (
                    106,
                    "prompts/get",
                    serde_json::json!({"name":"fixture_prompt","arguments":{}}),
                ),
            ] {
                let message =
                    serde_json::json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
                let expected = direct
                    .post(url)
                    .header(SESSION_HEADER, &direct_session)
                    .header("mcp-protocol-version", protocol)
                    .json(&message)
                    .send()
                    .await
                    .unwrap();
                let expected_status = expected.status();
                let expected_value: serde_json::Value = expected.json().await.unwrap();
                let actual = gateway
                    .handle(
                        identity.clone(),
                        url.clone(),
                        &owner,
                        relay_mcp_request(Method::POST, protocol, Some(&relayed_session), message),
                    )
                    .await;
                assert_eq!(
                    actual.status().as_u16(),
                    expected_status.as_u16(),
                    "{name} {protocol} {method}"
                );
                let value: serde_json::Value =
                    serde_json::from_slice(&to_bytes(actual.into_body(), 65536).await.unwrap())
                        .unwrap();
                assert_eq!(value, expected_value, "{name} {protocol} {method}");
            }
            let direct_deleted = direct
                .delete(url)
                .header(SESSION_HEADER, &direct_session)
                .send()
                .await
                .unwrap();
            let relayed_deleted = gateway
                .handle(
                    identity.clone(),
                    url.clone(),
                    &owner,
                    relay_mcp_request(
                        Method::DELETE,
                        protocol,
                        Some(&relayed_session),
                        serde_json::json!({}),
                    ),
                )
                .await;
            assert_eq!(
                relayed_deleted.status().as_u16(),
                direct_deleted.status().as_u16()
            );
            let post_delete = gateway.handle(identity.clone(),url.clone(),&owner,
                relay_mcp_request(Method::POST,protocol,Some(&relayed_session),
                    serde_json::json!({"jsonrpc":"2.0","id":750,"method":"tools/list","params":{}}))
            ).await;
            assert_eq!(
                post_delete.status(),
                StatusCode::NOT_FOUND,
                "closed sessions are not replayed"
            );
        }
    }
    first.1.abort();
    second.1.abort();
}

#[test]
fn gateway_mcp_host_origin_contract_does_not_trust_external_headers() {
    use crate::{
        config::{IdentityConfig, VerificationStrategy},
        domain::PublicOrigin,
        presentation::auth::GatewayAuth,
    };
    use briareus_oidc_verifier_rs::{OidcSettings, RolesFormat};
    let identity = IdentityConfig {
        settings: OidcSettings {
            issuer: "http://127.0.0.1:12345".into(),
            audience: "synthetic-project".into(),
            required_role: "fixture-node".into(),
            roles_claim_path: vec!["roles".into()],
            roles_format: RolesFormat::List,
            roles_organization_id: String::new(),
            algorithms: vec!["RS256".into()],
        },
        origin: PublicOrigin::parse("https://briareus.example").unwrap(),
        strategy: VerificationStrategy::Jwt,
    };
    let auth = GatewayAuth::new(Some(identity)).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("host", "briareus.example".parse().unwrap());
    assert_eq!(auth.validate_mcp_headers(&headers), Ok(()));
    headers.insert("origin", "https://briareus.example".parse().unwrap());
    assert_eq!(auth.validate_mcp_headers(&headers), Ok(()));
    headers.insert("host", "untrusted.example".parse().unwrap());
    assert_eq!(
        auth.validate_mcp_headers(&headers),
        Err(StatusCode::MISDIRECTED_REQUEST)
    );
    headers.insert("host", "briareus.example".parse().unwrap());
    headers.insert("origin", "https://untrusted.example".parse().unwrap());
    assert_eq!(
        auth.validate_mcp_headers(&headers),
        Err(StatusCode::FORBIDDEN)
    );
    headers.insert("origin", "https://briareus.example".parse().unwrap());
    headers.append("origin", "https://briareus.example".parse().unwrap());
    assert_eq!(
        auth.validate_mcp_headers(&headers),
        Err(StatusCode::FORBIDDEN)
    );
}

async fn open_wire_session(
    gateway: &McpGateway,
    identity: &ServiceIdentity,
    backend: &str,
    owner: &VerifiedPrincipal,
    id: usize,
) -> String {
    let reply = gateway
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
        .await;
    assert_eq!(reply.status(), StatusCode::OK, "initialize {id}");
    let session = reply.headers()[SESSION_HEADER]
        .to_str()
        .unwrap()
        .to_string();
    let _ = to_bytes(reply.into_body(), 65536).await.unwrap();
    session
}

#[tokio::test]
async fn concurrent_wire_sessions_keep_all_48_tool_calls_isolated_and_revocable() {
    let (url, task) = server(wire_provider("GitHub Synthetic")).await;
    let journal = TestJournalDir::new();
    let gateway = McpGateway::new(journal.path(), journal::MAX_BYTES).unwrap();
    let identity = service();
    let owner = principal("fixture-user", "fixture-client", 240);
    let open = futures_util::future::join_all(
        (0..6).map(|id| open_wire_session(&gateway, &identity, &url, &owner, id)),
    )
    .await;
    assert_eq!(open.len(), 6);
    let unique: std::collections::HashSet<_> = open.iter().collect();
    assert_eq!(unique.len(), 6, "six independent sessions must never alias");

    let calls = (0..6)
        .flat_map(|index| (0..8).map(move |item| (index, item)))
        .map(|(index, item)| {
            let identity = identity.clone();
            let backend = url.clone();
            let owner = owner.clone();
            let session = open[index].clone();
            let gateway = &gateway;
            async move {
                let request_id = index * 100 + item + 2;
                let left = index * 1000 + item;
                let response = gateway
                    .handle(
                        identity,
                        backend,
                        &owner,
                        relay_mcp_request(
                            Method::POST,
                            "2025-03-26",
                            Some(&session),
                            serde_json::json!({
                                "jsonrpc":"2.0","id":request_id,"method":"tools/call",
                                "params":{"name":"add_numbers", "arguments":{"left":left,"right":9}}
                            }),
                        ),
                    )
                    .await;
                assert_eq!(
                    response.status(),
                    StatusCode::OK,
                    "client {index}, call {item}"
                );
                let body: serde_json::Value =
                    serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap())
                        .unwrap();
                (index, item, request_id, left + 9, body)
            }
        });
    let results = tokio::time::timeout(
        Duration::from_secs(30),
        futures_util::future::join_all(calls),
    )
    .await
    .expect("48 interleaved calls must finish with bounded concurrent sessions");
    assert_eq!(results.len(), 48);
    for (index, item, request_id, expected, body) in results {
        assert_eq!(body["id"], request_id, "client {index}, call {item}");
        assert_eq!(body["result"]["structuredContent"]["result"], expected);
        assert_eq!(body["result"]["isError"], false);
    }

    let first = gateway
        .handle(
            identity.clone(),
            url.clone(),
            &owner,
            relay_mcp_request(
                Method::DELETE,
                "2025-03-26",
                Some(&open[0]),
                serde_json::json!({}),
            ),
        )
        .await;
    assert_eq!(first.status(), StatusCode::OK);
    for (index, session) in open.iter().enumerate() {
        let response = gateway
            .handle(
                identity.clone(),
                url.clone(),
                &owner,
                relay_mcp_request(
                    Method::POST,
                    "2025-03-26",
                    Some(session),
                    serde_json::json!({"jsonrpc":"2.0","id":500+index,
                        "method":"tools/list","params":{}}),
                ),
            )
            .await;
        assert_eq!(
            response.status(),
            if index == 0 {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            },
            "closing client 0 must not change session {index}"
        );
    }

    let renewed = principal("fixture-user", "fixture-client", 300);
    let changed = principal("other-user", "fixture-client", 300);
    let changed_client = principal("fixture-user", "another-client", 300);
    for stranger in [&changed, &changed_client] {
        for method in [Method::POST, Method::GET, Method::DELETE] {
            let response = gateway
                .handle(
                    identity.clone(),
                    url.clone(),
                    stranger,
                    relay_mcp_request(
                        method.clone(),
                        "2025-03-26",
                        Some(&open[1]),
                        serde_json::json!({"jsonrpc":"2.0","id":600,
                            "method":"tools/list","params":{}}),
                    ),
                )
                .await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "foreign {method}");
        }
    }
    let accepted = gateway
        .handle(
            identity.clone(),
            url.clone(),
            &renewed,
            relay_mcp_request(
                Method::POST,
                "2025-03-26",
                Some(&open[1]),
                serde_json::json!({"jsonrpc":"2.0","id":700,"method":"tools/list","params":{}}),
            ),
        )
        .await;
    assert_eq!(
        accepted.status(),
        StatusCode::OK,
        "bearer rotation does not change session owner"
    );
    let mut duplicate = relay_mcp_request(
        Method::POST,
        "2025-03-26",
        Some(&open[1]),
        serde_json::json!({"jsonrpc":"2.0","id":701,"method":"tools/list","params":{}}),
    );
    duplicate
        .headers_mut()
        .append(SESSION_HEADER, open[1].parse().unwrap());
    assert_eq!(
        gateway
            .handle(identity, url, &owner, duplicate)
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    task.abort();
}

#[tokio::test]
async fn each_hand_enforces_128_sessions_then_delete_recovers_capacity() {
    let (first_url, first_task) = server(wire_provider("GitHub Synthetic")).await;
    let (second_url, second_task) = server(wire_provider("SigNoz Synthetic")).await;
    let journal = TestJournalDir::new();
    let gateway = McpGateway::new(journal.path(), journal::MAX_BYTES).unwrap();
    let first = service();
    let second = ServiceIdentity::new("signoz", "Fixture Hand", "observability").unwrap();
    let owner = principal("fixture-user", "fixture-client", 240);
    let mut sessions = Vec::new();
    for batch in 0..16 {
        let opened = futures_util::future::join_all(
            (0..8).map(|i| open_wire_session(&gateway, &first, &first_url, &owner, batch * 8 + i)),
        )
        .await;
        sessions.extend(opened);
    }
    let unique: std::collections::HashSet<_> = sessions.iter().collect();
    assert_eq!(unique.len(), 128);
    let full = gateway
        .handle(
            first.clone(),
            first_url.clone(),
            &owner,
            relay_mcp_request(
                Method::POST,
                "2025-03-26",
                None,
                serde_json::json!({"jsonrpc":"2.0","id":129,"method":"initialize","params":{}}),
            ),
        )
        .await;
    assert_eq!(
        full.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "129th session must be rejected"
    );
    let other = open_wire_session(&gateway, &second, &second_url, &owner, 140).await;
    assert_eq!(
        gateway
            .handle(
                second,
                second_url,
                &owner,
                relay_mcp_request(
                    Method::DELETE,
                    "2025-03-26",
                    Some(&other),
                    serde_json::json!({})
                )
            )
            .await
            .status(),
        StatusCode::OK
    );
    let removed = sessions.pop().unwrap();
    assert_eq!(
        gateway
            .handle(
                first.clone(),
                first_url.clone(),
                &owner,
                relay_mcp_request(
                    Method::DELETE,
                    "2025-03-26",
                    Some(&removed),
                    serde_json::json!({})
                )
            )
            .await
            .status(),
        StatusCode::OK
    );
    let reused = open_wire_session(&gateway, &first, &first_url, &owner, 141).await;
    sessions.push(reused);
    for batch in sessions.chunks(8) {
        let results = futures_util::future::join_all(batch.iter().map(|session| {
            gateway.handle(
                first.clone(),
                first_url.clone(),
                &owner,
                relay_mcp_request(
                    Method::DELETE,
                    "2025-03-26",
                    Some(session),
                    serde_json::json!({}),
                ),
            )
        }))
        .await;
        assert!(
            results
                .into_iter()
                .all(|result| result.status() == StatusCode::OK)
        );
    }
    first_task.abort();
    second_task.abort();
}

#[derive(Default)]
struct FaultedWire {
    init_attempts: AtomicUsize,
    business_posts: AtomicUsize,
    committed_effects: AtomicUsize,
}
fn faulted_wire_provider(state: Arc<FaultedWire>) -> Router {
    Router::new().route(
        "/mcp",
        any(move |req: Request<Body>| {
            let state = state.clone();
            async move {
                let session = req
                    .headers()
                    .get(SESSION_HEADER)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                let body = to_bytes(req.into_body(), 65536).await.unwrap();
                let call: serde_json::Value = serde_json::from_slice(&body).unwrap();
                if call["method"] == "initialize" {
                    let count = state.init_attempts.fetch_add(1, Ordering::SeqCst);
                    if count == 0 {
                        return Response::builder()
                            .status(200)
                            .header("content-type", "text/event-stream")
                            .body(Body::empty())
                            .unwrap();
                    }
                    return Response::builder()
                        .status(200)
                        .header("content-type", "application/json")
                        .header(SESSION_HEADER, format!("fault-session-{count}"))
                        .body(Body::from(
                            serde_json::json!({
                                "jsonrpc":"2.0", "id":call["id"],"result":{
                                    "protocolVersion":"2025-03-26","capabilities":{},
                                    "serverInfo":{"name":"Fault Wire","version":"1"}
                                }
                            })
                            .to_string(),
                        ))
                        .unwrap();
                }
                assert!(
                    session.is_some(),
                    "business call requires explicit active session"
                );
                if call["method"] == "tools/call" {
                    let posts = state.business_posts.fetch_add(1, Ordering::SeqCst);
                    if posts == 0 {
                        state.committed_effects.fetch_add(1, Ordering::SeqCst);
                        return StatusCode::NOT_FOUND.into_response();
                    }
                    return Json(serde_json::json!({"jsonrpc":"2.0","id":call["id"],
                    "result":{"structuredContent":{"result":19},"isError":false}}))
                    .into_response();
                }
                StatusCode::ACCEPTED.into_response()
            }
        }),
    )
}

#[tokio::test]
async fn interrupted_initialize_and_ambiguous_committed_404_never_replay() {
    let fault = Arc::new(FaultedWire::default());
    let (url, task) = server(faulted_wire_provider(fault.clone())).await;
    let journal = TestJournalDir::new();
    let gateway = McpGateway::new(journal.path(), journal::MAX_BYTES).unwrap();
    let identity = service();
    let owner = principal("fixture", "client", 120);
    let initial = gateway
        .handle(
            identity.clone(),
            url.clone(),
            &owner,
            relay_mcp_request(
                Method::POST,
                "2025-03-26",
                None,
                serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
            ),
        )
        .await;
    assert_eq!(initial.status(), StatusCode::OK);
    assert!(!initial.headers().contains_key(SESSION_HEADER));
    assert!(
        to_bytes(initial.into_body(), 65536)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(fault.init_attempts.load(Ordering::SeqCst), 1);
    let session = open_wire_session(&gateway, &identity, &url, &owner, 2).await;
    assert_eq!(
        fault.init_attempts.load(Ordering::SeqCst),
        2,
        "Gateway never auto-retries initialization"
    );
    let call = |id| {
        serde_json::json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
        "params":{"name":"add_numbers","arguments":{"left":id,"right":9}}})
    };
    let first = gateway
        .handle(
            identity.clone(),
            url.clone(),
            &owner,
            relay_mcp_request(Method::POST, "2025-03-26", Some(&session), call(3)),
        )
        .await;
    assert_eq!(first.status(), StatusCode::NOT_FOUND);
    assert_eq!(fault.business_posts.load(Ordering::SeqCst), 1);
    assert_eq!(fault.committed_effects.load(Ordering::SeqCst), 1);
    assert_eq!(
        gateway
            .handle(
                identity.clone(),
                url.clone(),
                &owner,
                relay_mcp_request(Method::POST, "2025-03-26", Some(&session), call(4))
            )
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fault.business_posts.load(Ordering::SeqCst),
        1,
        "dispatched POST must never be replayed"
    );
    let restarted = open_wire_session(&gateway, &identity, &url, &owner, 5).await;
    assert_eq!(fault.init_attempts.load(Ordering::SeqCst), 3);
    let successful = gateway
        .handle(
            identity,
            url,
            &owner,
            relay_mcp_request(Method::POST, "2025-03-26", Some(&restarted), call(6)),
        )
        .await;
    assert_eq!(successful.status(), StatusCode::OK);
    assert_eq!(fault.business_posts.load(Ordering::SeqCst), 2);
    task.abort();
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
    for value in [
        "Basic token",
        "Bearer ",
        "Bearer token-a,token-b",
        "Bearer token a",
    ] {
        headers.insert("authorization", value.parse().unwrap());
        assert_eq!(bearer_token(&headers), None, "malformed bearer {value:?}");
    }
}
