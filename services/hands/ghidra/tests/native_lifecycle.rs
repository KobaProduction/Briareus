use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use briareus_ghidra::{
    engine::{Engine, EngineError},
    project_storage::ProjectStorage,
    projects::ProjectPool,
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
use tokio::sync::Mutex;

struct Fixture {
    root: PathBuf,
    project: Mutex<Option<String>>,
    creates: AtomicUsize,
    deletes: AtomicUsize,
    fail_delete: bool,
    fail_save: AtomicBool,
}

async fn fixture_get_project_info(State(s): State<Arc<Fixture>>) -> Json<Value> {
    let project = s.project.lock().await;
    Json(json!({"has_project":project.is_some(),"project_name":project.as_deref()}))
}

async fn fixture_get_storage_info(State(s): State<Arc<Fixture>>) -> Json<Value> {
    Json(json!({"project_root":{"path":s.root,"exists":true}}))
}

async fn fixture_create_project(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    s.creates.fetch_add(1, Ordering::SeqCst);
    let name = args["name"].as_str().unwrap();
    let parent = PathBuf::from(args["parentDir"].as_str().unwrap());
    std::fs::create_dir_all(&parent).unwrap();
    let path = parent.join(format!("{name}.gpr"));
    std::fs::write(&path, "marker").unwrap();
    std::fs::create_dir(parent.join(format!("{name}.rep"))).unwrap();
    *s.project.lock().await = Some(name.into());
    Json(json!({"success":true,"name":name,"project_path":path}))
}

async fn fixture_save_all_programs(State(s): State<Arc<Fixture>>) -> Json<Value> {
    let fail = s.fail_save.load(Ordering::SeqCst);
    Json(
        json!({"success":!fail,"saved_count":0,"errors":if fail{json!(["save failed"])}else{json!([])}}),
    )
}

async fn fixture_close_project(State(s): State<Arc<Fixture>>) -> Json<Value> {
    *s.project.lock().await = None;
    Json(json!({"success":true}))
}

async fn fixture_rename_project(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let source = PathBuf::from(args["projectPath"].as_str().unwrap());
    let name = args["newName"].as_str().unwrap();
    let dest = source.with_file_name(format!("{name}.gpr"));
    if !s.fail_delete {
        std::fs::rename(source.with_extension("rep"), dest.with_extension("rep")).unwrap();
        std::fs::rename(&source, &dest).unwrap();
    }
    Json(json!({"success":true,"name":name,"project_path":dest}))
}

async fn fixture_delete_project(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    s.deletes.fetch_add(1, Ordering::SeqCst);
    let marker = PathBuf::from(args["projectPath"].as_str().unwrap());
    std::fs::remove_file(&marker).unwrap();
    if !s.fail_delete {
        std::fs::remove_dir_all(marker.with_extension("rep")).unwrap();
    }
    Json(json!({"success":true,"deleted":marker}))
}

fn lifecycle_fixture_router(state: Arc<Fixture>) -> Router {
    Router::new()
        .route("/get_project_info", get(fixture_get_project_info))
        .route("/get_storage_info", get(fixture_get_storage_info))
        .route("/create_project", post(fixture_create_project))
        .route("/save_all_programs", get(fixture_save_all_programs))
        .route("/close_project", post(fixture_close_project))
        .route("/rename_project", post(fixture_rename_project))
        .route("/delete_project", post(fixture_delete_project))
        .with_state(state)
}

fn lifecycle_fixture_state(root: PathBuf, fail_delete: bool) -> Arc<Fixture> {
    Arc::new(Fixture {
        root,
        project: Mutex::new(None),
        creates: AtomicUsize::new(0),
        deletes: AtomicUsize::new(0),
        fail_delete,
        fail_save: AtomicBool::new(false),
    })
}

async fn lifecycle_fixture_pool(
    router: Router,
    root: &std::path::Path,
) -> (ProjectPool, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = Engine::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "",
        &[],
    )
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let storage = ProjectStorage::new(root).unwrap();
    let pool = ProjectPool::connect_with_storage(vec![engine], Some(storage))
        .await
        .unwrap();
    (pool, server)
}

async fn setup(
    fail_delete: bool,
) -> (
    TempDir,
    Arc<Fixture>,
    ProjectPool,
    tokio::task::JoinHandle<()>,
) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("projects");
    std::fs::create_dir(&root).unwrap();
    let state = lifecycle_fixture_state(root.clone(), fail_delete);
    let (pool, server) =
        lifecycle_fixture_pool(lifecycle_fixture_router(state.clone()), &root).await;
    (directory, state, pool, server)
}

#[tokio::test]
async fn orphaned_native_storage_cannot_be_overwritten() {
    let (_directory, state, pool, server) = setup(false).await;
    std::fs::create_dir(state.root.join("orphan.rep")).unwrap();
    let original = state.root.join("orphan.rep/keep");
    std::fs::write(&original, b"original").unwrap();
    assert!(pool.create_project("orphan", "").await.is_err());
    assert_eq!(std::fs::read(original).unwrap(), b"original");
    assert_eq!(state.creates.load(Ordering::SeqCst), 0);
    assert!(pool.create_project("escape", "../outside").await.is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&state.root, state.root.join("alias")).unwrap();
        assert!(pool.create_project("escape", "alias").await.is_err());
    }
    server.abort();
}

async fn reject_unsafe_names(pool: &ProjectPool, id: &str, dir: &std::path::Path) {
    std::fs::create_dir(dir.join("orphan.rep")).unwrap();
    std::fs::write(dir.join("marker.gpr"), "other").unwrap();
    for invalid in [
        "test-old",
        "orphan",
        "marker",
        "../outside",
        "other/sub",
        "bad.gpr",
        "",
    ] {
        assert!(pool.rename_project(id, invalid).await.is_err());
    }
}
async fn assert_renamed(pool: &ProjectPool, id: &str, dir: &std::path::Path) {
    let renamed = pool.rename_project(id, "test-new").await.unwrap();
    assert_eq!(renamed["previous_project_id"], id);
    let next = renamed["project_id"].as_str().unwrap();
    assert_ne!(id, next);
    assert_eq!(renamed["path"], dir.join("test-new.gpr").to_str().unwrap());
    assert_eq!(
        std::fs::read(dir.join("test-new.rep/keep")).unwrap(),
        b"saved"
    );
    assert!(pool.session_info(id).await.is_err());
    assert_eq!(
        pool.session_info(next).await.unwrap()["session"],
        "available"
    );
}
#[tokio::test]
async fn rename_checks_source_destination_and_replaces_the_route() {
    let (_directory, state, pool, server) = setup(false).await;
    let before = pool.create_project("test-old", "nested").await.unwrap();
    let id = before["project_id"].as_str().unwrap();
    let dir = state.root.join("nested");
    std::fs::write(dir.join("test-old.rep/keep"), "saved").unwrap();
    assert!(pool.rename_project(id, "test-new").await.is_err());
    pool.close_project(id).await.unwrap();
    reject_unsafe_names(&pool, id, &dir).await;
    assert_renamed(&pool, id, &dir).await;
    assert_eq!(state.deletes.load(Ordering::SeqCst), 0);
    server.abort();
}

#[tokio::test]
async fn rename_without_storage_readback_quarantines_the_worker() {
    let (_directory, _, pool, server) = setup(true).await;
    let before = pool.create_project("test-old", "").await.unwrap();
    let id = before["project_id"].as_str().unwrap();
    pool.close_project(id).await.unwrap();
    assert!(matches!(
        pool.rename_project(id, "test-new").await,
        Err(EngineError::OutcomeUnknown)
    ));
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "uncertain");
    server.abort();
}

#[tokio::test]
async fn create_duplicate_and_verified_delete() {
    let (_directory, state, pool, server) = setup(false).await;
    let created = pool.create_project("sample", "nested").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    assert_eq!(created["session"], "active");
    assert!(pool.create_project("sample", "nested").await.is_err());
    assert_eq!(state.creates.load(Ordering::SeqCst), 1);
    assert_eq!(pool.delete_project(id).await.unwrap()["deleted"], true);
    assert_eq!(state.deletes.load(Ordering::SeqCst), 1);
    assert!(!state.root.join("nested/sample.gpr").exists());
    assert!(!state.root.join("nested/sample.rep").exists());
    assert!(pool.session_info(id).await.is_err());
    server.abort();
}

#[tokio::test]
async fn native_delete_success_without_storage_postcondition_is_uncertain() {
    let (_directory, state, pool, server) = setup(true).await;
    let created = pool.create_project("sample", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    assert!(matches!(
        pool.delete_project(id).await,
        Err(EngineError::OutcomeUnknown)
    ));
    assert!(state.root.join("sample.rep").exists());
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "uncertain");
    assert!(pool.create_project("next", "").await.is_err());
    assert_eq!(state.creates.load(Ordering::SeqCst), 1);
    server.abort();
}

#[cfg(unix)]
fn fixture_control_directory(dir: &TempDir) -> std::path::PathBuf {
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
        .control_worker(briareus_ghidra::projects::WorkerControl {
            supervisor,
            index: 0,
            action: "recover",
            heap: None,
            timeout: Duration::from_millis(100),
        })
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
        .control_worker(briareus_ghidra::projects::WorkerControl {
            supervisor,
            index: 0,
            action: "recover",
            heap: None,
            timeout: Duration::from_secs(2),
        })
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

#[test]
fn existing_idle_settings_are_preserved_and_update_is_atomic() {
    use briareus_ghidra::session_settings::SessionSettings;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("project_session_settings.json");
    std::fs::write(&file, br#"{"idle_timeout_seconds":17.5}"#).unwrap();
    let settings = SessionSettings::open(dir.path(), 900.0).unwrap();
    assert_eq!(settings.get().unwrap()["idle_timeout_seconds"], 17.5);
    assert!(settings.set(f64::NAN).is_err());
    assert_eq!(settings.set(0.0).unwrap()["auto_release_enabled"], false);
    assert_eq!(
        SessionSettings::open(dir.path(), 900.0)
            .unwrap()
            .timeout()
            .unwrap(),
        Duration::ZERO
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn idle_release_saves_and_releases_only_expired_sessions() {
    let (_directory, _state, pool, server) = setup(false).await;
    let created = pool.create_project("sample", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    assert_eq!(pool.release_idle(Duration::ZERO).await, 0);
    assert_eq!(pool.release_idle(Duration::from_secs(3600)).await, 0);
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert_eq!(pool.release_idle(Duration::from_millis(1)).await, 1);
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "available");
    server.abort();
}

#[tokio::test]
async fn idle_release_does_not_close_when_native_save_fails() {
    let (_directory, state, pool, server) = setup(false).await;
    let created = pool.create_project("sample", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    state.fail_save.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert_eq!(pool.release_idle(Duration::from_millis(1)).await, 0);
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "active");
    assert_eq!(state.project.lock().await.as_deref(), Some("sample"));
    state.fail_save.store(false, Ordering::SeqCst);
    assert_eq!(pool.release_idle(Duration::from_millis(1)).await, 1);
    server.abort();
}

#[tokio::test]
async fn graceful_shutdown_saves_known_sessions_without_closing_failed_save() {
    let (_directory, state, pool, server) = setup(false).await;
    let created = pool.create_project("sample", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    state.fail_save.store(true, Ordering::SeqCst);
    assert_eq!(pool.shutdown_sessions().await["complete"], false);
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "active");
    state.fail_save.store(false, Ordering::SeqCst);
    assert_eq!(pool.shutdown_sessions().await["complete"], true);
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "available");
    server.abort();
}

#[tokio::test]
async fn expired_shutdown_budget_never_claims_an_active_project_was_saved() {
    let (_directory, state, pool, server) = setup(false).await;
    let created = pool.create_project("sample", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    let receipt = pool
        .shutdown_sessions_until(tokio::time::Instant::now())
        .await;
    assert_eq!(receipt["complete"], false);
    assert_eq!(
        receipt["incomplete"][0]["reason"],
        "shutdown_deadline_exceeded"
    );
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "active");
    assert_eq!(state.project.lock().await.as_deref(), Some("sample"));
    server.abort();
}

type RejectionGate = Arc<Mutex<&'static str>>;
fn reject_full(request: &axum::extract::Request) -> axum::response::Response {
    use axum::response::IntoResponse;
    let id = request.headers()["x-ghidra-operation-id"].clone();
    let mut reply = (axum::http::StatusCode::TOO_MANY_REQUESTS, Json(json!({}))).into_response();
    reply.headers_mut().insert("x-ghidra-operation-id", id);
    reply
        .headers_mut()
        .insert("x-ghidra-operation-state", "queue_full".parse().unwrap());

    reply
}
fn rejecting_router(state: Arc<Fixture>, gate: RejectionGate) -> Router {
    use axum::{
        extract::Request,
        middleware::{Next, from_fn},
    };
    lifecycle_fixture_router(state).layer(from_fn(move |request: Request, next: Next| {
        let gate = gate.clone();
        async move {
            if request.uri().path() == *gate.lock().await {
                return reject_full(&request);
            }
            next.run(request).await
        }
    }))
}
async fn assert_save_rejected(pool: &ProjectPool, id: &str) {
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert_eq!(pool.release_idle(Duration::from_millis(1)).await, 0);
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "active");
}
async fn retry_project(pool: &ProjectPool, refuse: &RejectionGate) -> String {
    assert!(matches!(
        pool.create_project("sample", "").await,
        Err(EngineError::Queue("queue_full"))
    ));
    *refuse.lock().await = "/save_all_programs";
    let created = pool.create_project("sample", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    assert_save_rejected(pool, id).await;
    *refuse.lock().await = "/close_project";
    assert!(matches!(
        pool.close_project(id).await,
        Err(EngineError::Queue("queue_full"))
    ));
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "active");
    id.to_owned()
}
async fn retry_storage(pool: &ProjectPool, refuse: &RejectionGate, id: &str) {
    *refuse.lock().await = "/rename_project";

    pool.close_project(id).await.unwrap();
    assert!(matches!(
        pool.rename_project(id, "changed").await,
        Err(EngineError::Queue("queue_full"))
    ));
    *refuse.lock().await = "";
    let renamed = pool.rename_project(id, "changed").await.unwrap();
    let next = renamed["project_id"].as_str().unwrap();
    *refuse.lock().await = "/delete_project";
    assert!(matches!(
        pool.delete_project(next).await,
        Err(EngineError::Queue("queue_full"))
    ));
    *refuse.lock().await = "";
    pool.delete_project(next).await.unwrap();
}
#[tokio::test]
async fn queue_rejections_allow_lifecycle_retry_without_recovery() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("projects");
    std::fs::create_dir(&root).unwrap();
    let state = lifecycle_fixture_state(root.clone(), false);
    let refuse = Arc::new(Mutex::new("/create_project"));

    let router = rejecting_router(state, refuse.clone());
    let (pool, server) = lifecycle_fixture_pool(router, &root).await;

    let id = retry_project(&pool, &refuse).await;
    retry_storage(&pool, &refuse, &id).await;
    server.abort();
}
