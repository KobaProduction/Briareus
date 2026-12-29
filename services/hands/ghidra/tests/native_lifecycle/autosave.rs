use super::*;
use briareus_ghidra::{projects::ProjectCall, scheduling, session_settings::SessionSettings};
use reqwest::{Client, Method};
use tokio::time::{sleep, timeout};

pub(super) async fn send(pool: &ProjectPool, id: &str, path: &str) -> Value {
    let query = std::collections::BTreeMap::from([("program".into(), "demo".into())]);
    let call = ProjectCall {
        method: if path == "/set_comment" {
            Method::POST
        } else {
            Method::GET
        },
        path,
        query: &query,
        body: None,
        timeout: Duration::from_secs(3),
    };
    pool.call(id, call).await.unwrap()
}

async fn wait_save(pool: &ProjectPool, id: &str) {
    timeout(Duration::from_secs(8), async {
        while pool.session_info(id).await.unwrap()["autosave_pending"] == true {
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap()
}

async fn check_debounce(pool: &ProjectPool, id: &str, state: &Fixture) {
    send(pool, id, "/get_project_info").await;
    assert_eq!(
        pool.session_info(id).await.unwrap()["autosave_pending"],
        false
    );
    send(pool, id, "/set_comment").await;
    assert_eq!(
        pool.session_info(id).await.unwrap()["autosave_pending"],
        true
    );
    sleep(Duration::from_millis(600)).await;
    check_receipts(pool, id).await;
    sleep(Duration::from_millis(600)).await;
    assert_eq!(state.saves.load(Ordering::SeqCst), 0);
    wait_save(pool, id).await;
    assert_eq!(state.saves.load(Ordering::SeqCst), 1);
}

async fn check_receipts(pool: &ProjectPool, id: &str) {
    for path in ["/save_program", "/save_all_programs"] {
        let reply = send(pool, id, path).await;
        assert_eq!(reply["queued"], true);
        assert_eq!(reply["saved"], false);
        assert_eq!(reply["coalesced"], true);
        assert!(
            reply["message"]
                .as_str()
                .unwrap()
                .contains("Do not call save again")
        );
    }
}

async fn check_automatic(pool: &ProjectPool, id: &str, state: &Fixture) {
    let response = send(pool, id, "/set_comment").await;
    let generation = &response["autosave"]["session_generation"];
    assert!(generation.is_string());
    wait_save(pool, id).await;
    assert_eq!(
        pool.session_info(id).await.unwrap()["session_generation"],
        *generation
    );
    assert_eq!(state.saves.load(Ordering::SeqCst), 2);
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "active");
}

async fn check_close(pool: &ProjectPool, id: &str, state: &Fixture) {
    send(pool, id, "/set_comment").await;
    state.fail_save.store(true, Ordering::SeqCst);
    assert!(pool.close_project(id).await.is_err());
    let info = pool.session_info(id).await.unwrap();
    assert_eq!(info["session"], "active");
    assert_eq!(info["autosave_pending"], true);
    state.fail_save.store(false, Ordering::SeqCst);
    pool.close_project(id).await.unwrap();
    assert_eq!(
        pool.session_info(id).await.unwrap()["autosave_pending"],
        false
    );
}

async fn check_disable(
    pool: &ProjectPool,
    id: &str,
    settings: &SessionSettings,
    queue: &briareus_scheduler::Queue,
) {
    let mut policy = settings.policy().unwrap();
    policy.autosave_delay_seconds = 60;
    settings.update(0., Some((1, policy))).unwrap();
    send(pool, id, "/set_comment").await;
    check_manual_controls(pool, id, queue).await;
    policy.autosave_enabled = false;
    settings.update(0., Some((2, policy))).unwrap();
    wait_save(pool, id).await;
    let reply = send(pool, id, "/save_program").await;
    assert_eq!(reply["success"], true);
    assert!(reply.get("queued").is_none());
    policy.autosave_enabled = true;
    settings.update(0., Some((3, policy))).unwrap();
}

async fn configure(pool: &ProjectPool, schedule: &scheduling::Schedule) {
    let app = briareus_scheduler::router_with_owner_routes(
        schedule.queue.clone(),
        "test",
        pool.policy_router(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("http://{address}/internal/ghidra/v1/project-policy");
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = Client::new();
    assert_eq!(client.get(&url).send().await.unwrap().status(), 401);
    let response = client.get(&url).bearer_auth("test").send().await.unwrap();
    let settings = response.json::<Value>().await.unwrap();
    assert_eq!(settings["worker_count"], 1);
    assert_eq!(settings["policy"]["autosave_enabled"], false);
    check_updates(&client, &url).await;
    server.abort();
}

async fn check_updates(client: &Client, url: &str) {
    for (limit, status) in [(2, 422), (1, 200), (1, 409)] {
        let body = json!({"revision":0,"idle_timeout_seconds":0,"policy":{
            "max_open_projects":limit,"autosave_enabled":true,"autosave_delay_seconds":1}});
        let reply = client
            .put(url)
            .bearer_auth("test")
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), status);
    }
}

async fn check_limit(pool: &ProjectPool, id: &str) {
    pool.open_project(id).await.unwrap();
    let refused = pool.create_project("extra", "").await.unwrap_err();
    assert!(matches!(refused,EngineError::CallerRejected(message) if message.contains("limit")));
}

async fn start(pool: &ProjectPool, settings: &SessionSettings) -> scheduling::Schedule {
    scheduling::start(pool, Some(settings), Arc::new(|_, _| {}), None)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn scheduler_pg_autosave() {
    super::scheduler::assert_test_database();
    let (dir, state, pool, server) = setup(false).await;
    let settings = SessionSettings::open(dir.path(), 0.).unwrap();
    let schedule = start(&pool, &settings).await;
    configure(&pool, &schedule).await;
    let project = pool.create_project("autosave", "").await.unwrap();
    let id = project["project_id"].as_str().unwrap();
    check_limit(&pool, id).await;
    check_bad_selectors(&pool, id, &schedule.queue).await;
    check_debounce(&pool, id, &state).await;
    check_automatic(&pool, id, &state).await;
    check_disable(&pool, id, &settings, &schedule.queue).await;
    check_close(&pool, id, &state).await;
    schedule.shutdown().await;
    scheduling::settle(&pool).await.unwrap();
    server.abort();
}

async fn check_bad_selectors(pool: &ProjectPool, id: &str, q: &briareus_scheduler::Queue) {
    for selector in ["missing", "same", ""] {
        let query = std::collections::BTreeMap::from([("program".into(), selector.into())]);
        let call = ProjectCall::get("/save_program", &query, Duration::from_secs(3));
        assert!(matches!(
            pool.call(id, call).await,
            Err(EngineError::Invalid(_))
        ));
    }
    assert!(q.scoped_job("autosave", id).await.unwrap().is_none());
}

async fn check_manual_controls(pool: &ProjectPool, id: &str, q: &briareus_scheduler::Queue) {
    use briareus_scheduler::{Action, Plan};
    let read = || async { q.scoped_job("autosave", id).await.unwrap().unwrap() };
    let job = read().await;
    assert!(job.active());
    q.act(&job.id, job.revision, Action::Cancel).await.unwrap();
    check_terminal_status(pool, id, "cancelled").await;
    send(pool, id, "/save_program").await;
    let next = read().await;
    assert!(next.active());
    let action = Action::Edit {
        plan: Plan::Idle { seconds: 86400 },
    };
    q.act(&next.id, next.revision, action).await.unwrap();
    assert!(read().await.custom());
}

async fn check_terminal_status(pool: &ProjectPool, id: &str, status: &str) {
    let session = pool.session_info(id).await.unwrap();
    assert_eq!(session["autosave_status"], status);
    assert_eq!(session["autosave_pending"], false);
    let rows = pool.list_projects("", "").await.unwrap();
    assert_eq!(rows["workers"][0]["autosave_status"], status);
}

#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn scheduler_pg_unconfirmed_autosave() {
    super::scheduler::assert_test_database();
    let (dir, state, pool, server) = setup(false).await;
    let settings = SessionSettings::open(dir.path(), 0.).unwrap();
    let schedule = start(&pool, &settings).await;
    configure(&pool, &schedule).await;
    let project = pool.create_project("unconfirmed", "").await.unwrap();
    let id = project["project_id"].as_str().unwrap();
    state.lose_save_reply.store(true, Ordering::SeqCst);
    send(&pool, id, "/set_comment").await;
    wait_save(&pool, id).await;
    check_terminal_status(&pool, id, "failed").await;
    assert_eq!(state.saves.load(Ordering::SeqCst), 1);
    schedule.shutdown().await;
    server.abort();
}

async fn disable_after_dispatch(gate: Arc<SaveBarrier>, settings: &SessionSettings) {
    timeout(Duration::from_secs(2), gate.started.notified())
        .await
        .unwrap();
    let mut policy = settings.policy().unwrap();
    policy.autosave_enabled = false;
    settings.update(0., Some((1, policy))).unwrap();
    gate.resume.notify_one();
}

async fn disable_in_flight(
    pool: &ProjectPool,
    id: &str,
    state: &Fixture,
    settings: &SessionSettings,
) {
    let gate = Arc::new(SaveBarrier::default());
    *state.paused_edit.lock().await = Some(gate.clone());
    let change = send(pool, id, "/set_comment");
    let disable = disable_after_dispatch(gate, settings);
    let (reply, ()) = tokio::join!(change, disable);
    assert_eq!(reply["autosave"]["queued"], true);
    wait_save(pool, id).await;
    assert_eq!(state.saves.load(Ordering::SeqCst), 1);
    let next = send(pool, id, "/set_comment").await;
    assert_eq!(next["autosave"]["enabled"], false);
    assert_eq!(
        next["autosave"]["session_generation"],
        reply["autosave"]["session_generation"]
    );
}

#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn scheduler_pg_disable_during_edit() {
    super::scheduler::assert_test_database();
    let (dir, state, pool, server) = setup(false).await;
    let settings = SessionSettings::open(dir.path(), 0.).unwrap();
    let schedule = start(&pool, &settings).await;
    configure(&pool, &schedule).await;
    let project = pool.create_project("drain", "").await.unwrap();
    let id = project["project_id"].as_str().unwrap();
    disable_in_flight(&pool, id, &state, &settings).await;
    schedule.shutdown().await;
    server.abort();
}

async fn delayed_shutdown(schedule: scheduling::Schedule, gate: Arc<SaveBarrier>) {
    timeout(Duration::from_secs(8), gate.started.notified())
        .await
        .unwrap();
    let mut shutdown = tokio::spawn(schedule.shutdown());
    assert!(
        timeout(Duration::from_millis(5250), &mut shutdown)
            .await
            .is_err()
    );
    gate.resume.notify_one();
    timeout(Duration::from_secs(4), shutdown)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn scheduler_pg_shutdown_waits_for_native_save() {
    super::scheduler::assert_test_database();
    let (dir, state, pool, server) = setup(false).await;
    let settings = SessionSettings::open(dir.path(), 0.).unwrap();
    let schedule = start(&pool, &settings).await;
    configure(&pool, &schedule).await;
    let project = pool.create_project("shutdown", "").await.unwrap();
    let id = project["project_id"].as_str().unwrap();
    let gate = Arc::new(SaveBarrier::default());
    *state.paused_save.lock().await = Some(gate.clone());
    send(&pool, id, "/set_comment").await;
    delayed_shutdown(schedule, gate).await;
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "active");
    assert_eq!(state.saves.load(Ordering::SeqCst), 1);
    pool.close_project(id).await.unwrap();
    server.abort();
}
