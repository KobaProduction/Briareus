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
    projects::{Project, ProjectCall, ProjectPool},
};
use reqwest::Method;
use rmcp::{
    ServiceExt,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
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

async fn fixture_mcp_schema(State(state): State<Arc<Fixture>>) -> Json<Value> {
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
}

async fn fixture_get_project_info(State(state): State<Arc<Fixture>>) -> Json<Value> {
    let active = state.active.lock().await;
    Json(json!({"has_project":active.is_some(),"project_name":active.as_deref()}))
}

async fn fixture_open_project(
    State(state): State<Arc<Fixture>>,
    Json(body): Json<Value>,
) -> Json<Value> {
    state.opened.fetch_add(1, Ordering::SeqCst);
    let name = match body["path"].as_str() {
        Some("/projects/alpha.gpr") => "alpha",
        Some("/projects/beta.gpr") => "beta",
        _ => return Json(json!({"error":"Unknown project path"})),
    };
    let mut active = state.active.lock().await;
    if active.is_some() {
        return Json(json!({"error":"Already open"}));
    }
    *active = Some(name.into());
    Json(json!({"success":true,"project":name}))
}

async fn fixture_close_project(State(state): State<Arc<Fixture>>) -> Json<Value> {
    *state.active.lock().await = None;
    Json(json!({"success":true}))
}

async fn fixture_list_functions(
    State(state): State<Arc<Fixture>>,
    Query(query): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    state.called.fetch_add(1, Ordering::SeqCst);
    Json(
        json!({"project":state.active.lock().await.clone(),"program":query.get("program"),"functions":[]}),
    )
}

async fn fixture_slow(State(state): State<Arc<Fixture>>) -> Json<Value> {
    state.called.fetch_add(1, Ordering::SeqCst);
    state.started.notify_one();
    state.release.notified().await;
    Json(json!({"ok":true}))
}

async fn fixture_failure(
    State(state): State<Arc<Fixture>>,
) -> (axum::http::StatusCode, &'static str) {
    state.called.fetch_add(1, Ordering::SeqCst);
    (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "unknown")
}

fn fixture_router(state: Arc<Fixture>) -> Router {
    Router::new()
        .route("/mcp/schema", get(fixture_mcp_schema))
        .route(
            "/list_projects",
            get(|| async {
                Json(
                    json!([{"name":"alpha","path":"/projects/alpha.gpr","active":false},
                {"name":"beta","path":"/projects/beta.gpr","active":false}]),
                )
            }),
        )
        .route("/get_project_info", get(fixture_get_project_info))
        .route("/open_project", post(fixture_open_project))
        .route("/close_project", post(fixture_close_project))
        .route("/list_functions", get(fixture_list_functions))
        .route("/slow", get(fixture_slow))
        .route("/failure", post(fixture_failure))
        .with_state(state)
}

async fn fixture() -> (Arc<Fixture>, Engine, JoinHandle<()>) {
    let state = Arc::new(Fixture::default());
    let app = fixture_router(state.clone());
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

async fn assert_project_worker_ownership(pool: &ProjectPool, a: &Fixture, b: &Fixture) {
    assert_eq!(pool.list_projects("", "").await.unwrap()["count"], 2);
    pool.open_project(&id("alpha")).await.unwrap();
    pool.open_project(&id("beta")).await.unwrap();
    assert_eq!(a.opened.load(Ordering::SeqCst), 1);
    assert_eq!(b.opened.load(Ordering::SeqCst), 1);
}

async fn assert_native_query_encoding(pool: &ProjectPool, tool: &NativeTool, first: &Fixture) {
    let args = Arguments::from_iter([("program".into(), json!("firmware with spaces & +"))]);
    let request = NativeRequest::from_descriptor(tool, args, true).unwrap();
    let answer = pool
        .call(
            &id("beta"),
            ProjectCall {
                method: request.method,
                path: &request.path,
                query: &request.query,
                body: request.body.as_ref(),
                timeout: request.timeout,
            },
        )
        .await
        .unwrap();
    assert_eq!(answer["project"], "beta");
    assert_eq!(answer["program"], "firmware with spaces & +");
    assert_eq!(first.called.load(Ordering::SeqCst), 0);
}

async fn assert_project_release_is_scoped(pool: &ProjectPool) {
    pool.close_project(&id("alpha")).await.unwrap();
    assert_eq!(
        pool.session_info(&id("alpha")).await.unwrap()["session"],
        "available"
    );
    assert_eq!(
        pool.session_info(&id("beta")).await.unwrap()["session"],
        "active"
    );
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
    assert_project_worker_ownership(&pool, &a, &b).await;
    assert_native_query_encoding(&pool, &schema.tools[0], &a).await;
    assert_project_release_is_scoped(&pool).await;
    task_a.abort();
    task_b.abort();
}

fn pending_native_read(
    pool: ProjectPool,
    project: String,
) -> JoinHandle<Result<Value, EngineError>> {
    tokio::spawn(async move {
        pool.call(
            &project,
            ProjectCall {
                method: Method::GET,
                path: "/slow",
                query: &BTreeMap::new(),
                body: None,
                timeout: Duration::from_secs(10),
            },
        )
        .await
    })
}

async fn assert_pending_request_excludes_concurrent_read(pool: &ProjectPool, project: &str) {
    let waiting = pending_native_read(pool.clone(), project.into());
    tokio::time::timeout(Duration::from_secs(2), async {
        while pool.session_info(project).await.unwrap()["queued"] != 1 {
            tokio::task::yield_now().await
        }
    })
    .await
    .unwrap();
    assert_eq!(pool.session_info(project).await.unwrap()["running"], true);
    waiting.abort();
    assert!(waiting.await.unwrap_err().is_cancelled());
    assert_eq!(pool.session_info(project).await.unwrap()["queued"], 0);
}

async fn assert_cancelled_request_quarantines_worker(
    pool: &ProjectPool,
    project: &str,
    first: &Fixture,
    second: &Fixture,
) {
    assert_eq!(
        pool.session_info(project).await.unwrap()["session"],
        "uncertain"
    );
    assert!(pool.open_project(project).await.is_err());
    assert!(pool.close_project(project).await.is_err());
    assert_eq!(first.called.load(Ordering::SeqCst), 1);
    assert_eq!(second.opened.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn cancelled_request_cannot_be_replayed_or_reassigned() {
    let (a, engine_a, task_a) = fixture().await;
    let (b, engine_b, task_b) = fixture().await;
    let pool = ProjectPool::connect(vec![engine_a, engine_b])
        .await
        .unwrap();
    let project = id("alpha");
    pool.open_project(&project).await.unwrap();
    let pending = pending_native_read(pool.clone(), project.clone());
    tokio::time::timeout(Duration::from_secs(2), a.started.notified())
        .await
        .unwrap();
    assert_pending_request_excludes_concurrent_read(&pool, &project).await;
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    assert_cancelled_request_quarantines_worker(&pool, &project, &a, &b).await;
    a.release.notify_one();
    task_a.abort();
    task_b.abort();
}

async fn uncertain_native_post(pool: &ProjectPool, id: &str) -> Result<Value, EngineError> {
    pool.call(
        id,
        ProjectCall {
            method: Method::POST,
            path: "/failure",
            query: &BTreeMap::new(),
            body: Some(&Arguments::new()),
            timeout: Duration::from_secs(2),
        },
    )
    .await
}

#[tokio::test]
async fn ambiguous_http_failure_is_not_retried() {
    let (state, engine, task) = fixture().await;
    let pool = ProjectPool::connect(vec![engine]).await.unwrap();
    let id = id("alpha");
    pool.open_project(&id).await.unwrap();
    let result = uncertain_native_post(&pool, &id).await;
    assert!(matches!(result, Err(EngineError::OutcomeUnknown)));
    assert_eq!(state.called.load(Ordering::SeqCst), 1);
    assert_eq!(
        pool.session_info(&id).await.unwrap()["session"],
        "uncertain"
    );
    task.abort();
}

#[tokio::test]
async fn startup_quarantines_unknown_session_without_taking_ownership() {
    let (state, engine, task) = fixture().await;
    *state.active.lock().await = Some("alpha".into());
    let pool = ProjectPool::connect(vec![engine]).await.unwrap();
    let status = pool.workers().await;
    assert_eq!(status["workers"][0]["state"], "uncertain");
    assert_eq!(status["recovery_required_workers"], 1);
    assert!(pool.open_project(&id("alpha")).await.is_err());
    assert!(pool.open_project(&id("beta")).await.is_err());
    assert_eq!(state.active.lock().await.as_deref(), Some("alpha"));
    assert_eq!(state.opened.load(Ordering::SeqCst), 0);
    task.abort();
}

#[test]
fn rejects_untrusted_origins_and_preserves_project_identity() {
    assert!(Engine::new("http://ghidra-provider:8089", "secret", &[]).is_err());
    assert!(
        Engine::new(
            "http://ghidra-provider:8089",
            "",
            &["ghidra-provider".into()]
        )
        .is_err()
    );
    assert!(Engine::new("http://127.0.0.1:8089/redirect", "", &[]).is_err());
    assert!(Engine::new("http://user:password@localhost:8089", "", &[]).is_err());
}

#[test]
fn preserves_project_identity_after_origin_rejection() {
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

fn empty_body_native_tool() -> NativeTool {
    serde_json::from_value(json!({
        "path":"/set_comment","method":"POST","params":[
            {"name":"program","type":"string","source":"query"},
            {"name":"comment","type":"string","source":"body","required":true,"allow_empty":true},
            {"name":"dry_run","type":"boolean","source":"query"}
        ]
    }))
    .unwrap()
}

#[test]
fn strict_schema_preserves_explicit_empty_body_and_query_types() {
    let tool = empty_body_native_tool();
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

fn assert_scripts_require_managed_jobs() {
    for path in ["/run_ghidra_script", "/run_script_inline"] {
        let script: NativeTool = serde_json::from_value(json!({
            "path":path,"method":"POST","params":[]
        }))
        .unwrap();
        assert!(NativeRequest::from_descriptor(&script, Arguments::new(), true).is_err());
    }
}

fn batch_native_tool() -> NativeTool {
    serde_json::from_value(json!({
        "path":"/decompile_function","method":"GET","category":"function","params":[
            {"name":"program","type":"string","source":"query"},
            {"name":"functions","type":"string","source":"query"},
            {"name":"timeout","type":"integer","source":"query"}
        ]
    }))
    .unwrap()
}

#[test]
fn batch_timeout_accounts_for_every_action_and_scripts_require_jobs() {
    let tool = batch_native_tool();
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
    assert_scripts_require_managed_jobs();
}

fn decompile_tool_descriptor() -> Value {
    json!({
        "path":"/decompile_function","method":"GET","category":"function","params":[
            {"name":"address","type":"string","source":"query","default":""},
            {"name":"functions","type":"string","source":"query","default":""},
            {"name":"program","type":"string","source":"query","default":""},
            {"name":"timeout","type":"integer","source":"query","default":"60"}
        ]
    })
}

fn assert_public_catalog_shape(catalog: &briareus_ghidra::catalog::Catalog) {
    assert!(catalog.get("run_script_inline").is_none());
    assert!(catalog.get("run_ghidra_script").is_none());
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
}

fn assert_public_catalog_native_request(catalog: &briareus_ghidra::catalog::Catalog) {
    use briareus_ghidra::catalog::Target;
    let entry = catalog.get("decompile_function").unwrap();
    let Target::Native(descriptor) = &entry.target else {
        panic!("native target expected")
    };
    let args = Arguments::from_iter([
        ("project_id".into(), json!("ghp_example")),
        ("program".into(), json!("sample")),
        ("functions".into(), json!("one,two")),
        ("timeout".into(), json!(30)),
    ]);
    assert_eq!(
        entry.tool.meta.as_ref().unwrap().0["briareus"]["native_group"],
        "function"
    );
    let request = NativeRequest::from_descriptor(descriptor, args, true).unwrap();
    assert_eq!(request.query["functions"], "one,two");
    assert!(!request.query.contains_key("project_id"));
}

#[test]
fn public_catalog_rejects_collisions_and_unreviewed_routes() {
    use briareus_ghidra::{catalog::Catalog, engine::NativeSchema};
    let native = decompile_tool_descriptor();
    let schema: NativeSchema = serde_json::from_value(json!({"tools":[native.clone(),
        {"path":"/run_script_inline","method":"POST","params":[]},
        {"path":"/run_ghidra_script","method":"POST","params":[]}
    ]}))
    .unwrap();
    let catalog = Catalog::from_schema(schema).unwrap();
    assert_public_catalog_shape(&catalog);
    assert_public_catalog_native_request(&catalog);
    let duplicate = serde_json::from_value(json!({"tools":[native.clone(),native]})).unwrap();
    assert!(Catalog::from_schema(duplicate).is_err());
}

#[path = "native_engine/mcp.rs"]
mod mcp;
