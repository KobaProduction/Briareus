use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use briareus_analyzer_g::{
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
    let state = Arc::new(Fixture {
        root: root.clone(),
        project: Mutex::new(None),
        creates: AtomicUsize::new(0),
        deletes: AtomicUsize::new(0),
        fail_delete,
        fail_save: AtomicBool::new(false),
    });
    let router = Router::new()
        .route(
            "/get_project_info",
            get(|State(s): State<Arc<Fixture>>| async move {
                let project = s.project.lock().await;
                Json(json!({"has_project":project.is_some(),"project_name":project.as_deref()}))
            }),
        )
        .route(
            "/get_storage_info",
            get(|State(s): State<Arc<Fixture>>| async move {
                Json(json!({"project_root":{"path":s.root,"exists":true}}))
            }),
        )
        .route(
            "/create_project",
            post(
                |State(s): State<Arc<Fixture>>, Json(args): Json<Value>| async move {
                    s.creates.fetch_add(1, Ordering::SeqCst);
                    let name = args["name"].as_str().unwrap();
                    let parent = PathBuf::from(args["parentDir"].as_str().unwrap());
                    std::fs::create_dir_all(&parent).unwrap();
                    let path = parent.join(format!("{name}.gpr"));
                    std::fs::write(&path, "marker").unwrap();
                    std::fs::create_dir(parent.join(format!("{name}.rep"))).unwrap();
                    *s.project.lock().await = Some(name.into());
                    Json(json!({"success":true,"name":name,"project_path":path}))
                },
            ),
        )
        .route(
            "/save_all_programs",
            get(|State(s):State<Arc<Fixture>>| async move {
                let fail=s.fail_save.load(Ordering::SeqCst);
                Json(json!({"success":!fail,"saved_count":0,"errors":if fail{json!(["save failed"])}else{json!([])}}))
            }),
        )
        .route(
            "/close_project",
            post(|State(s): State<Arc<Fixture>>| async move {
                *s.project.lock().await = None;
                Json(json!({"success":true}))
            }),
        )
        .route(
            "/delete_project",
            post(
                |State(s): State<Arc<Fixture>>, Json(args): Json<Value>| async move {
                    s.deletes.fetch_add(1, Ordering::SeqCst);
                    let marker = PathBuf::from(args["projectPath"].as_str().unwrap());
                    std::fs::remove_file(&marker).unwrap();
                    if !s.fail_delete {
                        std::fs::remove_dir_all(marker.with_extension("rep")).unwrap();
                    }
                    Json(json!({"success":true,"deleted":marker}))
                },
            ),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = Engine::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "",
        &[],
    )
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let storage = ProjectStorage::new(&root).unwrap();
    let pool = ProjectPool::connect_with_storage(vec![engine], Some(storage))
        .await
        .unwrap();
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
#[tokio::test]
async fn supervisor_requires_new_pid_before_releasing_project() {
    use briareus_analyzer_g::supervisor::Supervisor;
    use std::{
        io::{BufRead, BufReader},
        process::Command,
    };
    let (directory, state, pool, server) = setup(false).await;
    let control = directory.path().join("control");
    std::fs::create_dir_all(control.join("workers")).unwrap();
    let fifo = control.join("worker-control.fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo)
        .unwrap();
    let pid_path = control.join("workers/worker-0.pid");
    std::fs::write(&pid_path, "100\n").unwrap();
    let supervisor = Supervisor::new(&control).unwrap();
    let created = pool.create_project("sample", "").await.unwrap();
    let id = created["project_id"].as_str().unwrap();
    // Simulate supervisor consuming a command but not changing generation.
    let mut reader = BufReader::new(reader);
    let result = pool
        .control_worker(&supervisor, 0, "recover", None, Duration::from_millis(100))
        .await;
    assert!(matches!(result, Err(EngineError::OutcomeUnknown)));
    let mut command = String::new();
    reader.read_line(&mut command).unwrap();
    assert_eq!(command, "restart 0\n");
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "uncertain");
    let new_pid = pid_path.clone();
    let worker = state.clone();
    let supervisor_fixture = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        *worker.project.lock().await = None;
        std::fs::write(new_pid, "101\n").unwrap();
    });
    let result = pool
        .control_worker(&supervisor, 0, "recover", None, Duration::from_secs(2))
        .await
        .unwrap();
    supervisor_fixture.await.unwrap();
    assert_eq!(result["recovered"], true);
    assert_eq!(result["pid"], 101);
    // Reconciliation is not a second restart command.
    use std::os::unix::fs::OpenOptionsExt;
    assert!(reader.buffer().is_empty());
    let mut check = BufReader::new(
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap(),
    );
    command.clear();
    let error = check.read_line(&mut command).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);

    assert_eq!(pool.session_info(id).await.unwrap()["session"], "available");
    server.abort();
}

#[test]
fn existing_idle_settings_are_preserved_and_update_is_atomic() {
    use briareus_analyzer_g::session_settings::SessionSettings;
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
