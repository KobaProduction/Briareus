use super::*;

pub(super) fn fixture_request_count(state: &FixtureState, method: &str) -> usize {
    state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == method)
        .count()
}

fn assert_no_browser_close(fixture: &Fixture) {
    assert_eq!(fixture_request_count(&fixture.state, "Browser.close"), 0);
}

async fn assert_concurrent_cdp_replies(cdp: &Cdp, session: &str) {
    let mut events = cdp.events();
    let slow = cdp.call_session(Some(session), "Test.slow", json!({}), WAIT);
    let fast = cdp.call_session(Some(session), "Test.event", json!({}), WAIT);
    let (slow, fast) = tokio::join!(slow, fast);
    assert_eq!(slow.unwrap()["method"], "Test.slow");
    assert_eq!(fast.unwrap()["method"], "Test.event");
    let event = tokio::time::timeout(WAIT, events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.method, "Page.loadEventFired");
    assert_eq!(event.session_id.as_deref(), Some("fixture-session"));
    assert_eq!(event.params["timestamp"], 1);
}

async fn assert_cross_session_rejection(cdp: &Cdp, session: &str) {
    assert_eq!(
        cdp.call("Test.reject", json!({}), WAIT).await,
        Err(CdpError::Rejected(-32000))
    );
    assert_eq!(
        cdp.call_session(Some(session), "Test.crossSession", json!({}), WAIT)
            .await,
        Err(CdpError::Protocol)
    );
}

async fn assert_closed_cdp_rejects_reuse(cdp: Cdp, session: &str, fixture: &Fixture) {
    cdp.detach(session, WAIT).await.unwrap();
    cdp.close().await;
    assert!(!cdp.alive());
    assert_eq!(
        cdp.call("Test.event", json!({}), WAIT).await,
        Err(CdpError::Disconnected)
    );
    assert_no_browser_close(fixture);
}

#[tokio::test]
async fn requests_correlate_sessions_and_events_without_replay() {
    let fixture = Fixture::new().await;
    let cdp = Cdp::connect(&fixture.endpoint(), WAIT).await.unwrap();
    let session = cdp.attach("target", WAIT).await.unwrap();
    assert_eq!(session, "fixture-session");
    assert_concurrent_cdp_replies(&cdp, &session).await;
    assert_cross_session_rejection(&cdp, &session).await;
    assert_closed_cdp_rejects_reuse(cdp, &session, &fixture).await;
}

async fn assert_timeout_never_replayed(cdp: &Cdp) {
    assert_eq!(
        cdp.call("Test.late", json!({}), Duration::from_millis(50))
            .await,
        Err(CdpError::Deadline)
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        cdp.call("Test.next", json!({}), WAIT).await.unwrap()["method"],
        "Test.next"
    );
    assert_eq!(
        cdp.call("Test.close", json!({}), WAIT).await,
        Err(CdpError::Disconnected)
    );
}

#[tokio::test]
async fn deadline_and_disconnect_never_replay_sent_commands() {
    let fixture = Fixture::new().await;
    let cdp = Cdp::connect(&fixture.endpoint(), WAIT).await.unwrap();
    assert_timeout_never_replayed(&cdp).await;
    cdp.close().await;
    assert_eq!(fixture_request_count(&fixture.state, "Test.late"), 1);
    assert_eq!(fixture_request_count(&fixture.state, "Test.close"), 1);
}

async fn cancelled_owner_waiter_keeps_single_transport(lifecycle: &Lifecycle) {
    let first = tokio::spawn({
        let owner = lifecycle.clone();
        async move { owner.ensure().await }
    });
    tokio::time::sleep(Duration::from_millis(70)).await;
    first.abort();
    let (a, b) = tokio::join!(lifecycle.ensure(), lifecycle.ensure());
    assert!(a.unwrap().alive());
    assert!(b.unwrap().alive());
}

pub(super) fn assert_supervisor_read_only(fixture: &Fixture) {
    assert!(
        fixture
            .state
            .rpc
            .lock()
            .unwrap()
            .iter()
            .all(|method| method == "supervisor.getProcessInfo")
    );
}

#[tokio::test]
async fn passive_status_and_cancelled_waiter_do_not_start_or_restart_chromium() {
    let fixture = Fixture::new().await;
    let lifecycle = fixture.lifecycle();
    assert!(lifecycle.attached().is_none());
    assert!(lifecycle.process_state().await.unwrap().running);
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 0);
    fixture.state.delay_discovery.store(200, Ordering::Relaxed);
    cancelled_owner_waiter_keeps_single_transport(&lifecycle).await;
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 1);
    lifecycle.shutdown().await;
    assert!(lifecycle.attached().is_none());
    assert_supervisor_read_only(&fixture);
}

async fn assert_manually_stopped(lifecycle: &Lifecycle) {
    let client = lifecycle.ensure().await.unwrap();
    lifecycle.hard_stop().await.unwrap();
    assert!(!client.alive());
    assert!(matches!(
        lifecycle.ensure().await,
        Err(LifecycleError::Stopped)
    ));
    assert!(lifecycle.process_state().await.unwrap().manually_stopped);
}

async fn assert_no_duplicate_supervisor_start(fixture: &Fixture) {
    assert!(
        fixture
            .control()
            .command(Action::Start, || panic!("already running"))
            .await
            .unwrap()
            .running
    );
}

async fn assert_explicit_restart(fixture: &Fixture, lifecycle: &Lifecycle) {
    let prepared = Arc::new(AtomicUsize::new(0));
    let count = prepared.clone();
    assert!(
        lifecycle
            .restart(move || {
                count.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
            .await
            .unwrap()
            .alive()
    );
    assert_eq!(prepared.load(Ordering::Relaxed), 1);
    assert_no_duplicate_supervisor_start(fixture).await;
}

fn assert_exact_supervisor_commands(fixture: &Fixture) {
    let calls = fixture.state.rpc.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|method| *method == "supervisor.stopProcess")
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|method| *method == "supervisor.startProcess")
            .count(),
        1
    );
}

#[tokio::test]
async fn explicit_lifecycle_is_idempotent_and_manual_stop_is_respected() {
    let fixture = Fixture::new().await;
    let lifecycle = fixture.lifecycle();
    assert_manually_stopped(&lifecycle).await;
    assert_explicit_restart(&fixture, &lifecycle).await;
    lifecycle.shutdown().await;
    assert_exact_supervisor_commands(&fixture);
}

async fn assert_native_browser_baseline(fixture: &Fixture, browser: &Browser) {
    assert_eq!(browser.status().await.unwrap()["context_usable"], false);
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 0);
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
}

pub(super) async fn open_fixture_page(browser: &Browser) -> String {
    let opened = browser
        .open("https://fixture.example/page".into(), String::new())
        .await
        .unwrap();
    assert_eq!(opened["http_status"], 201);
    assert_eq!(opened["url"], "https://fixture.example/page");
    opened["page_id"].as_str().unwrap().into()
}

async fn assert_native_snapshot_and_label(fixture: &Fixture, browser: &Browser, id: &str) {
    let snapshot = browser
        .snapshot(id.into(), Some(100), Some(10))
        .await
        .unwrap();
    assert_eq!(snapshot["text"], "fixture body");
    browser.set_label(id, "Fixture", false).await.unwrap();
    assert_eq!(
        browser.pages().await.unwrap()["pages"][0]["label"],
        "Fixture"
    );
    assert_eq!(
        fixture_request_count(&fixture.state, "Target.attachToTarget"),
        2
    );
}

async fn assert_native_policy_lock(browser: &Browser, id: &str) {
    browser
        .policy()
        .update(|policy| {
            policy.blocked_target_ids.insert(id.into());
        })
        .unwrap();
    assert!(browser.snapshot(id.into(), None, None).await.is_err());
    let locked = browser.pages().await.unwrap();
    assert_eq!(locked["pages"][0]["locked"], true);
    assert_eq!(locked["pages"][0]["url"], "");
    assert!(browser.close_page(id.into(), false).await.is_err());
    browser.close_page(id.into(), true).await.unwrap();
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
}

#[tokio::test]
async fn native_browser_inventory_navigation_and_session_reuse() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    assert_native_browser_baseline(&fixture, &browser).await;
    let id = open_fixture_page(&browser).await;
    assert_native_snapshot_and_label(&fixture, &browser, &id).await;
    assert_native_policy_lock(&browser, &id).await;
    browser.shutdown().await;
    assert_no_browser_close(&fixture);
}

#[tokio::test]
async fn idle_cleanup_does_not_attach_or_probe_a_disconnected_browser() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);

    assert_eq!(browser.cleanup_idle().await.unwrap(), 0);
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 0);
    assert!(fixture.state.rpc.lock().unwrap().is_empty());
    assert!(fixture.state.requests.lock().unwrap().is_empty());
}
