#![cfg(unix)]
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use briareus_ghidra::{
    engine::{Engine, EngineError},
    projects::ProjectPool,
    supervisor::Supervisor,
};
use reqwest::Method;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::sync::Notify;

struct Fixture {
    calls: AtomicUsize,
    started: Notify,
    release: Notify,
}
fn supervisor_fixture_directory() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("workers")).unwrap();
    let fifo = dir.path().join("worker-control.fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    std::fs::write(dir.path().join("workers/worker-0.pid"), "100\n").unwrap();
    dir
}

fn native_routes(state: Arc<Fixture>) -> Router {
    Router::new()
        .route(
            "/get_project_info",
            get(|| async { Json(json!({"has_project":false})) }),
        )
        .route("/mcp/schema", get(|| async { Json(json!({"tools": []})) }))
        .route(
            "/list_projects",
            get(|| async {
                Json(json!({"projects":[{"name":"sample","path":"/projects/sample.gpr"}]}))
            }),
        )
        .route("/open_project", post(fixture_mutation))
        .route("/mutate", post(fixture_mutation))
        .with_state(state)
}

async fn mock_native_worker(state: Arc<Fixture>) -> (String, tokio::task::JoinHandle<()>) {
    let app = native_routes(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

async fn fixture_mutation(State(state): State<Arc<Fixture>>) -> Json<Value> {
    state.calls.fetch_add(1, Ordering::SeqCst);
    state.started.notify_one();
    state.release.notified().await;
    Json(json!({"success":true}))
}

async fn setup() -> (TempDir, Arc<Fixture>, String, tokio::task::JoinHandle<()>) {
    let dir = supervisor_fixture_directory();
    let state = Arc::new(Fixture {
        calls: AtomicUsize::new(0),
        started: Notify::new(),
        release: Notify::new(),
    });
    let (url, task) = mock_native_worker(state.clone()).await;
    (dir, state, url, task)
}

fn engine(dir: &Path, url: &str) -> Engine {
    Engine::new(url, "", &[])
        .unwrap()
        .with_worker_fence(Supervisor::new(dir).unwrap(), 0)
        .unwrap()
}
fn reader(dir: &Path) -> BufReader<std::fs::File> {
    BufReader::new(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dir.join("worker-control.fifo"))
            .unwrap(),
    )
}

fn assert_fence_exclusive(dir: &Path, url: &str) {
    assert!(
        Engine::new(url, "", &[])
            .unwrap()
            .with_worker_fence(Supervisor::new(dir).unwrap(), 0)
            .is_err()
    );
}

async fn native_mutation(engine: &Engine, timeout: Duration) -> Result<Value, EngineError> {
    engine
        .request(briareus_ghidra::engine::NativeCall {
            method: Method::POST,
            path: "/mutate",
            query: &BTreeMap::new(),
            body: None,
            timeout,
        })
        .await
}

fn spawn_pending_mutation(engine: &Engine) -> tokio::task::JoinHandle<Result<Value, EngineError>> {
    let engine = engine.clone();
    tokio::spawn(async move { native_mutation(&engine, Duration::from_secs(30)).await })
}

async fn interrupt_mutation(engine: &Engine, state: &Fixture, marker: &Path) {
    let pending = spawn_pending_mutation(engine);
    tokio::time::timeout(Duration::from_secs(2), state.started.notified())
        .await
        .unwrap();
    assert!(marker.exists());
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
}

async fn assert_unsolicited_pid_cannot_clear_fence(
    reopened: &Engine,
    pid_path: &Path,
    state: &Fixture,
) {
    assert!(reopened.ensure_worker_ready().is_err());
    std::fs::write(pid_path, "101\n").unwrap();
    assert!(reopened.ensure_worker_ready().is_err());
    let result = native_mutation(reopened, Duration::from_secs(1)).await;
    assert!(matches!(result, Err(EngineError::OutcomeUnknown)));
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
}

fn spawn_worker_generation(pid_path: &Path) -> tokio::task::JoinHandle<()> {
    let pid = pid_path.to_path_buf();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        std::fs::write(pid, "102\n").unwrap();
    })
}

fn assert_single_restart(reader: &mut BufReader<std::fs::File>) {
    let mut command = String::new();
    reader.read_line(&mut command).unwrap();
    assert_eq!(command, "restart 0\n");
}

fn assert_verified_restart(receipt: &Value) {
    assert_eq!(receipt["previous_pid"], 101);
    assert_eq!(receipt["pid"], 102);
    assert_eq!(receipt["native_operation_replayed"], false);
}

async fn verify_explicit_fence_recovery(
    reopened: &Engine,
    dir: &Path,
    pid_path: &Path,
    state: &Fixture,
) {
    let mut fifo = reader(dir);
    let generation = spawn_worker_generation(pid_path);
    let receipt = reopened
        .recover_offline(Duration::from_secs(2))
        .await
        .unwrap();
    generation.await.unwrap();
    assert_single_restart(&mut fifo);
    assert_verified_restart(&receipt);
    assert!(!dir.join("analyzer-worker-0.json").exists());
    reopened.ensure_worker_ready().unwrap();
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
}

async fn assert_clean_read_does_not_leave_fence(engine: &Engine, marker: &Path) {
    engine
        .request(briareus_ghidra::engine::NativeCall::get(
            "/get_project_info",
            &BTreeMap::new(),
            Duration::from_secs(2),
        ))
        .await
        .unwrap();
    assert!(!marker.exists());
}

#[tokio::test]
async fn lost_ordinary_request_survives_router_restart_until_explicit_worker_recovery() {
    let (dir, state, url, server) = setup().await;
    let first = engine(dir.path(), &url);
    assert_fence_exclusive(dir.path(), &url);
    let marker = dir.path().join("analyzer-worker-0.json");
    assert_clean_read_does_not_leave_fence(&first, &marker).await;
    interrupt_mutation(&first, &state, &marker).await;
    drop(first);
    let reopened = engine(dir.path(), &url);
    let pid_path = dir.path().join("workers/worker-0.pid");
    assert_unsolicited_pid_cannot_clear_fence(&reopened, &pid_path, &state).await;
    verify_explicit_fence_recovery(&reopened, dir.path(), &pid_path, &state).await;
    state.release.notify_one();
    server.abort();
}

async fn send_once_before_recovery(engine: &Engine, fifo: &mut BufReader<std::fs::File>) {
    assert!(matches!(
        engine.recover_offline(Duration::from_millis(30)).await,
        Err(EngineError::OutcomeUnknown)
    ));
    let mut command = String::new();
    fifo.read_line(&mut command).unwrap();
    assert_eq!(command, "restart 0\n");
}

fn assert_no_supervisor_replay(dir: &Path) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut fifo = BufReader::new(
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(dir.join("worker-control.fifo"))
            .unwrap(),
    );
    let mut command = String::new();
    assert_eq!(
        fifo.read_line(&mut command).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!dir.join("analyzer-worker-0.json").exists());
}

async fn reconcile_persisted_command(reopened: &Engine, dir: &Path) {
    assert!(reopened.ensure_worker_ready().is_err());
    std::fs::write(dir.join("workers/worker-0.pid"), "101\n").unwrap();
    let receipt = reopened
        .recover_offline(Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(receipt["command_sent"], false);
    assert_eq!(receipt["reconciled"], true);
    assert_no_supervisor_replay(dir);
    reopened.ensure_worker_ready().unwrap();
}

fn restart_spec(supervisor: &Supervisor) -> briareus_ghidra::projects::WorkerControl<'_> {
    briareus_ghidra::projects::WorkerControl {
        supervisor,
        index: 0,
        action: "recover",
        heap: None,
        timeout: Duration::from_secs(2),
    }
}

async fn assert_offline_refusal(worker: &Engine) {
    assert!(matches!(
        worker.recover_offline(Duration::from_secs(1)).await,
        Err(EngineError::Rejected(_))
    ));
    assert!(!worker.has_pending_operation().unwrap());
    worker.ensure_worker_ready().unwrap();
}

#[tokio::test]
async fn absent_supervisor_reader_does_not_create_a_phantom_restart() {
    let (dir, _state, url, server) = setup().await;
    let worker = engine(dir.path(), &url);
    let supervisor = Supervisor::new(dir.path()).unwrap();
    let pool = ProjectPool::connect(vec![worker.clone()]).await.unwrap();
    let initial = pool.workers().await;
    let error = pool.control_worker(restart_spec(&supervisor), None).await;
    assert!(matches!(error, Err(EngineError::Rejected(_))));
    assert_eq!(initial, pool.workers().await);
    assert!(!worker.has_pending_operation().unwrap());
    assert_offline_refusal(&worker).await;
    let mut fifo = reader(dir.path());
    send_once_before_recovery(&worker, &mut fifo).await;
    reconcile_persisted_command(&worker, dir.path()).await;
    server.abort();
}

async fn check_recovered_worker(supervisor: &Supervisor, pool: &ProjectPool, worker: &Engine) {
    let mut wrong = restart_spec(supervisor);
    wrong.action = "stop";
    assert!(pool.control_worker(wrong, None).await.is_err());
    assert!(worker.has_pending_operation().unwrap());
    let receipt = pool
        .control_worker(restart_spec(supervisor), None)
        .await
        .unwrap();
    assert_eq!(receipt["previous_pid"], 100);
    assert_eq!(receipt["pid"], 101);
    assert_eq!(receipt["enabled"], true);
    assert_eq!(pool.workers().await["workers"][0]["state"], "idle");
}

#[tokio::test]
async fn online_restart_reconciles_original_pid_after_hand_restart() {
    let (dir, _state, url, server) = setup().await;
    let mut fifo = reader(dir.path());
    let first = engine(dir.path(), &url);
    send_once_before_recovery(&first, &mut fifo).await;
    drop(first);
    std::fs::write(dir.path().join("workers/worker-0.pid"), "101\n").unwrap();
    let worker = engine(dir.path(), &url);
    let (_other_dir, _other, other_url, other_server) = setup().await;
    let healthy = Engine::new(&other_url, "", &[]).unwrap();
    let supervisor = Supervisor::new(dir.path()).unwrap();
    let pool = ProjectPool::connect(vec![worker.clone(), healthy])
        .await
        .unwrap();
    check_recovered_worker(&supervisor, &pool, &worker).await;
    assert_no_supervisor_replay(dir.path());
    worker.ensure_worker_ready().unwrap();
    server.abort();
    other_server.abort();
}

#[tokio::test]
async fn persisted_supervisor_command_is_reconciled_without_replay() {
    let (dir, _state, url, server) = setup().await;
    let mut fifo = reader(dir.path());
    let first = engine(dir.path(), &url);
    send_once_before_recovery(&first, &mut fifo).await;
    drop(first);
    let reopened = engine(dir.path(), &url);
    assert!(fifo.buffer().is_empty());
    reconcile_persisted_command(&reopened, dir.path()).await;
    server.abort();
}

async fn quarantined_worker(dir: &Path, state: &Fixture, url: &str, marker: &Path) -> Engine {
    let first = engine(dir, url);
    interrupt_mutation(&first, state, marker).await;
    drop(first);
    let blocked = engine(dir, url);
    assert!(blocked.has_pending_operation().unwrap());
    assert!(
        blocked.schema().await.is_err(),
        "fenced native requests remain blocked"
    );
    assert!(
        blocked.probe_schema().await.is_ok(),
        "metadata-only schema remains available"
    );
    blocked
}

async fn check_quarantine(pool: &ProjectPool, marker: &Path, blocked: &Engine) {
    assert!(
        marker.exists(),
        "startup must retain the durable operation journal"
    );
    assert!(blocked.ensure_worker_ready().is_err());
    assert!(
        matches!(
            pool.open_project("missing").await,
            Err(EngineError::Rejected(message)) if message.contains("No idle eligible worker")
        ),
        "an unavailable inventory must not be reported as a deleted project"
    );
}

#[tokio::test]
async fn unresolved_worker_is_quarantined_without_disabling_healthy_worker() {
    let (dir, state, url, server) = setup().await;
    let marker = dir.path().join("analyzer-worker-0.json");
    let blocked = quarantined_worker(dir.path(), &state, &url, &marker).await;
    let (_other_dir, _state, other_url, other_server) = setup().await;
    let healthy = Engine::new(&other_url, "", &[]).unwrap();
    let pool = ProjectPool::connect(vec![blocked.clone(), healthy.clone()])
        .await
        .expect("one unresolved worker must not prevent pool startup");
    check_quarantine(&pool, &marker, &blocked).await;
    assert_clean_read_does_not_leave_fence(&healthy, &dir.path().join("healthy-no-journal")).await;
    drop(pool);
    server.abort();
    other_server.abort();
}

async fn interrupt_open(pool: ProjectPool, state: &Fixture) -> String {
    let listing = pool.list_projects("", "").await.unwrap();
    let id = listing["projects"][0]["project_id"]
        .as_str()
        .unwrap()
        .to_string();
    let open = tokio::spawn({
        let id = id.clone();
        async move { pool.open_project(&id).await }
    });
    tokio::time::timeout(Duration::from_secs(3), state.started.notified())
        .await
        .unwrap();
    open.abort();
    assert!(open.await.unwrap_err().is_cancelled());
    id
}

async fn assert_interrupted_assignment(restored: &ProjectPool, id: &str, other: &Fixture) {
    let workers = restored.workers().await;
    assert_eq!(workers["workers"][0]["project_id"], id);
    assert_eq!(workers["workers"][0]["recovery_required"], true);
    assert_eq!(workers["workers"][1]["state"], "idle");
    let result = tokio::time::timeout(Duration::from_secs(1), restored.open_project(id))
        .await
        .unwrap();
    assert!(result.is_err());
    assert_eq!(other.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn interrupted_open_reserves_only_its_project_across_router_restart() {
    let (dir, state, url, server) = setup().await;
    let pool = ProjectPool::connect(vec![engine(dir.path(), &url)])
        .await
        .unwrap();
    let id = interrupt_open(pool, &state).await;
    let (_other_dir, other, other_url, other_server) = setup().await;
    let restored = ProjectPool::connect(vec![
        engine(dir.path(), &url),
        Engine::new(&other_url, "", &[]).unwrap(),
    ])
    .await
    .unwrap();
    assert_interrupted_assignment(&restored, &id, &other).await;
    assert!(dir.path().join("analyzer-worker-0.json").exists());
    state.release.notify_one();
    server.abort();
    other_server.abort();
}

fn assert_quarantined(status: &serde_json::Value) {
    assert_eq!(status["degraded"], true);
    assert_eq!(status["recovery_required_workers"], 1);
    let worker = &status["workers"][0];
    assert_eq!(worker["state"], "uncertain");
    assert_eq!(worker["healthy"], false);
    assert_eq!(worker["recovery_required"], true);
    assert_eq!(worker["pending_operation"]["outcome"], "unknown");
    assert!(
        worker["assignment_token"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
}

#[tokio::test]
async fn quarantined_only_worker_exposes_recovery_but_cannot_serve_projects() {
    let (dir, state, url, server) = setup().await;
    let marker = dir.path().join("analyzer-worker-0.json");
    let blocked = quarantined_worker(dir.path(), &state, &url, &marker).await;
    let pool = ProjectPool::connect(vec![blocked.clone()])
        .await
        .expect("diagnostics must remain available for supervisor recovery");
    let status = pool.workers().await;
    assert_quarantined(&status);
    check_quarantine(&pool, &marker, &blocked).await;
    assert!(blocked.has_pending_operation().unwrap());
    server.abort();
}
