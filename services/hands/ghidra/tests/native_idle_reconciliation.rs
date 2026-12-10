#![cfg(unix)]
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use briareus_ghidra::{
    engine::Engine, project_storage::ProjectStorage, projects::ProjectPool, supervisor::Supervisor,
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::sync::Notify;

struct Fixture {
    root: PathBuf,
    pid: PathBuf,
    active: AtomicBool,
    unavailable: AtomicBool,
    wrong_storage: AtomicBool,
    change_pid_during_list: AtomicBool,
    hold_list: AtomicBool,
    listing: Notify,
    release: Notify,
    opens: AtomicUsize,
    lists: AtomicUsize,
}
struct Setup {
    dir: TempDir,
    state: Arc<Fixture>,
    pool: ProjectPool,
    engine: Engine,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Setup {
    fn drop(&mut self) {
        self.server.abort();
    }
}
fn native_worker_directory() -> (TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("projects");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(dir.path().join("workers")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(dir.path().join("worker-control.fifo"))
            .status()
            .unwrap()
            .success()
    );
    let pid = dir.path().join("workers/worker-0.pid");
    std::fs::write(&pid, "100\n").unwrap();
    (dir, root, pid)
}

fn fixture_state(root: PathBuf, pid: PathBuf) -> Arc<Fixture> {
    Arc::new(Fixture {
        root,
        pid,
        active: AtomicBool::new(false),
        unavailable: AtomicBool::new(false),
        wrong_storage: AtomicBool::new(false),
        change_pid_during_list: AtomicBool::new(false),
        hold_list: AtomicBool::new(false),
        listing: Notify::new(),
        release: Notify::new(),
        opens: AtomicUsize::new(0),
        lists: AtomicUsize::new(0),
    })
}

async fn fixture_project_info(State(state): State<Arc<Fixture>>) -> axum::response::Response {
    if state.unavailable.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(json!({"has_project":state.active.load(Ordering::SeqCst),
        "project_name":"sample"}))
    .into_response()
}

async fn fixture_storage_info(State(state): State<Arc<Fixture>>) -> Json<Value> {
    let path = if state.wrong_storage.load(Ordering::SeqCst) {
        PathBuf::from("/wrong")
    } else {
        state.root.clone()
    };
    Json(json!({"project_root":{"path":path,"exists":true}}))
}

async fn fixture_list_projects(State(state): State<Arc<Fixture>>) -> Json<Value> {
    state.lists.fetch_add(1, Ordering::SeqCst);
    if state.change_pid_during_list.swap(false, Ordering::SeqCst) {
        std::fs::write(&state.pid, "102\n").unwrap();
    }
    if state.hold_list.load(Ordering::SeqCst) {
        state.listing.notify_one();
        state.release.notified().await;
    }
    Json(json!([{"name":"sample","path":state.root.join("sample.gpr")}]))
}

async fn fixture_open_project(State(state): State<Arc<Fixture>>) -> Json<Value> {
    state.opens.fetch_add(1, Ordering::SeqCst);
    state.active.store(true, Ordering::SeqCst);
    Json(json!({"success":true,"project":"sample"}))
}

async fn fixture_mutation(State(state): State<Arc<Fixture>>) -> Json<Value> {
    state.listing.notify_one();
    state.release.notified().await;
    Json(json!({"success":true}))
}

fn fixture_router(state: Arc<Fixture>) -> Router {
    Router::new()
        .route("/get_project_info", get(fixture_project_info))
        .route("/get_storage_info", get(fixture_storage_info))
        .route("/list_projects", get(fixture_list_projects))
        .route("/open_project", post(fixture_open_project))
        .route("/mutate", post(fixture_mutation))
        .with_state(state)
}

async fn serving_idle_pool(
    dir: &TempDir,
    root: &std::path::Path,
    state: Arc<Fixture>,
) -> (ProjectPool, Engine, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = Engine::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "",
        &[],
    )
    .unwrap()
    .with_worker_fence(Supervisor::new(dir.path()).unwrap(), 0)
    .unwrap();
    let router = fixture_router(state);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let pool = ProjectPool::connect_with_storage(
        vec![engine.clone()],
        Some(ProjectStorage::new(root).unwrap()),
    )
    .await
    .unwrap();
    (pool, engine, server)
}

async fn setup() -> Setup {
    let (dir, root, pid) = native_worker_directory();
    let state = fixture_state(root.clone(), pid);
    let (pool, engine, server) = serving_idle_pool(&dir, &root, state.clone()).await;
    Setup {
        dir,
        state,
        pool,
        engine,
        server,
    }
}

fn marker(s: &Setup) -> PathBuf {
    s.dir.path().join("analyzer-worker-0.json")
}
fn new_pid(s: &Setup) {
    std::fs::write(&s.state.pid, "101\n").unwrap();
}
async fn list(s: &Setup) -> Value {
    s.pool.list_projects("", "").await.unwrap()
}
#[tokio::test]
async fn idle_redeployment_recovers_after_transient_failure_without_supervisor_command() {
    let s = setup().await;
    assert_eq!(list(&s).await["complete"], true);
    new_pid(&s);
    s.state.unavailable.store(true, Ordering::SeqCst);
    assert_eq!(list(&s).await["complete"], false);
    assert!(!marker(&s).exists());
    s.state.unavailable.store(false, Ordering::SeqCst);
    let response = list(&s).await;
    assert_eq!(response["complete"], true);
    assert_eq!(response["workers"][0]["state"], "idle");
    s.engine.ensure_worker_ready().unwrap();
    let id = response["projects"][0]["project_id"].as_str().unwrap();
    assert_eq!(s.pool.open_project(id).await.unwrap()["session"], "active");
    assert_eq!(s.state.opens.load(Ordering::SeqCst), 1);
    assert!(!marker(&s).exists());
}
#[tokio::test]
async fn generation_change_mid_probe_and_storage_mismatch_are_not_adopted() {
    let s = setup().await;
    list(&s).await;
    new_pid(&s);
    s.state.wrong_storage.store(true, Ordering::SeqCst);
    assert_eq!(list(&s).await["complete"], false);
    assert!(s.engine.ensure_worker_ready().is_err());
    s.state.wrong_storage.store(false, Ordering::SeqCst);
    s.state.change_pid_during_list.store(true, Ordering::SeqCst);
    assert_eq!(list(&s).await["complete"], false);
    assert!(s.engine.ensure_worker_ready().is_err());
    assert_eq!(list(&s).await["complete"], true);
    assert!(!marker(&s).exists());
}
#[tokio::test]
async fn unexpected_native_session_requires_explicit_recovery_even_if_it_disappears() {
    let s = setup().await;
    list(&s).await;
    new_pid(&s);
    s.state.active.store(true, Ordering::SeqCst);
    assert_eq!(list(&s).await["complete"], false);
    s.state.active.store(false, Ordering::SeqCst);
    assert_eq!(list(&s).await["complete"], false);
    assert!(s.engine.ensure_worker_ready().is_err());
}
#[tokio::test]
async fn active_assignment_is_not_reconciled_after_process_change() {
    let s = setup().await;
    let r = list(&s).await;
    let id = r["projects"][0]["project_id"].as_str().unwrap();
    s.pool.open_project(id).await.unwrap();
    new_pid(&s);
    s.state.active.store(false, Ordering::SeqCst);
    let r = list(&s).await;
    assert_eq!(r["complete"], false);
    assert_eq!(r["projects"][0]["session"], "uncertain");
    assert_eq!(list(&s).await["complete"], false);
    assert!(s.pool.open_project(id).await.is_err());
    assert_eq!(s.state.opens.load(Ordering::SeqCst), 1);
}
async fn cancel_bounded_idle_probe(s: &Setup) {
    s.state.hold_list.store(true, Ordering::SeqCst);
    let probe = tokio::spawn({
        let pool = s.pool.clone();
        async move { pool.list_projects("", "").await }
    });
    tokio::time::timeout(Duration::from_secs(2), s.state.listing.notified())
        .await
        .unwrap();
    probe.abort();
    assert!(probe.await.unwrap_err().is_cancelled());
    assert!(!marker(s).exists());
    s.state.hold_list.store(false, Ordering::SeqCst);
    s.state.release.notify_one();
}

async fn fixture_native_mutation(
    engine: &Engine,
) -> Result<Value, briareus_ghidra::engine::EngineError> {
    engine
        .request(briareus_ghidra::engine::NativeCall {
            method: reqwest::Method::POST,
            path: "/mutate",
            query: &Default::default(),
            body: None,
            timeout: Duration::from_secs(30),
        })
        .await
}

async fn cancel_unconfirmed_native_mutation(s: &Setup) {
    let mutation = tokio::spawn({
        let engine = s.engine.clone();
        async move { fixture_native_mutation(&engine).await }
    });
    tokio::time::timeout(Duration::from_secs(2), s.state.listing.notified())
        .await
        .unwrap();
    mutation.abort();
    assert!(mutation.await.unwrap_err().is_cancelled());
}

async fn assert_pending_mutation_survives_pid_change(s: &Setup) {
    let before = std::fs::read(marker(s)).unwrap();
    std::fs::write(&s.state.pid, "103\n").unwrap();
    assert_eq!(list(s).await["complete"], false);
    assert_eq!(std::fs::read(marker(s)).unwrap(), before);
    assert!(s.engine.ensure_worker_ready().is_err());
}

#[tokio::test]
async fn cancelled_idle_probe_can_be_retried_without_clearing_durable_mutation() {
    let s = setup().await;
    list(&s).await;
    new_pid(&s);
    cancel_bounded_idle_probe(&s).await;
    assert_eq!(list(&s).await["complete"], true);
    cancel_unconfirmed_native_mutation(&s).await;
    assert_pending_mutation_survives_pid_change(&s).await;
}
