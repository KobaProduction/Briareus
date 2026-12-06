use briareus_radare2::backend::{Backend, EngineConfig, Failure, OPEN_FILE_REQUIRED};
use rmcp::model::{CallToolRequestParams, CallToolResult, Tool};
use serde_json::{Value, json};
use std::time::Duration;

const TOKEN: &str = "fixture-secret-with-at-least-32-bytes";
struct Fixture {
    backend: Backend,
    origin: String,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new() -> Self {
        use axum::{
            Json, Router,
            http::{HeaderMap, StatusCode},
            routing::{get, post},
        };
        fn allowed(headers: &HeaderMap) -> bool {
            headers.get("Authorization").and_then(|v| v.to_str().ok())
                == Some("Bearer fixture-secret-with-at-least-32-bytes")
        }
        let router = Router::new()
            .route("/v1/tools", get(|headers: HeaderMap| async move {
                assert!(allowed(&headers));
                let tools = ["open_file","list_files","use_decompiler","show_info","set_comment","failure","hang","malformed","wrong_id","large"];
                Json(json!({"Ok":tools.iter().map(|name| json!({"name":name,"inputSchema":{"type":"object","properties":{}}})).collect::<Vec<_>>()}))
            }))
            .route("/v1/call", post(|headers: HeaderMap, Json(request): Json<Value>| async move {
                assert!(allowed(&headers));
                if request["name"] == "list_files" {
                    (StatusCode::OK, Json(json!({"Err":{"kind":"protocol","code":-32611,"message":OPEN_FILE_REQUIRED}})))
                } else {
                    (StatusCode::OK, Json(json!({"Ok":{"content":[{"type":"text","text":"ok"}],"isError":false}})))
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let backend = Backend::new(EngineConfig::new(&origin, TOKEN).unwrap());
        Self {
            backend,
            origin,
            server,
        }
    }
}

#[tokio::test]
async fn remote_wire_catalog_and_error_are_preserved() {
    let f = Fixture::new().await;
    let tools: Vec<Tool> = f.backend.tools().await.unwrap();
    assert_eq!(tools.len(), 10);
    let response: CallToolResult = f
        .backend
        .call(CallToolRequestParams::new("open_file"))
        .await
        .unwrap();
    assert_eq!(response.content[0].as_text().unwrap().text, "ok");
    let e = f
        .backend
        .call(CallToolRequestParams::new("list_files"))
        .await
        .unwrap_err();
    assert!(matches!(e, Failure::Protocol { code: -32611, .. }));
    // Replacing the client does not own or shut down the remote server.
    let replacement = Backend::new(EngineConfig::new(&f.origin, TOKEN).unwrap());
    assert_eq!(replacement.tools().await.unwrap().len(), 10);
    f.server.abort();
}

#[test]
fn rejects_untrusted_origin_and_empty_token() {
    for origin in [
        "http://outside.example:8000",
        "http://radare2-engine:8000/else",
        "http://user@radare2-engine:8000",
        "http://radare2-engine:8000/?x=y",
    ] {
        assert!(EngineConfig::new(origin, TOKEN).is_err());
    }
    assert!(EngineConfig::new("http://radare2-engine:8000", "").is_err());
}

#[tokio::test]
async fn wire_error_and_proxy_audit_deduplication() {
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
        routing::post,
    };
    use briareus_hand_core::{
        AuditReporter, AuditReporterConfig, ServiceIdentity, Telemetry, TelemetryConfig,
    };
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_radare2::mcp::Radare2;
    use tower::ServiceExt;
    let f = Fixture::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let panel_url = format!("http://{}", listener.local_addr().unwrap());
    let panel = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/internal/events/batch",
                post(|| async { StatusCode::NO_CONTENT }),
            ),
        )
        .await
        .unwrap();
    });
    let audit = AuditReporter::start(
        &panel_url,
        "fixture-only",
        AuditReporterConfig {
            enabled: true,
            queue_capacity: 32,
        },
    )
    .unwrap();
    let telemetry = Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-radare2".into(),
        scope: "radare2".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap();
    let router = private_mcp_router(
        Radare2 {
            backend: f.backend.clone(),
            audit: audit.clone(),
            telemetry,
        },
        ServiceIdentity::new("radare2", "radare2", "analysis").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    async fn request(
        router: &Router,
        session: Option<&str>,
        body: Value,
        proxy: bool,
    ) -> (StatusCode, Option<String>, Value) {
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
        let response = router
            .clone()
            .oneshot(builder.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let session = response
            .headers()
            .get("Mcp-Session-Id")
            .map(|v| v.to_str().unwrap().to_owned());
        let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let data = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, session, data)
    }
    let (status,session,_)=request(&router,None,json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"fixture","version":"1"}}}),false).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = request(
        &router,
        session.as_deref(),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        false,
    )
    .await;
    assert!(status.is_success());
    let (status, _, catalog) = request(
        &router,
        session.as_deref(),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(catalog["result"]["tools"].as_array().unwrap().len(), 10);
    for (id, proxy) in [(3, false), (4, true)] {
        let (status,_,reply)=request(&router,session.as_deref(),json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"list_files","arguments":{}}}),proxy).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(reply["result"]["content"][0]["text"], OPEN_FILE_REQUIRED);
    }
    assert!(audit.flush(Duration::from_secs(3)).await);
    assert_eq!(
        audit.status().accepted_events,
        1,
        "only the direct call belongs to the backend audit"
    );
    f.server.abort();
    panel.abort();
}

#[tokio::test]
async fn ambiguous_call_is_not_replayed_or_redirected() {
    use axum::{
        Router,
        http::{StatusCode, header},
        routing::post,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let received = Arc::new(AtomicUsize::new(0));
    let redirect = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route(
            "/v1/call",
            post({
                let received = received.clone();
                move || async move {
                    received.fetch_add(1, Ordering::SeqCst);
                    (
                        StatusCode::TEMPORARY_REDIRECT,
                        [(header::LOCATION, "/redirected")],
                    )
                }
            }),
        )
        .route(
            "/redirected",
            post({
                let redirect = redirect.clone();
                move || async move {
                    redirect.fetch_add(1, Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let backend = Backend::new(EngineConfig::new(&origin, TOKEN).unwrap());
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
async fn oversized_engine_result_is_rejected_without_retry() {
    use axum::{Router, routing::post};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let count = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route(
        "/v1/call",
        post({
            let count = count.clone();
            move || async move {
                count.fetch_add(1, Ordering::SeqCst);
                "a".repeat(17 * 1024 * 1024)
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let backend = Backend::new(EngineConfig::new(&origin, TOKEN).unwrap());
    assert!(matches!(
        backend
            .call(CallToolRequestParams::new("set_comment"))
            .await,
        Err(Failure::OutcomeUnknown)
    ));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    server.abort();
}
