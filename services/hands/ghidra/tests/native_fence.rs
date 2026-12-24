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

async fn mock_native_worker(state: Arc<Fixture>) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/get_project_info",
            get(|| async { Json(json!({"has_project":false})) }),
        )
        .route("/mcp/schema", get(|| async { Json(json!({"tools": []})) }))
        .route("/mutate", post(fixture_mutation))
        .with_state(state);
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

#[tokio::test]
async fn unresolved_worker_is_quarantined_without_disabling_healthy_worker() {
    let (dir, state, url, server) = setup().await;
    let first = engine(dir.path(), &url);
    let marker = dir.path().join("analyzer-worker-0.json");
    interrupt_mutation(&first, &state, &marker).await;
    drop(first);
    let blocked = engine(dir.path(), &url);
    assert!(blocked.has_pending_operation().unwrap());
    assert!(
        blocked.schema().await.is_err(),
        "fenced native requests remain blocked"
    );
    assert!(
        blocked.probe_schema().await.is_ok(),
        "metadata-only schema remains available"
    );

    let other_state = Arc::new(Fixture {
        calls: AtomicUsize::new(0),
        started: Notify::new(),
        release: Notify::new(),
    });
    let (other_url, other_server) = mock_native_worker(other_state).await;
    let healthy = Engine::new(&other_url, "", &[]).unwrap();
    let pool = ProjectPool::connect(vec![blocked.clone(), healthy.clone()])
        .await
        .expect("one unresolved worker must not prevent pool startup");
    assert!(
        marker.exists(),
        "startup must retain the durable operation journal"
    );
    assert!(blocked.ensure_worker_ready().is_err());
    assert_clean_read_does_not_leave_fence(&healthy, &dir.path().join("healthy-no-journal")).await;
    drop(pool);
    server.abort();
    other_server.abort();
}

#[tokio::test]
async fn unresolved_only_worker_still_prevents_false_ready_pool() {
    let (dir, state, url, server) = setup().await;
    let first = engine(dir.path(), &url);
    let marker = dir.path().join("analyzer-worker-0.json");
    interrupt_mutation(&first, &state, &marker).await;
    drop(first);
    let blocked = engine(dir.path(), &url);
    assert!(ProjectPool::connect(vec![blocked]).await.is_err());
    assert!(marker.exists(), "failure must not clear the journal");
    server.abort();
}
