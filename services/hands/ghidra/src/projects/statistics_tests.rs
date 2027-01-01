use super::{
    autosave_tests::{activate, fixture, pool},
    *,
};
use crate::{
    bulk,
    catalog::{Catalog, CatalogRuntime, LiveCatalog},
    engine::NativeSchema,
    mcp::Ghidra,
};
use axum::{
    Json, Router,
    routing::{get, post},
};
use briareus_hand_core::{Telemetry, TelemetryConfig};
use std::time::Instant;

fn test_tool(path: &str) -> crate::engine::NativeTool {
    let selector = if path == bulk::STATS {
        "program_tree"
    } else {
        "program"
    };
    serde_json::from_value(
        json!({"path":path,"method":"POST","category":"documentation",
            "description":"part expected_applied expected_attempted trace_proof",
            "params":[{"name":selector,"type":"string","source":"query"},
            {"name":"json_body","type":"string","source":"body"}]}),
    )
    .unwrap()
}

fn test_catalog() -> Catalog {
    let paths = [
        bulk::STATS,
        bulk::READ,
        bulk::BATCH,
        "/apply_function_documentation",
        "/get_function_documentation",
        "/save_program",
    ];
    let tools = paths.map(test_tool).to_vec();
    Catalog::from_schema(NativeSchema { tools }).unwrap()
}
fn telemetry() -> Telemetry {
    Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-ghidra-test".into(),
        scope: "ghidra".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

fn handler(projects: ProjectPool) -> Ghidra {
    Ghidra {
        projects,
        telemetry: telemetry(),
        catalog: LiveCatalog::new(test_catalog(), CatalogRuntime::default()),
        transfers: None,
        supervisor: None,
        session_settings: None,
        jobs: None,
        user_guidance: None,
    }
}

fn page(n: usize, paths: &[Value]) -> Value {
    let mut modules = vec![];
    for i in 0..300 {
        let path = format!("/Boot/{i}.elf");
        if !paths.is_empty() && !paths.iter().any(|p| p == &path) {
            continue;
        }
        let count = if i == 0 { 100 + n } else { 100 };
        modules.push(json!({"path":path,"part":0,"final":true,"functions":count,
            "eligible":count,"unnamed":count,"entry":0,"forwarders":0,"semantic_named":0,
            "invalid_evidence":0,"evidence":[],"file_id":i.to_string(),"version":n,
            "sha256":"a".repeat(64)}));
    }
    json!({"started_ms":n+1,"observed_ms":n+2,"modules":modules,"next":""})
}

struct Fixture {
    url: String,
    http: reqwest::Client,
    requests: Arc<Mutex<Vec<Value>>>,
    pool: ProjectPool,
    id: String,
    tasks: [tokio::task::JoinHandle<()>; 2],
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl Fixture {
    async fn start() -> Self {
        Self::with_locked_file(false).await
    }

    async fn stats_page(log: Arc<Mutex<Vec<Value>>>, body: Value, locked: bool) -> Json<Value> {
        let body: Value = serde_json::from_str(body["json_body"].as_str().unwrap()).unwrap();
        let mut sent = log.lock().await;
        let seq = sent.len();
        sent.push(body["paths"].clone());
        let mut result = page(seq, body["paths"].as_array().unwrap());
        if locked && seq == 0 {
            result["modules"][0] = json!({"path":"/Boot/0.elf","part":0,
                                "final":true,"unavailable":"busy"});
        }
        Json(result)
    }

    fn routes(log: Arc<Mutex<Vec<Value>>>, locked: bool) -> Router {
        Router::new()
            .route(
                "/get_project_info",
                get(|| async { Json(json!({"has_project":false})) }),
            )
            .route(
                bulk::STATS,
                post(move |Json(body): Json<Value>| Self::stats_page(log.clone(), body, locked)),
            )
    }

    async fn with_locked_file(locked: bool) -> Self {
        Self::with_routes(locked, Router::new()).await
    }

    async fn with_routes(locked: bool, extra: Router) -> Self {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let routes = Self::routes(requests.clone(), locked).merge(extra);
        let (worker, engine) = fixture(routes).await;
        let pool = pool(&worker).await;
        let id = activate(&pool).await;
        let api = handler(pool.clone()).statistics_router();
        let (base, server) = fixture(briareus_scheduler::protected_routes("fixture", api)).await;
        Self {
            url: format!("{base}/internal/ghidra/v1/project-statistics"),
            http: reqwest::Client::new(),
            requests,
            pool,
            id,
            tasks: [engine, server],
        }
    }

    async fn read(&self, mut extra: Value) -> Value {
        extra["project_id"] = json!(self.id);
        let response = self
            .http
            .post(&self.url)
            .bearer_auth("fixture")
            .json(&extra)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        response.json().await.unwrap()
    }

    async fn settled(&self) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let view = self.read(json!({})).await;
                if view["refreshing"] == false {
                    return view;
                }
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap()
    }

    fn edit(&self, path: &str) {
        let query = BTreeMap::from([("program".into(), path.into())]);
        let call = ProjectCall::get("/rename_function", &query, MANAGEMENT_TIMEOUT);
        let project = Project {
            name: "fixture".into(),
            path: "/test/fixture.gpr".into(),
        };
        drop(self.pool.coverage.watch(&project, &call));
    }
}

async fn authorized_view(f: &Fixture) -> Value {
    let denied = f
        .http
        .post(&f.url)
        .json(&json!({"project_id":f.id}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 401);
    let initial = Instant::now();
    let view = f.settled().await;
    println!("300 modules initial HTTP {:?}", initial.elapsed());
    assert_eq!(view["totals"]["functions"], 30000);
    view
}

async fn check_warm(f: &Fixture, view: &Value) {
    let start = Instant::now();
    let warm = tokio::time::timeout(Duration::from_secs(2), f.read(json!({})))
        .await
        .unwrap();
    println!(
        "300 modules warm HTTP while worker locked {:?}",
        start.elapsed()
    );
    assert_eq!(warm["refreshing"], true);
    assert_eq!(view["snapshot_version"], warm["snapshot_version"]);
    assert_eq!(warm["totals"], view["totals"]);
}
async fn check_filters(f: &Fixture) {
    let single = f.read(json!({"paths":["/Boot/1.elf"]})).await;
    assert_eq!(single["totals"]["functions"], 100);
    let filtered = f
        .read(json!({"exclude_paths":["/Boot/0.elf"],"deduplicate":true}))
        .await;
    assert_eq!(filtered["totals"]["programs"], 1);
    assert_eq!(filtered["excluded"].as_array().unwrap().len(), 299);
    assert_eq!(f.requests.lock().await.len(), 1);
}

#[tokio::test]
async fn statistics_reads_while_worker_busy_and_coalesces_module_edits() {
    let f = Fixture::start().await;
    let view = authorized_view(&f).await;
    let held = f.pool.lease(&f.id).await.unwrap();
    for _ in 0..20 {
        f.edit("/Boot/0.elf");
    }
    check_warm(&f, &view).await;
    check_filters(&f).await;
    drop(held);
    let changed = f.settled().await;
    assert_eq!(changed["totals"]["functions"], 30001);
    assert_ne!(changed["snapshot_version"], view["snapshot_version"]);
    assert_eq!(
        *f.requests.lock().await,
        vec![json!([]), json!(["/Boot/0.elf"])]
    );
}

#[tokio::test]
async fn statistics_locked_file_does_not_hide_the_other_modules() {
    let f = Fixture::with_locked_file(true).await;
    let mut partial = f.read(json!({})).await;
    if partial["pending"] == true {
        partial = f.read(json!({})).await;
    }
    assert_eq!(partial["refreshing"], true);
    assert_eq!(partial["complete"], false);
    assert_eq!(partial["totals"]["programs"], 299);
    assert_eq!(partial["unavailable"][0]["path"], "/Boot/0.elf");
    let ready = f.settled().await;
    assert_eq!(ready["complete"], true);
    assert_eq!(ready["totals"]["functions"], 30001);
    assert_eq!(
        *f.requests.lock().await,
        vec![json!([]), json!(["/Boot/0.elf"])]
    );
}

async fn statistics_after_lease(warm: bool) {
    let f = Fixture::start().await;
    if warm {
        f.settled().await;
    }
    let mut tasks = f.pool.coverage.test_tasks();
    let lease = f.pool.lease(&f.id).await.unwrap();
    if warm {
        f.edit("/Boot/0.elf");
    }
    let (id, waiting) = await_contention(&f, &mut tasks, warm).await;
    drop(lease);
    await_completion(&f, &mut tasks, &id, waiting, warm).await;
}
mod parallel;
type TaskEvents = tokio::sync::mpsc::Receiver<Value>;
async fn await_contention(f: &Fixture, tasks: &mut TaskEvents, warm: bool) -> (String, Value) {
    let accepted = f.read(json!({})).await;
    assert_eq!(accepted["refreshing"], true);
    assert_eq!(accepted["pending"] == true, !warm);
    let id = accepted["task"]["task_id"].as_str().unwrap();
    let waiting = next_task(tasks, id, "waiting").await;
    // The old retry budget expired after 11.5s, followed by a 3s cooldown.
    tokio::time::sleep(Duration::from_secs(15)).await;
    assert!(
        tasks.try_recv().is_err(),
        "worker contention caused task churn"
    );
    assert_eq!(f.requests.lock().await.len(), usize::from(warm));
    (id.into(), waiting)
}
async fn await_completion(
    f: &Fixture,
    tasks: &mut TaskEvents,
    id: &str,
    waiting: Value,
    warm: bool,
) {
    // No HTTP reads or mutations between release and completion.
    let running = next_task(tasks, id, "running").await;
    let done = next_task(tasks, id, "completed").await;
    assert!(running["revision"].as_u64() > waiting["revision"].as_u64());
    assert!(done["revision"].as_u64() > running["revision"].as_u64());
    assert_eq!(done["processed"], if warm { 1 } else { 300 });
    let view = f.read(json!({})).await;
    assert_eq!(view["refresh_failed"], false);
    assert_eq!(view["refreshing"], false);
    assert_eq!(view["task"]["task_id"], id);
    assert_eq!(
        view["totals"]["functions"],
        if warm { 30001 } else { 30000 }
    );
}

async fn next_task(rx: &mut tokio::sync::mpsc::Receiver<Value>, id: &str, phase: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let event = rx.recv().await.unwrap();
            assert_eq!(event["task_id"], id);
            assert_ne!(event["state"], "failed");
            if event["state"] == phase {
                return event;
            }
        }
    })
    .await
    .expect("missing task event")
}

#[tokio::test]
async fn statistics_resume_after_long_mcp_read_without_polling() {
    tokio::join!(statistics_after_lease(false), statistics_after_lease(true));
}

#[tokio::test]
async fn statistics_closing_cancels_waiting_task() {
    let f = Fixture::start().await;
    let mut tasks = f.pool.coverage.test_tasks();
    let held = f.pool.lease(&f.id).await.unwrap();
    let pending = f.read(json!({})).await;
    let id = pending["task"]["task_id"].as_str().unwrap();
    next_task(&mut tasks, id, "waiting").await;
    f.pool.forget_project(&f.id);
    next_task(&mut tasks, id, "cancelled").await;
    drop(held);
    assert!(f.requests.lock().await.is_empty());
}

#[tokio::test]
async fn statistics_cold_busy_read_never_leaks_previous_generation() {
    let f = Fixture::start().await;
    let _ = f.settled().await;
    let held = f.pool.lease(&f.id).await.unwrap();
    f.pool.forget_project(&f.id);
    f.pool.activity.opened(&f.id);
    let pending = f.read(json!({})).await;
    assert_eq!(pending["pending"], true);
    assert!(pending.get("totals").is_none());
    drop(held);
    assert_eq!(f.settled().await["totals"]["functions"], 30001);
}
