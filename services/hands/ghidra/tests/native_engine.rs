use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Query, State},
    routing::{get, post},
};
use briareus_ghidra::{
    dispatch::NativeRequest,
    engine::{Arguments, Engine, EngineError, NativeTool},
    projects::{Project, ProjectPool},
};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::{
    sync::{Mutex, Notify},
    task::JoinHandle,
};

#[derive(Default)]
struct Fixture {
    active: Mutex<Option<String>>,
    opened: AtomicUsize,
    called: AtomicUsize,
    schema_revision: AtomicUsize,
    started: Notify,
    release: Notify,
}

async fn fixture() -> (Arc<Fixture>, Engine, JoinHandle<()>) {
    let state = Arc::new(Fixture::default());
    let app = Router::new()
        .route("/mcp/schema", get(|State(state):State<Arc<Fixture>>| async move {
            let mut tools = vec![json!({
                "path":"/list_functions","method":"GET","category":"listing","description":"List functions",
                "params":[{"name":"program","type":"string","source":"query","required":false,"default":""}]
            })];
            if state.schema_revision.load(Ordering::SeqCst) != 0 {
                tools.push(json!({
                    "path":"/get_fixture_relation","method":"GET","category":"analysis",
                    "description":"Fixture relation",
                    "params":[{"name":"program","type":"string","source":"query","required":false,"default":""}]
                }));
            }
            Json(json!({"tools":tools}))
        }))
        .route("/list_projects", get(|| async {
            Json(json!([{"name":"alpha","path":"/projects/alpha.gpr","active":false},
                {"name":"beta","path":"/projects/beta.gpr","active":false}]))
        }))
        .route("/get_project_info", get(|State(state):State<Arc<Fixture>>| async move {
            let active = state.active.lock().await;
            Json(json!({"has_project":active.is_some(),"project_name":active.as_deref()}))
        }))
        .route("/open_project", post(|State(state):State<Arc<Fixture>>, Json(body):Json<Value>| async move {
            state.opened.fetch_add(1,Ordering::SeqCst);
            let name = match body["path"].as_str() {
                Some("/projects/alpha.gpr") => "alpha",
                Some("/projects/beta.gpr") => "beta",
                _ => return Json(json!({"error":"Unknown project path"}))
            };
            let mut active = state.active.lock().await;
            if active.is_some() {
                return Json(json!({"error":"Already open"}));
            }
            *active = Some(name.into());
            Json(json!({"success":true,"project":name}))
        }))
        .route("/close_project", post(|State(state):State<Arc<Fixture>>| async move {
            *state.active.lock().await = None;
            Json(json!({"success":true}))
        }))
        .route("/list_functions", get(|State(state):State<Arc<Fixture>>, Query(query):Query<BTreeMap<String,String>>| async move {
            state.called.fetch_add(1,Ordering::SeqCst);
            Json(json!({"project":state.active.lock().await.clone(),"program":query.get("program"),"functions":[]}))
        }))
        .route("/slow", get(|State(state):State<Arc<Fixture>>| async move {
            state.called.fetch_add(1,Ordering::SeqCst);
            state.started.notify_one();
            state.release.notified().await;
            Json(json!({"ok":true}))
        }))
        .route("/failure", post(|State(state):State<Arc<Fixture>>| async move {
            state.called.fetch_add(1,Ordering::SeqCst);
            (axum::http::StatusCode::INTERNAL_SERVER_ERROR,"unknown")
        }))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (state, Engine::new(&url, "", &[]).unwrap(), task)
}

fn id(name: &str) -> String {
    Project {
        name: name.into(),
        path: format!("/projects/{name}.gpr"),
    }
    .id()
    .unwrap()
}

#[tokio::test]
async fn native_schema_and_project_routing() {
    let (a, engine_a, task_a) = fixture().await;
    let (b, engine_b, task_b) = fixture().await;
    let schema = engine_a.schema().await.unwrap();
    assert_eq!(schema.tools[0].path, "/list_functions");
    let pool = ProjectPool::connect(vec![engine_a, engine_b])
        .await
        .unwrap();
    let inventory = pool.list_projects("", "").await.unwrap();
    assert_eq!(inventory["count"], 2);
    pool.open_project(&id("alpha")).await.unwrap();
    pool.open_project(&id("beta")).await.unwrap();
    assert_eq!(a.opened.load(Ordering::SeqCst), 1);
    assert_eq!(b.opened.load(Ordering::SeqCst), 1);
    let mut args = Arguments::new();
    args.insert("program".into(), json!("firmware with spaces & +"));
    let request = NativeRequest::from_descriptor(&schema.tools[0], args, true).unwrap();
    let answer = pool
        .call(
            &id("beta"),
            request.method,
            &request.path,
            &request.query,
            request.body.as_ref(),
            request.timeout,
        )
        .await
        .unwrap();
    assert_eq!(answer["project"], "beta");
    assert_eq!(answer["program"], "firmware with spaces & +");
    assert_eq!(a.called.load(Ordering::SeqCst), 0);
    pool.close_project(&id("alpha")).await.unwrap();
    assert_eq!(
        pool.session_info(&id("alpha")).await.unwrap()["session"],
        "available"
    );
    assert_eq!(
        pool.session_info(&id("beta")).await.unwrap()["session"],
        "active"
    );
    task_a.abort();
    task_b.abort();
}

#[tokio::test]
async fn cancelled_request_cannot_be_replayed_or_reassigned() {
    let (a, engine_a, task_a) = fixture().await;
    let (b, engine_b, task_b) = fixture().await;
    let pool = ProjectPool::connect(vec![engine_a, engine_b])
        .await
        .unwrap();
    let id = id("alpha");
    pool.open_project(&id).await.unwrap();
    let pending = {
        let pool = pool.clone();
        let id = id.clone();
        tokio::spawn(async move {
            pool.call(
                &id,
                Method::GET,
                "/slow",
                &BTreeMap::new(),
                None,
                Duration::from_secs(10),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), a.started.notified())
        .await
        .unwrap();
    assert!(matches!(
        pool.call(
            &id,
            Method::GET,
            "/list_functions",
            &BTreeMap::new(),
            None,
            Duration::from_secs(1)
        )
        .await,
        Err(EngineError::CallerRejected(_))
    ));
    assert_eq!(pool.session_info(&id).await.unwrap()["running"], true);
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    assert_eq!(
        pool.session_info(&id).await.unwrap()["session"],
        "uncertain"
    );
    assert!(pool.open_project(&id).await.is_err());
    assert!(pool.close_project(&id).await.is_err());
    assert_eq!(a.called.load(Ordering::SeqCst), 1);
    assert_eq!(b.opened.load(Ordering::SeqCst), 0);
    a.release.notify_one();
    task_a.abort();
    task_b.abort();
}

#[tokio::test]
async fn ambiguous_http_failure_is_not_retried() {
    let (state, engine, task) = fixture().await;
    let pool = ProjectPool::connect(vec![engine]).await.unwrap();
    let id = id("alpha");
    pool.open_project(&id).await.unwrap();
    let result = pool
        .call(
            &id,
            Method::POST,
            "/failure",
            &BTreeMap::new(),
            Some(&Arguments::new()),
            Duration::from_secs(2),
        )
        .await;
    assert!(matches!(result, Err(EngineError::OutcomeUnknown)));
    assert_eq!(state.called.load(Ordering::SeqCst), 1);
    assert_eq!(
        pool.session_info(&id).await.unwrap()["session"],
        "uncertain"
    );
    task.abort();
}

#[tokio::test]
async fn startup_rejects_unknown_existing_session() {
    let (state, engine, task) = fixture().await;
    *state.active.lock().await = Some("alpha".into());
    assert!(ProjectPool::connect(vec![engine]).await.is_err());
    assert_eq!(state.opened.load(Ordering::SeqCst), 0);
    task.abort();
}

#[test]
fn rejects_untrusted_origins_and_preserves_project_identity() {
    assert!(Engine::new("http://ghidra-engine:8089", "secret", &[]).is_err());
    assert!(Engine::new("http://ghidra-engine:8089", "", &["ghidra-engine".into()]).is_err());
    assert!(Engine::new("http://127.0.0.1:8089/redirect", "", &[]).is_err());
    assert!(Engine::new("http://user:password@localhost:8089", "", &[]).is_err());
    assert_eq!(
        Project {
            name: "alpha".into(),
            path: "/projects/sub/../alpha.gpr".into()
        }
        .id()
        .unwrap(),
        id("alpha")
    );
}

#[test]
fn strict_schema_preserves_explicit_empty_body_and_query_types() {
    let tool: NativeTool = serde_json::from_value(json!({
        "path":"/set_comment","method":"POST","params":[
            {"name":"program","type":"string","source":"query"},
            {"name":"comment","type":"string","source":"body","required":true,"allow_empty":true},
            {"name":"dry_run","type":"boolean","source":"query"}
        ]
    }))
    .unwrap();
    let mut args = Arguments::from_iter([
        ("comment".into(), json!("")),
        ("dry_run".into(), json!(true)),
    ]);
    assert!(NativeRequest::from_descriptor(&tool, args.clone(), true).is_err());
    args.insert("program".into(), json!("alpha.bin"));
    let result = NativeRequest::from_descriptor(&tool, args.clone(), true).unwrap();
    assert_eq!(result.body.unwrap()["comment"], "");
    assert_eq!(result.query["dry_run"], "true");
    assert_eq!(result.query["program"], "alpha.bin");
    args.insert("unknown".into(), json!(1));
    assert!(NativeRequest::from_descriptor(&tool, args, true).is_err());
}

#[tokio::test]
async fn duplicate_worker_origins_are_rejected() {
    let (_, engine, task) = fixture().await;
    assert!(
        ProjectPool::connect(vec![engine.clone(), engine])
            .await
            .is_err()
    );
    task.abort();
}

#[test]
fn batch_timeout_accounts_for_every_action_and_scripts_require_jobs() {
    let tool: NativeTool = serde_json::from_value(json!({
        "path":"/decompile_function","method":"GET","category":"function","params":[
            {"name":"program","type":"string","source":"query"},
            {"name":"functions","type":"string","source":"query"},
            {"name":"timeout","type":"integer","source":"query"}
        ]
    }))
    .unwrap();
    let mut args = Arguments::from_iter([
        ("program".into(), json!("alpha.bin")),
        ("functions".into(), json!("a,b,c")),
        ("timeout".into(), json!(60)),
    ]);
    assert_eq!(
        NativeRequest::from_descriptor(&tool, args.clone(), true)
            .unwrap()
            .timeout,
        Duration::from_secs(195)
    );
    args.insert("timeout".into(), json!(1000));
    assert!(NativeRequest::from_descriptor(&tool, args, true).is_err());
    let script: NativeTool = serde_json::from_value(json!({
        "path":"/run_script_inline","method":"POST","params":[]
    }))
    .unwrap();
    assert!(NativeRequest::from_descriptor(&script, Arguments::new(), true).is_err());
}

#[test]
fn public_catalog_rejects_collisions_and_unreviewed_routes() {
    use briareus_ghidra::{
        catalog::{Catalog, Target},
        engine::NativeSchema,
    };
    let native = json!({
        "path":"/decompile_function","method":"GET","category":"function","params":[
            {"name":"address","type":"string","source":"query","default":""},
            {"name":"functions","type":"string","source":"query","default":""},
            {"name":"program","type":"string","source":"query","default":""},
            {"name":"timeout","type":"integer","source":"query","default":"60"}
        ]
    });
    let schema: NativeSchema = serde_json::from_value(json!({"tools":[native.clone(),
        {"path":"/run_script_inline","method":"POST","params":[]}
    ]}))
    .unwrap();
    let catalog = Catalog::from_schema(schema).unwrap();
    assert!(catalog.get("run_script_inline").is_none());
    let entry = catalog.get("decompile_function").unwrap();
    assert_eq!(
        entry.tool.input_schema["properties"]["timeout"]["default"],
        60
    );
    assert!(
        entry.tool.input_schema["properties"]
            .get("address")
            .is_some()
    );
    assert_eq!(
        entry.tool.input_schema["required"],
        json!(["project_id", "program"])
    );
    let Target::Native(descriptor) = &entry.target else {
        panic!("native target expected")
    };
    let request = NativeRequest::from_descriptor(
        descriptor,
        Arguments::from_iter([
            ("project_id".into(), json!("ghp_example")),
            ("program".into(), json!("sample")),
            ("functions".into(), json!("one,two")),
            ("timeout".into(), json!(30)),
        ]),
        true,
    )
    .unwrap();
    assert_eq!(request.query["functions"], "one,two");
    assert!(!request.query.contains_key("project_id"));
    assert_eq!(
        entry.tool.meta.as_ref().unwrap().0["briareus"]["native_group"],
        "function"
    );
    let duplicate = serde_json::from_value(json!({"tools":[native.clone(),native]})).unwrap();
    assert!(Catalog::from_schema(duplicate).is_err());
}

#[tokio::test]
async fn native_mcp_roundtrip_preserves_project_and_tool_contract() {
    use briareus_ghidra::{catalog::Catalog, mcp::Ghidra};
    use briareus_hand_core::{AuditReporter, AuditReporterConfig, Telemetry, TelemetryConfig};
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use rmcp::{
        ServiceExt,
        model::CallToolRequestParams,
        transport::{
            StreamableHttpClientTransport,
            streamable_http_client::StreamableHttpClientTransportConfig,
        },
    };
    let (a, engine, worker_task) = fixture().await;
    let catalog = Catalog::from_schema(engine.schema().await.unwrap()).unwrap();
    let pool = ProjectPool::connect(vec![engine]).await.unwrap();
    let handler = Ghidra {
        catalog: briareus_ghidra::catalog::LiveCatalog::new(
            catalog,
            briareus_ghidra::catalog::CatalogRuntime::default(),
        ),
        projects: pool,
        transfers: None,
        supervisor: None,
        session_settings: None,
        jobs: None,
        audit: AuditReporter::start("http://127.0.0.1:1", "", AuditReporterConfig::default())
            .unwrap(),
        telemetry: Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "briareus-ghidra-test".into(),
            scope: "ghidra".into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(30),
        })
        .unwrap(),
    };
    let identity = briareus_service_catalog::builtin_services()
        .unwrap()
        .into_iter()
        .find(|service| service.id == "ghidra")
        .unwrap();
    let app = private_mcp_router(
        handler,
        identity,
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let transport = StreamableHttpClientTransport::with_client(
        reqwest::Client::new(),
        StreamableHttpClientTransportConfig::with_uri(url).reinit_on_expired_session(false),
    );
    let mut client = ().serve(transport).await.unwrap();
    let tools = client.peer().list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 7);
    assert!(tools.iter().any(|tool| tool.name == "list_functions"));
    assert!(!tools.iter().any(|tool| tool.name == "list_actions"));
    let call = |name: &'static str, args: Value| {
        CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone())
    };
    // A long-lived MCP client discovers additions and removals without
    // reconnecting or executing native project operations.
    a.schema_revision.store(1, Ordering::SeqCst);
    assert!(
        client
            .peer()
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == "get_fixture_relation")
    );
    a.schema_revision.store(0, Ordering::SeqCst);
    assert!(
        !client
            .peer()
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|tool| tool.name == "get_fixture_relation")
    );
    assert_eq!(a.called.load(Ordering::SeqCst), 0);
    let result = client
        .peer()
        .call_tool(call("list_projects", json!({})))
        .await
        .unwrap();
    assert_eq!(result.structured_content.unwrap()["count"], 2);
    let id = id("alpha");
    let result = client
        .peer()
        .call_tool(call("open_project", json!({"project_id":id})))
        .await
        .unwrap();
    assert_eq!(result.structured_content.unwrap()["session"], "active");
    let rejected = client
        .peer()
        .call_tool(call("list_functions", json!({"project_id":id})))
        .await
        .unwrap();
    assert_eq!(rejected.is_error, Some(true));
    assert_eq!(a.called.load(Ordering::SeqCst), 0);
    let result = client
        .peer()
        .call_tool(call(
            "list_functions",
            json!({"project_id":id,"program":"alpha.bin"}),
        ))
        .await
        .unwrap();
    let data = result.structured_content.unwrap();
    assert_eq!(data["project"], "alpha");
    assert_eq!(data["functions"], json!([]));
    let rejected = client
        .peer()
        .call_tool(call(
            "list_actions",
            json!({"project_id":id,"program":"alpha.bin"}),
        ))
        .await
        .unwrap();
    assert_eq!(rejected.is_error, Some(true));
    assert_eq!(a.called.load(Ordering::SeqCst), 1);
    let closed = client
        .peer()
        .call_tool(call("close_project", json!({"project_id":id})))
        .await
        .unwrap();
    assert_eq!(closed.structured_content.unwrap()["closed"], true);
    let _ = client.close_with_timeout(Duration::from_secs(2)).await;
    server.abort();
    worker_task.abort();
}

#[test]
fn same_public_shape_does_not_hide_native_source_difference() {
    use briareus_ghidra::catalog::Catalog;
    let native = json!({"path":"/load_program_from_project","method":"POST",
        "params":[{"name":"path","type":"string","source":"body","required":true}]});
    let a =
        Catalog::from_schema(serde_json::from_value(json!({"tools":[native.clone()]})).unwrap())
            .unwrap();
    let mut altered = native;
    altered["params"][0]["source"] = json!("query");
    let b =
        Catalog::from_schema(serde_json::from_value(json!({"tools":[altered]})).unwrap()).unwrap();
    assert_eq!(
        serde_json::to_value(a.tools()).unwrap(),
        serde_json::to_value(b.tools()).unwrap()
    );
    assert!(!a.same_contract(&b));
    assert!(a.same_contract(&a.clone()));
}

#[tokio::test]
async fn live_catalog_requires_common_worker_schema() {
    use briareus_ghidra::catalog::{CatalogRuntime, LiveCatalog};

    let (a, engine_a, task_a) = fixture().await;
    let (b, engine_b, task_b) = fixture().await;
    let runtime = CatalogRuntime::default();
    let initial = runtime.build(engine_a.schema().await.unwrap()).unwrap();
    let pool = ProjectPool::connect(vec![engine_a, engine_b])
        .await
        .unwrap();
    let catalog = LiveCatalog::new(initial, runtime);

    a.schema_revision.store(1, Ordering::SeqCst);
    assert!(catalog.refresh(&pool).await.is_err());
    assert!(
        catalog
            .snapshot()
            .await
            .get("get_fixture_relation")
            .is_none()
    );
    b.schema_revision.store(1, Ordering::SeqCst);
    assert!(
        catalog
            .refresh(&pool)
            .await
            .unwrap()
            .get("get_fixture_relation")
            .is_some()
    );

    a.schema_revision.store(0, Ordering::SeqCst);
    assert!(catalog.refresh(&pool).await.is_err());
    assert!(
        catalog
            .snapshot()
            .await
            .get("get_fixture_relation")
            .is_some()
    );
    b.schema_revision.store(0, Ordering::SeqCst);
    assert!(
        catalog
            .refresh(&pool)
            .await
            .unwrap()
            .get("get_fixture_relation")
            .is_none()
    );
    assert_eq!(a.called.load(Ordering::SeqCst), 0);
    assert_eq!(b.called.load(Ordering::SeqCst), 0);
    task_a.abort();
    task_b.abort();
}
