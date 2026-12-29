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

async fn fixture(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

async fn pool(url: &str) -> ProjectPool {
    let engine = Engine::new(url, "", &[]).unwrap();
    ProjectPool::connect(vec![engine]).await.unwrap()
}

async fn activate(pool: &ProjectPool) -> String {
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
