use super::*;
use crate::{dispatch::NativeRequest, session_settings::SessionSettings};
use axum::{
    Json, Router,
    routing::{get, post},
};

fn routes() -> Router {
    Router::new()
        .route(
            "/get_project_info",
            get(|| async { Json(json!({"has_project":false})) }),
        )
        .route(
            "/list_open_programs",
            get(|| async { Json(json!({"programs":[{"name":"only","path":"/only"}]})) }),
        )
        .route(
            "/save_program",
            get(|| async { Json(json!({"program":"only","success":true})) }),
        )
        // Any redundant /save_all_programs is an error, the route is absent.
        .route(
            "/close_program",
            post(|| async { Json(json!({"closed_count":1})) }),
        )
}

pub(super) async fn fixture(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

pub(super) async fn pool(url: &str) -> ProjectPool {
    let engine = Engine::new(url, "", &[]).unwrap();
    ProjectPool::connect(vec![engine]).await.unwrap()
}

pub(super) async fn activate(pool: &ProjectPool) -> String {
    let project = Project {
        name: "fixture".into(),
        path: "/test/fixture.gpr".into(),
    };
    let id = project.id().unwrap();
    *pool.workers[0].state.lock().await = Slot::Active(project.clone());
    let mut routes = pool.routes.lock().await;
    routes.assignments.insert(id.clone(), 0);
    routes.records.insert(id.clone(), project);
    pool.activity.opened(&id);
    id
}

#[tokio::test]
async fn managed_save_of_only_program_does_not_save_again_on_close() {
    let (url, server) = fixture(routes()).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    let mut lease = pool.lease_for(&id, true).await.unwrap();
    pool.saves.touch(&id);
    let save = NativeRequest::scoped(
        Method::GET,
        "/save_program",
        &[("program", "only")],
        None,
        MANAGEMENT_TIMEOUT,
    );
    lease.job_request(&save).await.unwrap();
    assert!(pool.saves.generation(&id).is_none());
    let close = close_request();
    lease.job_request(&close).await.unwrap();
    server.abort();
}

#[tokio::test]
async fn local_policy_keeps_idle_settings_without_the_queue() {
    let (url, worker) = fixture(routes()).await;
    let pool = pool(&url).await;
    let dir = tempfile::tempdir().unwrap();
    let settings = SessionSettings::open(dir.path(), 900.).unwrap();
    assert!(pool.settings.set(settings).is_ok());
    let app = briareus_scheduler::protected_routes("fixture", pool.policy_router());
    let (base, server) = fixture(app).await;
    for (enabled, status) in [(true, 422), (false, 200)] {
        let reply = update(&base, enabled).await;
        assert_eq!(reply.status(), status);
        if !enabled {
            let value = reply.json::<Value>().await.unwrap();
            assert_eq!(value["autosave_available"], false);
            assert_eq!(value["idle_timeout_seconds"], 120.);
        }
    }
    server.abort();
    worker.abort();
}

fn close_request() -> NativeRequest {
    NativeRequest::scoped(
        Method::POST,
        "/close_program",
        &[],
        None,
        MANAGEMENT_TIMEOUT,
    )
}

#[tokio::test]
async fn immediate_save_all_consumes_the_pending_save() {
    let app = routes().route(
        "/save_all_programs",
        get(|| async { Json(json!({"success":true,"errors":[]})) }),
    );
    let (url, server) = fixture(app).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    pool.saves.touch(&id);
    let query = BTreeMap::new();
    let call = ProjectCall::get("/save_all_programs", &query, MANAGEMENT_TIMEOUT);
    pool.call(&id, call).await.unwrap();
    assert!(pool.saves.generation(&id).is_none());
    server.abort();
}

async fn update(base: &str, enabled: bool) -> reqwest::Response {
    let body = json!({"revision":0,"idle_timeout_seconds":120,"policy":{
        "autosave_enabled":enabled,"autosave_delay_seconds":5,"max_open_projects":1}});
    reqwest::Client::new()
        .put(format!("{base}/internal/ghidra/v1/project-policy"))
        .bearer_auth("fixture")
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn disable_with_project_open_requires_a_confirmed_save() {
    let app = routes().route(
        "/save_all_programs",
        get(|| async { Json(json!({"success":true})) }),
    );
    let (url, server) = fixture(app).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    pool.saves.touch(&id);
    let policy = WorkerPolicy {
        enabled: false,
        close: false,
    };
    pool.set_worker_enabled(0, policy).await.unwrap();
    assert!(pool.saves.generation(&id).is_none());
    assert_eq!(pool.session_info(&id).await.unwrap()["session"], "active");
    assert!(!pool.workers[0].enabled.load(Ordering::Acquire));
    server.abort();
}

#[tokio::test]
async fn worker_stays_enabled_when_pending_save_fails() {
    let app = routes().route(
        "/save_all_programs",
        get(|| async { Json(json!({"success":false})) }),
    );
    let (url, server) = fixture(app).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    pool.saves.touch(&id);
    let policy = WorkerPolicy {
        enabled: false,
        close: false,
    };
    assert!(pool.set_worker_enabled(0, policy).await.is_err());
    assert!(pool.saves.generation(&id).is_some());
    assert!(pool.workers[0].enabled.load(Ordering::Acquire));
    server.abort();
}

#[tokio::test]
async fn explicit_save_refusal_before_release_keeps_usable_session() {
    let app = routes().route(
        "/close_project",
        post(|| async {
            Json(json!({"error":"Project remains open: program save failed: private_fixture"}))
        }),
    );
    let (url, server) = fixture(app).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    let failure = pool.release_after_calls(&id).await.unwrap_err();
    assert!(matches!(failure, EngineError::Rejected(_)));
    assert!(!failure.to_string().contains("private_fixture"));
    assert!(pool.lease(&id).await.is_ok());
    server.abort();
}

#[tokio::test]
async fn busy_restart_waits_without_holding_the_allocation_lock() {
    let (url, server) = fixture(routes()).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    let worker = &pool.workers[0];
    let lease = pool.lease(&id).await.unwrap();
    let before = worker.assignment_token("busy");
    let mut lock = std::pin::pin!(worker.restart_slot(true));
    tokio::select! {
        _ = &mut lock => panic!("interrupted an active command"),
        _ = tokio::time::sleep(Duration::from_millis(10))=>{}
    }
    assert!(pool.lifecycle().is_ok());
    drop(lease);
    assert!(lock.await.is_ok());
    assert_eq!(before, worker.assignment_token("active"));
    worker.rebind();
    assert_ne!(before, worker.assignment_token("active"));
    server.abort();
}

#[tokio::test]
async fn stale_analysis_request_cannot_enter_the_next_session() {
    let (url, server) = fixture(routes()).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    let generation = pool.activity.generation(&id);
    pool.activity.opened(&id);
    let root = tempfile::tempdir().unwrap();
    let jobs = crate::jobs::Jobs::open(root.path(), None, false).unwrap();
    let spec = json!({"job_id":uuid::Uuid::new_v4(),"project_id":id});
    let job = serde_json::from_value(spec).unwrap();
    let result = jobs
        .start_analysis_in_session(&pool, job, None, generation)
        .await;
    assert!(matches!(result, Err(EngineError::CallerRejected(_))));
    assert!(jobs.reserve_idle_close(&id).unwrap().is_some());
    server.abort();
}

async fn queue_analysis(pool: &ProjectPool, jobs: &crate::jobs::Jobs, id: &str) -> String {
    let job_id = uuid::Uuid::new_v4().to_string();
    let spec = json!({"job_id":job_id,"project_id":id});
    let job = serde_json::from_value(spec).unwrap();
    let generation = pool.activity.generation(id);
    let accepted = jobs
        .start_analysis_in_session(pool, job, None, generation)
        .await
        .unwrap();
    assert_eq!(accepted["state"], "accepted");
    job_id
}

async fn terminal_job(jobs: &crate::jobs::Jobs, job: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let status = jobs.status(job).unwrap();
            if status["terminal"] == true {
                return status;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn queued_analysis_checks_the_actual_lease_before_dispatch() {
    let (url, server) = fixture(routes()).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    let root = tempfile::tempdir().unwrap();
    let jobs = crate::jobs::Jobs::open(root.path(), None, false).unwrap();
    let slot = pool.workers[0].state.lock().await;
    let job_id = queue_analysis(&pool, &jobs, &id).await;
    pool.activity.opened(&id);
    drop(slot);
    let status = terminal_job(&jobs, &job_id).await;
    assert_eq!(status["state"], "failed");
    assert!(status["started_at_ms"].is_null());
    server.abort();
}

async fn assert_release_waits(pool: &ProjectPool, id: &str) {
    let lease = pool.lease(id).await.unwrap();
    let mut release = std::pin::pin!(pool.release_after_calls(id));
    tokio::select! {
        outcome = &mut release => panic!("released active call: {outcome:?}"),
        _ = tokio::time::sleep(Duration::from_millis(10)) => {}
    }
    assert!(pool.lifecycle().is_ok());
    assert!(matches!(
        pool.lease(id).await,
        Err(EngineError::CallerRejected(_))
    ));
    drop(lease);
    assert_eq!(release.await.unwrap()["closed"], true);
}

#[tokio::test]
async fn release_drains_only_current_worker_and_closes_once() {
    let app = routes().route(
        "/close_project",
        post(|| async { Json(json!({"success":true})) }),
    );
    let (url, server) = fixture(app).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    assert!(pool.release_checked(&id, Some("stale")).await.is_err());
    assert_release_waits(&pool, &id).await;
    assert_eq!(
        pool.release_after_calls(&id).await.unwrap()["released"],
        false
    );
    assert!(pool.workers[0].releasing.try_lock().is_ok());
    server.abort();
}

#[tokio::test]
async fn release_preserves_project_with_queued_call() {
    let (url, server) = fixture(routes()).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    let waiting = Waiting::new(&pool.workers[0].queued).unwrap();
    assert!(matches!(
        pool.close_project(&id).await,
        Err(EngineError::CallerRejected(_))
    ));
    assert!(pool.routes.lock().await.assignments.contains_key(&id));
    drop(waiting);
    server.abort();
}

#[tokio::test]
async fn mcp_restart_without_panel_token_requires_queue_and_job_reservation() {
    let (url, server) = fixture(routes()).await;
    let pool = pool(&url).await;
    let id = activate(&pool).await;
    let state = pool.workers[0].state.lock().await;
    let waiting = Waiting::new(&pool.workers[0].queued).unwrap();
    assert!(pool.reserve_restart(0, None, None, &state).await.is_err());
    drop(waiting);
    check_reservation(&pool, &id, &state).await;
    server.abort();
}

async fn check_reservation(pool: &ProjectPool, id: &str, state: &Slot) {
    let dir = tempfile::tempdir().unwrap();
    let jobs = crate::jobs::Jobs::open(dir.path(), None, false).unwrap();
    let reservation = jobs.reserve_idle_close(id).unwrap().unwrap();
    assert!(
        pool.reserve_restart(0, None, Some(&jobs), state)
            .await
            .is_err()
    );
    drop(reservation);
    let guard = pool
        .reserve_restart(0, None, Some(&jobs), state)
        .await
        .unwrap();
    assert!(guard.is_some());
    assert!(jobs.reserve_idle_close(id).unwrap().is_none());
}
