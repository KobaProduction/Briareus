use super::*;
use briareus_scheduler::{Action as Command, Job, Worker, now};

static COOKIE_QUEUE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
fn isolated_pg() {
    assert_eq!(std::env::var("POSTGRES_HOST").unwrap(), "127.0.0.1");
    assert_eq!(
        std::env::var("POSTGRES_DATABASE").unwrap(),
        "briareus_scheduler_test"
    );
}

async fn wait_until(browser: &Browser, job: &Job, expected: &str, revisions: i64) {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let current = scheduled(browser, &job.resource_id).await;
            if current.id == job.id && current.revision >= job.revision + revisions {
                let runs = browser.scheduler().unwrap().history(&job.id).await.unwrap();
                assert_eq!(runs[0].outcome, expected);
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap()
}

fn run(browser: Browser) -> Worker {
    let queue = browser.scheduler().unwrap().clone();
    Worker::start(
        queue,
        1,
        move |job| {
            let owner = browser.clone();
            async move {
                assert_eq!(job.kind, "clear_cookies");
                owner.expire_site(&job).await
            }
        },
        Arc::new(|component, reason| eprintln!("{component} {reason}")),
    )
}

async fn scheduled(browser: &Browser, host: &str) -> Job {
    browser
        .scheduler()
        .unwrap()
        .list()
        .await
        .unwrap()
        .into_iter()
        .find(|j| j.resource_id == host)
        .unwrap()
}

async fn schedule_before_restart(browser: Browser) -> Job {
    browser.enable_scheduler().await.unwrap();
    let id = open_fixture_page(&browser).await;
    let (mut socket, server) = live_operator_socket(&browser).await;
    check_site_command(&mut socket, &id, "timer", 60, "fixture.example").await;
    let scheduled_job = scheduled(&browser, "fixture.example").await;
    assert!(scheduled_job.run_at > now());
    drop(socket);
    server.abort();
    browser.shutdown().await;

    scheduled_job
}

async fn trigger(browser: &Browser, job: &Job, expected: &str) {
    browser
        .scheduler()
        .unwrap()
        .act(&job.id, job.revision, Command::Run)
        .await
        .unwrap();
    let worker = run(browser.clone());
    wait_until(browser, job, expected, 3).await;
    worker.shutdown(WAIT).await;
}

async fn check_stopped(fixture: &Fixture, settings: &Settings, scheduled_job: &Job) {
    fixture.state.supervisor.store(0, Ordering::Relaxed);
    let stopped = Browser::new(settings.clone()).unwrap();
    stopped.enable_scheduler().await.unwrap();
    let restored = scheduled(&stopped, "fixture.example").await;
    assert_eq!(restored.run_at, scheduled_job.run_at);
    trigger(&stopped, &restored, "deferred").await;
    stopped.shutdown().await;
}

async fn check_recovery(fixture: &Fixture, settings: Settings) -> Browser {
    fixture.state.supervisor.store(20, Ordering::Relaxed);
    let recovered = Browser::new(settings).unwrap();
    recovered.enable_scheduler().await.unwrap();
    let job = scheduled(&recovered, "fixture.example").await;
    trigger(&recovered, &job, "success").await;
    assert_eq!(
        scheduled(&recovered, "fixture.example").await.status,
        "completed"
    );
    check_deleted_cookie(fixture);
    assert_supervisor_read_only(fixture);

    recovered
}

async fn lose_delete_reply(fixture: &Fixture, recovered: &Browser) {
    // Drop the transport after the CDP request was received. The provider
    // could have already removed the cookie. A replay could clear a new login.

    let job = recovered
        .cookie_timer("fixture.example", now() - 1)
        .unwrap();
    recovered.scheduler().unwrap().put(job, 256).await.unwrap();
    let pending = scheduled(recovered, "fixture.example").await;
    fixture
        .state
        .drop_delete_reply
        .store(true, Ordering::SeqCst);
    let worker = run(recovered.clone());
    wait_until(recovered, &pending, "error", 2).await;
    worker.shutdown(WAIT).await;
}

async fn check_no_replay(fixture: &Fixture, recovered: &Browser) {
    let blocked = scheduled(recovered, "fixture.example").await;
    assert_eq!(blocked.status, "failed");
    assert_eq!(blocked.last_error(), Some("effect_unconfirmed"));
    assert!(!blocked.active());
    assert_eq!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "Network.deleteCookies")
            .count(),
        2
    );
}
#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn cookie_schedule_survives_restart_and_manual_chromium_stop() {
    isolated_pg();
    let _guard = COOKIE_QUEUE.lock().await;
    let fixture = Fixture::new().await;
    let (root, browser) = browser_fixture(&fixture);

    let scheduled_job = schedule_before_restart(browser).await;
    let settings = fixture_settings(&fixture, root.path());
    check_stopped(&fixture, &settings, &scheduled_job).await;
    let recovered = check_recovery(&fixture, settings).await;
    lose_delete_reply(&fixture, &recovered).await;
    check_no_replay(&fixture, &recovered).await;
    recovered.shutdown().await;
}

async fn real_browser(fixture: &Fixture, root: &tempfile::TempDir) -> Browser {
    let mut settings = fixture_settings(fixture, root.path());
    let port = std::env::var("BRIAREUS_TEST_CHROMIUM_PORT")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    settings.cdp_url = format!("http://127.0.0.1:{port}");
    settings.endpoint = Endpoint::parse(&settings.cdp_url).unwrap();
    let browser = Browser::new(settings).unwrap();
    browser.enable_scheduler().await.unwrap();

    browser
}
struct CookieProbe {
    url: String,
    requests: tokio::sync::mpsc::UnboundedReceiver<bool>,
    server: tokio::task::JoinHandle<()>,
}
impl CookieProbe {
    fn router(hits: tokio::sync::mpsc::UnboundedSender<bool>) -> Router {
        Router::new().route(
            "/",
            get(move |headers: axum::http::HeaderMap| {
                let hits = hits.clone();
                async move {
                    hits.send(headers.contains_key("cookie")).unwrap();
                    axum::response::Html("<title>Scheduler test</title>")
                }
            }),
        )
    }

    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let (hits, requests) = tokio::sync::mpsc::unbounded_channel();
        let app = Self::router(hits);
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        Self {
            url,
            requests,
            server,
        }
    }

    async fn expect_cookie(&mut self, expected: bool) {
        assert_eq!(
            tokio::time::timeout(WAIT, self.requests.recv())
                .await
                .unwrap(),
            Some(expected)
        );
    }
}

async fn seed_browser(cdp: &Cdp, probe: &mut CookieProbe) {
    cdp.call(
        "Storage.setCookies",
        json!({"cookies":[
            {"name":"scheduler_test","value":"1","domain":"127.0.0.1","path":"/"},
            {"name":"scheduler_test","value":"1","domain":"other.example","path":"/"}
        ]}),
        WAIT,
    )
    .await
    .unwrap();
    cdp.call("Target.createTarget", json!({"url":probe.url}), WAIT)
        .await
        .unwrap();

    probe.expect_cookie(true).await;
}

async fn clear_site(browser: &Browser, probe: &mut CookieProbe) -> Job {
    let job = browser.cookie_timer("127.0.0.1", now() - 1).unwrap();
    browser.scheduler().unwrap().put(job, 256).await.unwrap();
    let job = scheduled(browser, "127.0.0.1").await;
    let worker = run(browser.clone());
    wait_until(browser, &job, "success", 2).await;

    probe.expect_cookie(false).await;
    worker.shutdown(WAIT).await;
    job
}

async fn assert_cookie_scope(cdp: &Cdp) {
    let reply = cdp
        .call("Storage.getCookies", json!({}), WAIT)
        .await
        .unwrap();
    let cookies = reply["cookies"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["name"] == "scheduler_test")
        .collect::<Vec<_>>();
    assert_eq!(cookies.len(), 1);
    assert_eq!(cookies[0]["domain"], "other.example");
}

async fn assert_resume_keeps_login(
    browser: &Browser,
    cdp: &Cdp,
    mut job: Job,
    probe: &mut CookieProbe,
) {
    // A user can log in again between failed reload and retry. The retry
    // must not delete the replacement cookie.
    cdp.call(
        "Storage.setCookies",
        json!({"cookies":[
            {"name":"scheduler_test","value":"new","domain":"127.0.0.1","path":"/"}
        ]}),
        WAIT,
    )
    .await
    .unwrap();
    job.resume = Some("reload".into());
    assert!(matches!(
        browser.expire_site(&job).await,
        briareus_scheduler::Outcome::Done
    ));
    probe.expect_cookie(true).await;
}

async fn assert_profile_rotation(browser: &Browser, root: &tempfile::TempDir) {
    // Simulate profile recreation before the PostgreSQL cancellation commits.
    let old = browser.cookie_timer("127.0.0.1", now()).unwrap();
    let profile = root.path().join("profile");
    std::fs::rename(&profile, root.path().join("retired")).unwrap();
    let next = browser.cookie_timer("127.0.0.1", now()).unwrap();
    assert_ne!(old.generation, next.generation);
    assert!(matches!(
        browser.expire_site(&old).await,
        briareus_scheduler::Outcome::Cancelled
    ));
}
#[tokio::test]
#[ignore = "disposable loopback Chromium CDP endpoint and PostgreSQL"]
async fn chromium_clears_only_the_scheduled_site() {
    isolated_pg();
    let _guard = COOKIE_QUEUE.lock().await;
    let fixture = Fixture::new().await;
    let (root, _) = browser_fixture(&fixture);

    let browser = real_browser(&fixture, &root).await;
    let cdp = browser.lifecycle().ensure().await.unwrap();
    let mut probe = CookieProbe::start().await;
    seed_browser(&cdp, &mut probe).await;
    let before = pages(&cdp).await;
    let job = clear_site(&browser, &mut probe).await;
    assert_cookie_scope(&cdp).await;
    assert_resume_keeps_login(&browser, &cdp, job, &mut probe).await;
    probe.server.abort();
    assert_eq!(before, pages(&cdp).await);
    assert_profile_rotation(&browser, &root).await;
    browser.shutdown().await;
}

async fn pages(cdp: &Cdp) -> std::collections::BTreeSet<String> {
    let reply = cdp
        .call("Target.getTargets", json!({}), WAIT)
        .await
        .unwrap();
    reply["targetInfos"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["type"] == "page")
        .map(|v| v["targetId"].as_str().unwrap().to_string())
        .collect()
}
