use super::*;

fn attached_target_count(fixture: &Fixture, target: &str) -> usize {
    fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| {
            request["method"] == "Target.attachToTarget" && request["params"]["targetId"] == target
        })
        .count()
}

fn orphan_detach_seen(fixture: &Fixture, prefix: &str) -> bool {
    fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|request| {
            request["method"] == "Target.detachFromTarget"
                && request["params"]["sessionId"]
                    .as_str()
                    .is_some_and(|session| session.starts_with(prefix))
        })
}

pub(super) async fn live_operator_socket(
    browser: &Browser,
) -> (OperatorWs, tokio::task::JoinHandle<()>) {
    let (endpoint, server) = operator_listener(browser).await;
    let mut socket = operator_socket(&endpoint).await;
    let initial = operator_kind(&mut socket, "state", WAIT).await;
    assert_eq!(initial["capabilities"]["correlated_selection"], true);
    (socket, server)
}

#[tokio::test]
async fn operator_site_cookies_are_scoped_and_redacted() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let id = open_fixture_page(&browser).await;
    let (mut socket, server) = live_operator_socket(&browser).await;
    for (action, minutes, host) in [
        ("list", 0, "fixture.example"),
        ("timer", 60, "fixture.example"),
        ("timer", 0, "fixture.example"),
        ("cookies", 0, "elsewhere.example"),
        ("cookies", 0, "fixture.example"),
    ] {
        check_site_command(&mut socket, &id, action, minutes, host).await;
    }
    server.abort();
    check_deleted_cookie(&fixture);
}

pub(super) async fn check_site_command(
    socket: &mut OperatorWs,
    id: &str,
    action: &str,
    minutes: u16,
    host: &str,
) {
    operator_send(socket,json!({"type":"site_cookies","action":action,"minutes":minutes,"host":host,"page_id":id,"request_id":"sites"})).await;
    let reply = operator_until(socket, WAIT, |v| v["request_id"] == "sites").await;
    if host == "elsewhere.example" {
        assert_eq!(reply["type"], "error");
        return;
    }
    assert_eq!(reply["type"], "site_cookies");
    assert!(!reply.to_string().contains("cookie-private"));
    let row = &reply["rows"][0];
    assert_eq!(row["count"], 1);
    assert_eq!(row["expires"].as_u64().unwrap() > 0, minutes > 0);
    assert!(row["lastActivity"].is_number());
}

pub(super) fn check_deleted_cookie(fixture: &Fixture) {
    let requests = fixture.state.requests.lock().unwrap();
    let deleted: Vec<_> = requests
        .iter()
        .filter(|v| v["method"] == "Network.deleteCookies")
        .collect();
    assert_eq!(deleted.len(), 1);
    assert_eq!(
        deleted[0]["params"],
        json!({"name":"sid","domain":"fixture.example","path":"/private"})
    );
}

pub(super) async fn require_stale_navigation_error(socket: &mut OperatorWs) {
    operator_send(
        socket,
        json!({
            "type":"navigate","page_id":"stale-target","url":"https://fixture.example/wrong",
            "request_id":"stale-navigation"
        }),
    )
    .await;
    let rejected = operator_until(socket, WAIT, |value| {
        value["type"] == "error" && value["request_id"] == "stale-navigation"
    })
    .await;
    assert_eq!(rejected["request_id"], "stale-navigation");
}

async fn wait_for_orphan_detach(fixture: &Fixture, target: &str) {
    let prefix = format!("{target}-session-");
    tokio::time::timeout(WAIT, async {
        while !orphan_detach_seen(fixture, &prefix) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn assert_late_attach_not_replayed(fixture: &Fixture, cdp: &Cdp) {
    fixture.state.delay_attach.store(350, Ordering::Relaxed);
    let result =
        PageConnection::attach(cdp.clone(), "late-target".into(), Duration::from_millis(60)).await;
    assert!(matches!(result, Err(PageError::Cdp(CdpError::Deadline))));
    assert!(cdp.alive());
    assert_eq!(cdp.attach("late-target", WAIT).await, Err(CdpError::Busy));
    assert!(
        cdp.call("Browser.getVersion", json!({}), WAIT)
            .await
            .is_ok()
    );
    wait_for_orphan_detach(fixture, "late-target").await;
    assert_eq!(attached_target_count(fixture, "late-target"), 1);
}

async fn assert_detach_preserves_browser_transport(fixture: &Fixture, cdp: &Cdp) {
    fixture.state.delay_attach.store(0, Ordering::Relaxed);
    let page = PageConnection::attach(
        cdp.clone(),
        "detach-target".into(),
        Duration::from_millis(150),
    )
    .await
    .unwrap();
    fixture.state.delay_detach.store(350, Ordering::Relaxed);
    drop(page);
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(cdp.alive());
    assert!(
        cdp.call("Browser.getVersion", json!({}), WAIT)
            .await
            .is_ok()
    );
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn late_page_attachment_and_detach_leave_shared_cdp_alive() {
    let fixture = Fixture::new().await;
    let cdp = Cdp::connect(&fixture.endpoint(), WAIT).await.unwrap();
    assert_late_attach_not_replayed(&fixture, &cdp).await;
    assert_detach_preserves_browser_transport(&fixture, &cdp).await;
    cdp.close().await;
}

async fn assert_one_slow_probe_keeps_transport(
    fixture: &Fixture,
    lifecycle: &Lifecycle,
    original: &Cdp,
) {
    tokio::time::sleep(Duration::from_millis(1100)).await;
    fixture.state.delay_version.store(2200, Ordering::Relaxed);
    assert!(matches!(
        lifecycle.ensure().await,
        Err(LifecycleError::Cdp(CdpError::Deadline))
    ));
    assert!(original.alive());
    assert!(
        lifecycle
            .attached()
            .is_some_and(|client| client.same_connection(original))
    );
    fixture.state.delay_version.store(0, Ordering::Relaxed);
}

#[tokio::test]
async fn one_delayed_health_probe_never_replaces_a_live_shared_connection() {
    let fixture = Fixture::new().await;
    let lifecycle = fixture.lifecycle();
    let original = lifecycle.ensure().await.unwrap();
    assert_one_slow_probe_keeps_transport(&fixture, &lifecycle, &original).await;
    assert!(lifecycle.ensure().await.unwrap().same_connection(&original));
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 1);
    lifecycle.shutdown().await;
}

async fn wait_for_attach_request(fixture: &Fixture, target: &str) {
    tokio::time::timeout(WAIT, async {
        while attached_target_count(fixture, target) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn cancel_page_waiter(fixture: &Fixture, browser: &Browser) {
    fixture.state.delay_attach.store(350, Ordering::Relaxed);
    let waiting = tokio::spawn({
        let owner = browser.clone();
        async move { owner.operator_input_session("cancel-target").await }
    });
    wait_for_attach_request(fixture, "cancel-target").await;
    waiting.abort();
    let _ = waiting.await;
}

async fn wait_until_detached(page: &briareus_playwright::page::PageSession) {
    tokio::time::timeout(WAIT, async {
        loop {
            if matches!(
                page.call("Test.read", json!({})).await,
                Err(PageError::Cdp(CdpError::Disconnected))
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn assert_cancelled_attachment_reused(fixture: &Fixture, browser: &Browser) -> String {
    let (lease, page) = browser
        .operator_input_session("cancel-target")
        .await
        .unwrap();
    let session_id = page.session_id().to_owned();
    assert_eq!(attached_target_count(fixture, "cancel-target"), 1);
    page.call("Test.detach", json!({})).await.unwrap();
    wait_until_detached(&page).await;
    drop(page);
    drop(lease);
    session_id
}

async fn assert_replacement_attachment_preserves_cdp(
    fixture: &Fixture,
    browser: &Browser,
    original: &Cdp,
    first_id: &str,
) {
    fixture.state.delay_attach.store(0, Ordering::Relaxed);
    let (_lease, page) = browser
        .operator_input_session("cancel-target")
        .await
        .unwrap();
    assert_ne!(page.session_id(), first_id);
    assert!(
        browser
            .lifecycle()
            .attached()
            .is_some_and(|client| client.same_connection(original))
    );
    assert_eq!(attached_target_count(fixture, "cancel-target"), 2);
    drop(page);
}

#[tokio::test]
async fn cancelled_attachment_waiter_and_detached_page_reuse_other_sessions() {
    let fixture = Fixture::new().await;
    fixture.state.targets.lock().unwrap().push(json!({
        "targetId":"cancel-target","type":"page","title":"Cancel fixture",
        "url":"https://fixture.example/cancel"
    }));
    let (_root, browser) = browser_fixture(&fixture);
    let original = browser.ensure().await.unwrap();
    cancel_page_waiter(&fixture, &browser).await;
    let first = assert_cancelled_attachment_reused(&fixture, &browser).await;
    assert_replacement_attachment_preserves_cdp(&fixture, &browser, &original, &first).await;
    browser.shutdown().await;
}
