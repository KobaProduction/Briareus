use super::*;

#[cfg(unix)]
pub(super) fn fixture_control_directory(dir: &TempDir) -> std::path::PathBuf {
    let control = dir.path().join("control");
    std::fs::create_dir_all(control.join("workers")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(control.join("worker-control.fifo"))
            .status()
            .unwrap()
            .success()
    );
    control
}

#[cfg(unix)]
fn fixture_supervisor(
    dir: &TempDir,
) -> (
    briareus_ghidra::supervisor::Supervisor,
    std::path::PathBuf,
    std::path::PathBuf,
    std::fs::File,
) {
    use briareus_ghidra::supervisor::Supervisor;
    let control = fixture_control_directory(dir);
    let fifo = control.join("worker-control.fifo");
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .unwrap();
    let pid_path = control.join("workers/worker-0.pid");
    std::fs::write(&pid_path, "100\n").unwrap();
    (Supervisor::new(&control).unwrap(), pid_path, fifo, reader)
}

#[cfg(unix)]
async fn assert_unconfirmed_restart_is_uncertain(
    pool: &ProjectPool,
    supervisor: &briareus_ghidra::supervisor::Supervisor,
    id: &str,
    reader: &mut std::io::BufReader<std::fs::File>,
) {
    use std::io::BufRead;
    let result = pool
        .control_worker(
            briareus_ghidra::projects::WorkerControl {
                supervisor,
                index: 0,
                action: "recover",
                heap: None,
                timeout: Duration::from_millis(100),
            },
            None,
        )
        .await;
    assert!(matches!(result, Err(EngineError::OutcomeUnknown)));
    let mut command = String::new();
    reader.read_line(&mut command).unwrap();
    assert_eq!(command, "restart 0\n");
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "uncertain");
}

#[cfg(unix)]
fn simulate_verified_generation_change(
    state: &Arc<Fixture>,
    pid_path: &std::path::Path,
) -> tokio::task::JoinHandle<()> {
    let pid = pid_path.to_path_buf();
    let worker = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        *worker.project.lock().await = None;
        std::fs::write(pid, "101\n").unwrap();
    })
}

#[cfg(unix)]
async fn assert_new_pid_reconciles_exactly_once(
    pool: &ProjectPool,
    supervisor: &briareus_ghidra::supervisor::Supervisor,
    pid_path: &std::path::Path,
    state: &Arc<Fixture>,
) {
    let changed = simulate_verified_generation_change(state, pid_path);
    let result = pool
        .control_worker(
            briareus_ghidra::projects::WorkerControl {
                supervisor,
                index: 0,
                action: "recover",
                heap: None,
                timeout: Duration::from_secs(2),
            },
            None,
        )
        .await
        .unwrap();
    changed.await.unwrap();
    assert_eq!(result["recovered"], true);
    assert_eq!(result["pid"], 101);
}

#[cfg(unix)]
fn assert_supervisor_fifo_did_not_replay(fifo: &std::path::Path) {
    use std::{
        io::{BufRead, BufReader},
        os::unix::fs::OpenOptionsExt,
    };
    let mut reader = BufReader::new(
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fifo)
            .unwrap(),
    );
    let mut command = String::new();
    assert_eq!(
        reader.read_line(&mut command).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[cfg(unix)]
#[tokio::test]
async fn supervisor_requires_new_pid_before_releasing_project() {
    use std::io::BufReader;
    let (directory, state, pool, server) = setup(false).await;
    let (supervisor, pid_path, fifo, reader) = fixture_supervisor(&directory);
    let created = pool.create_project("sample", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    let mut reader = BufReader::new(reader);
    assert_unconfirmed_restart_is_uncertain(&pool, &supervisor, id, &mut reader).await;
    assert_new_pid_reconciles_exactly_once(&pool, &supervisor, &pid_path, &state).await;
    assert!(reader.buffer().is_empty());
    assert_supervisor_fifo_did_not_replay(&fifo);
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "available");
    server.abort();
}

#[cfg(unix)]
async fn restart_first(
    pool: &ProjectPool,
    supervisor: &briareus_ghidra::supervisor::Supervisor,
    timeout: Duration,
) -> Result<Value, EngineError> {
    pool.control_worker(
        briareus_ghidra::projects::WorkerControl {
            supervisor,
            index: 0,
            action: "recover",
            heap: None,
            timeout,
        },
        None,
    )
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn failed_manual_session_save_blocks_restart_before_supervisor_command() {
    let (dir, state, pool, server) = setup(false).await;
    let (supervisor, _pid, fifo, _reader) = fixture_supervisor(&dir);
    let created = pool.create_project("manual", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    state.fail_save.store(true, Ordering::SeqCst);
    let result = restart_first(&pool, &supervisor, Duration::from_secs(1)).await;
    assert!(matches!(result, Err(EngineError::Rejected(_))));
    assert_eq!(state.saves.load(Ordering::SeqCst), 1);
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "active");
    assert_supervisor_fifo_did_not_replay(&fifo);
    server.abort();
}

#[cfg(unix)]
async fn check_other_session(
    pool: &ProjectPool,
    target: &Value,
    second: &Value,
    gate: &SaveBarrier,
) {
    tokio::time::timeout(Duration::from_secs(2), gate.started.notified())
        .await
        .unwrap();
    assert!(
        pool.open_project(target["project_id"].as_str().unwrap())
            .await
            .is_err()
    );
    let id = second["project_id"].as_str().unwrap();
    assert_eq!(pool.open_project(id).await.unwrap()["project_id"], id);
    pool.close_project(id).await.unwrap();
    gate.resume.notify_one();
}

#[cfg(unix)]
async fn check_parallel_restart(
    pool: &ProjectPool,
    first: &Fixture,
    supervisor: briareus_ghidra::supervisor::Supervisor,
) {
    let target = pool.create_project("target", "").await.unwrap();
    let second = pool.create_project("other", "").await.unwrap();
    let gate = Arc::new(SaveBarrier::default());
    *first.paused_save.lock().await = Some(gate.clone());
    first.fail_save.store(true, Ordering::SeqCst);
    let copy = pool.clone();
    let restart =
        tokio::spawn(
            async move { restart_first(&copy, &supervisor, Duration::from_secs(2)).await },
        );
    check_other_session(pool, &target, &second, &gate).await;
    assert!(matches!(
        restart.await.unwrap(),
        Err(EngineError::Rejected(_))
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn restart_does_not_block_another_project_during_save() {
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, _, fifo, _reader) = fixture_supervisor(&dir);
    let first = lifecycle_fixture_state(dir.path().into(), false);
    let other = lifecycle_fixture_state(dir.path().into(), false);
    let (one, a) = fixture_engine(lifecycle_fixture_router(first.clone())).await;
    let (two, b) = fixture_engine(lifecycle_fixture_router(other)).await;
    let storage = ProjectStorage::new(dir.path()).unwrap();
    let pool = ProjectPool::connect_with_storage(vec![one, two], Some(storage))
        .await
        .unwrap();
    check_parallel_restart(&pool, &first, supervisor).await;
    assert_supervisor_fifo_did_not_replay(&fifo);
    a.abort();
    b.abort();
}

#[cfg(unix)]
async fn stale_restart(app: Router, worker: &Value) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("http://{address}/internal/ghidra/v1/restart");
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let body = json!({"worker_index":0,"project_id":worker["project_id"],"assignment_token":worker["assignment_token"]});
    let client = reqwest::Client::new();
    let request = client.post(url).json(&body).bearer_auth("test");
    let result = tokio::time::timeout(Duration::from_secs(2), request.send())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.status(), 409);
    server.abort();
}

#[cfg(unix)]
fn recovery_catalog() -> briareus_ghidra::catalog::LiveCatalog {
    use briareus_ghidra::catalog::{CatalogRuntime, LiveCatalog};
    let runtime = CatalogRuntime {
        management: true,
        supervisor: true,
        ..Default::default()
    };
    LiveCatalog::new(runtime.recovery_only(), runtime)
}

#[cfg(unix)]
fn restart_test_app(
    pool: &ProjectPool,
    supervisor: briareus_ghidra::supervisor::Supervisor,
) -> Router {
    let router = pool.restart_router(Some(supervisor), None, recovery_catalog());
    briareus_scheduler::protected_routes("test", router)
}

#[cfg(unix)]
#[tokio::test]
async fn stale_restart_does_not_touch_the_new_assignment() {
    let (dir, state, pool, server) = setup(false).await;
    let (supervisor, _pid, fifo, _reader) = fixture_supervisor(&dir);
    let app = restart_test_app(&pool, supervisor);
    let idle = pool.workers().await["workers"][0].clone();
    let a = pool.create_project("first", "").await.unwrap();
    let mut previous = pool.workers().await["workers"][0].clone();
    let first = a["project_id"].as_str().unwrap();
    pool.close_project(first).await.unwrap();
    let b = pool.create_project("second", "").await.unwrap();
    stale_restart(app.clone(), &idle).await;
    stale_restart(app.clone(), &previous).await;
    previous["project_id"] = b["project_id"].clone();
    stale_restart(app, &previous).await;
    assert_supervisor_fifo_did_not_replay(&fifo);
    assert_eq!(state.saves.load(Ordering::SeqCst), 0);
    assert_eq!(state.project.lock().await.as_deref(), Some("second"));
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn restart_rejects_a_new_reservation_and_a_lost_save_reply() {
    use briareus_ghidra::jobs::Jobs;
    let (dir, state, pool, server) = setup(false).await;
    let (supervisor, _pid, fifo, _reader) = fixture_supervisor(&dir);
    let journal = tempfile::tempdir().unwrap();
    let jobs = Jobs::open(journal.path(), None, false).unwrap();
    let router = pool.restart_router(Some(supervisor), Some(jobs.clone()), recovery_catalog());
    let app = briareus_scheduler::protected_routes("test", router);
    let result = pool.create_project("test", "").await.unwrap();
    let snapshot = pool.workers().await["workers"][0].clone();
    let id = result["project_id"].as_str().unwrap();
    let guard = jobs.reserve_idle_close(id).unwrap().unwrap();
    stale_restart(app.clone(), &snapshot).await;
    drop(guard);
    state.lose_save_reply.store(true, Ordering::SeqCst);
    assert_eq!(pool.shutdown_sessions().await["complete"], false);
    stale_restart(app, &snapshot).await;
    assert_supervisor_fifo_did_not_replay(&fifo);
    server.abort();
}
