#![cfg(unix)]
use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use briareus_analyzer_g::{
    engine::{Engine, EngineError},
    supervisor::Supervisor,
};
use reqwest::Method;
use serde_json::json;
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
async fn setup() -> (TempDir, Arc<Fixture>, String, tokio::task::JoinHandle<()>) {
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
    let state = Arc::new(Fixture {
        calls: AtomicUsize::new(0),
        started: Notify::new(),
        release: Notify::new(),
    });
    let app = Router::new()
        .route(
            "/get_project_info",
            get(|| async { Json(json!({"has_project":false})) }),
        )
        .route(
            "/mutate",
            post(|State(s): State<Arc<Fixture>>| async move {
                s.calls.fetch_add(1, Ordering::SeqCst);
                s.started.notify_one();
                s.release.notified().await;
                Json(json!({"success":true}))
            }),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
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

#[tokio::test]
async fn lost_ordinary_request_survives_router_restart_until_explicit_worker_recovery() {
    let (dir, state, url, server) = setup().await;
    let engine_a = engine(dir.path(), &url);
    assert!(
        Engine::new(&url, "", &[])
            .unwrap()
            .with_worker_fence(Supervisor::new(dir.path()).unwrap(), 0)
            .is_err()
    );
    engine_a
        .request(
            Method::GET,
            "/get_project_info",
            &BTreeMap::new(),
            None,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    let marker = dir.path().join("analyzer-worker-0.json");
    assert!(!marker.exists());
    let pending = tokio::spawn({
        let engine = engine_a.clone();
        async move {
            engine
                .request(
                    Method::POST,
                    "/mutate",
                    &BTreeMap::new(),
                    None,
                    Duration::from_secs(30),
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), state.started.notified())
        .await
        .unwrap();
    assert!(marker.exists());
    pending.abort();
    assert!(pending.await.unwrap_err().is_cancelled());
    drop(engine_a);
    let reopened = engine(dir.path(), &url);
    assert!(reopened.ensure_worker_ready().is_err());
    // An unsolicited new PID is not enough to clear an outstanding request.
    let pid_path = dir.path().join("workers/worker-0.pid");
    std::fs::write(&pid_path, "101\n").unwrap();
    assert!(reopened.ensure_worker_ready().is_err());
    assert!(matches!(
        reopened
            .request(
                Method::POST,
                "/mutate",
                &BTreeMap::new(),
                None,
                Duration::from_secs(1)
            )
            .await,
        Err(EngineError::OutcomeUnknown)
    ));
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    let mut fifo = reader(dir.path());
    let pid = pid_path.clone();
    let fixture = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        std::fs::write(pid, "102\n").unwrap();
    });
    let result = reopened
        .recover_offline(Duration::from_secs(2))
        .await
        .unwrap();
    fixture.await.unwrap();
    let mut command = String::new();
    fifo.read_line(&mut command).unwrap();
    assert_eq!(command, "restart 0\n");
    assert_eq!(result["previous_pid"], 101);
    assert_eq!(result["pid"], 102);
    assert_eq!(result["native_operation_replayed"], false);
    assert!(!marker.exists());
    reopened.ensure_worker_ready().unwrap();
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    state.release.notify_one();
    server.abort();
}

#[tokio::test]
async fn persisted_supervisor_command_is_reconciled_without_replay() {
    use std::os::unix::fs::OpenOptionsExt;
    let (dir, _state, url, server) = setup().await;
    let mut fifo = reader(dir.path());
    let first = engine(dir.path(), &url);
    assert!(matches!(
        first.recover_offline(Duration::from_millis(30)).await,
        Err(EngineError::OutcomeUnknown)
    ));
    let mut command = String::new();
    fifo.read_line(&mut command).unwrap();
    assert_eq!(command, "restart 0\n");
    drop(first);
    let reopened = engine(dir.path(), &url);
    assert!(reopened.ensure_worker_ready().is_err());
    std::fs::write(dir.path().join("workers/worker-0.pid"), "101\n").unwrap();
    let result = reopened
        .recover_offline(Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(result["command_sent"], false);
    assert_eq!(result["reconciled"], true);
    assert!(fifo.buffer().is_empty());
    let mut check = BufReader::new(
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(dir.path().join("worker-control.fifo"))
            .unwrap(),
    );
    command.clear();
    assert_eq!(
        check.read_line(&mut command).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!dir.path().join("analyzer-worker-0.json").exists());
    reopened.ensure_worker_ready().unwrap();
    server.abort();
}
