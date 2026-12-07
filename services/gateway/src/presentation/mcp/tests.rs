use super::*;
use axum::{
    Router,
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
    let gateway = McpGateway::new().unwrap();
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
    let gateway = McpGateway::new().unwrap();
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
    let gateway = McpGateway::new().unwrap();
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
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    task.abort();
}

#[tokio::test]
async fn upstream_http_and_local_capacity_have_distinct_failure_categories() {
    let app = Router::new().route(
        "/mcp",
        any(|| async { (StatusCode::SERVICE_UNAVAILABLE, "fixture unavailable") }),
    );
    let (url, task) = server(app).await;
    let mut gateway = McpGateway::new().unwrap();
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
    let gateway = McpGateway::new().unwrap().with_skills_identity(key.clone());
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
