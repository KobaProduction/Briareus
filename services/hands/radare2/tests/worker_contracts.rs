use briareus_radare2::backend::{Backend, EngineConfig, Failure, OPEN_FILE_REQUIRED};
use rmcp::model::{CallToolRequestParams, CallToolResult};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};
use uuid::Uuid;
struct Fixture {
    root: PathBuf,
    backend: Backend,
}
impl Fixture {
    fn new(mode: &str, checkpoint: bool) -> Self {
        let root = std::env::temp_dir().join(format!("briareus-radare2-{}", Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("mode"), mode).unwrap();
        let path = option_env!("CARGO_BIN_EXE_radare2-fixture")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                std::env::current_exe()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join(format!("radare2-fixture{}", std::env::consts::EXE_SUFFIX))
            });
        let backend = Backend::new(EngineConfig::fixture(
            path,
            root.clone(),
            checkpoint.then(|| root.clone()),
            Duration::from_secs(2),
        ));
        Self { root, backend }
    }
    fn count(&self, name: &str) -> usize {
        fs::read_to_string(self.root.join("calls"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.ends_with(&format!(":tools/call:{name}")))
            .count()
    }
    fn generation(&self) -> u64 {
        fs::read_to_string(self.root.join("started"))
            .unwrap()
            .parse()
            .unwrap()
    }
    async fn call(&self, name: &str, arguments: Value) -> Result<CallToolResult, Failure> {
        self.backend
            .call(
                CallToolRequestParams::new(name.to_owned())
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
            .await
    }
    async fn close(self) {
        self.backend.close().await;
        fs::remove_dir_all(&self.root).unwrap();
    }
}
fn text(r: &CallToolResult) -> &str {
    r.content[0].as_text().unwrap().text.as_str()
}

#[tokio::test]
async fn catalog_and_completed_rejections_preserve_worker() {
    let f = Fixture::new("", true);
    let tools = f.backend.tools().await.unwrap();
    assert_eq!(tools.len(), 10);
    assert_eq!(tools[0].title.as_deref(), Some("Open File"));
    assert_eq!(f.generation(), 1);
    let e = f.call("list_files", json!({})).await.unwrap_err();
    assert!(e.caller_rejected("list_files"));
    assert_eq!(text(&e.into_result("list_files")), OPEN_FILE_REQUIRED);
    f.call("open_file", json!({"file_path":"fixture"}))
        .await
        .unwrap();
    let e = f.call("failure", json!({})).await.unwrap_err();
    assert!(matches!(e, Failure::Protocol { code: -32602, .. }));
    assert!(
        f.call("set_comment", json!({}))
            .await
            .unwrap()
            .is_error
            .unwrap()
    );
    assert_eq!(
        text(&f.call("show_info", json!({})).await.unwrap()),
        "1:true:"
    );
    assert!(matches!(
        f.call("unlisted", json!({})).await,
        Err(Failure::UnknownTool)
    ));
    assert_eq!(f.generation(), 1);
    assert_eq!(f.count("unlisted"), 0);
    f.close().await;
}
#[tokio::test]
async fn verified_handoff_reaps_and_restores_selection_once() {
    let f = Fixture::new("handoff", true);
    assert_eq!(
        text(
            &f.call("use_decompiler", json!({"name":"ghidra"}))
                .await
                .unwrap()
        ),
        "ok"
    );
    assert_eq!(
        text(
            &f.call("open_file", json!({"file_path":"fixture"}))
                .await
                .unwrap()
        ),
        "File opened successfully."
    );
    assert_eq!(f.generation(), 2);
    assert_eq!(f.count("open_file"), 2);
    assert_eq!(f.count("use_decompiler"), 2);
    assert_eq!(
        text(&f.call("show_info", json!({})).await.unwrap()),
        "2:true:ghidra"
    );
    f.close().await;
}
#[tokio::test]
async fn no_replay_for_unverified_or_non_open_failure() {
    for (mode, checkpoint, name, count) in [
        ("wrong_handoff", true, "open_file", 1),
        ("mutation_handoff", true, "set_comment", 1),
        ("handoff", false, "open_file", 1),
        ("repeat_handoff", true, "open_file", 2),
    ] {
        let f = Fixture::new(mode, checkpoint);
        assert!(f.call(name, json!({})).await.is_err());
        assert_eq!(f.count(name), count);
        f.close().await;
    }
}
#[tokio::test]
async fn transport_timeout_corruption_and_response_bound_never_replay() {
    for tool in ["hang", "malformed", "wrong_id", "large"] {
        let f = Fixture::new("", true);
        assert!(matches!(
            f.call(tool, json!({})).await,
            Err(Failure::Unavailable)
        ));
        assert_eq!(f.count(tool), 1);
        assert_eq!(
            text(&f.call("show_info", json!({})).await.unwrap()),
            "2:false:"
        );
        assert_eq!(f.count(tool), 1);
        f.close().await;
    }
}
#[tokio::test]
async fn cancelled_dispatched_request_cannot_reuse_tainted_worker() {
    let f = Fixture::new("", true);
    f.backend.tools().await.unwrap();
    let backend = f.backend.clone();
    let task = tokio::spawn(async move { backend.call(CallToolRequestParams::new("hang")).await });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while f.count("hang") == 0 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(
        text(&f.call("show_info", json!({})).await.unwrap()),
        "2:false:"
    );
    assert_eq!(f.count("hang"), 1);
    f.close().await;
}
#[tokio::test]
async fn concurrent_calls_share_one_serialized_native_context() {
    let f = Fixture::new("", true);
    let (a, b) = tokio::join!(
        f.call("open_file", json!({})),
        f.call("use_decompiler", json!({"name":"ghidra"}))
    );
    assert!(a.is_ok() && b.is_ok());
    assert_eq!(f.generation(), 1);
    assert_eq!(
        text(&f.call("show_info", json!({})).await.unwrap()),
        "1:true:ghidra"
    );
    f.close().await;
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
    let f = Fixture::new("", true);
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
            builder = builder.header("x-koba-proxy-origin", "analysis");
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
    assert_eq!(f.generation(), 1);
    f.close().await;
    panel.abort();
}
