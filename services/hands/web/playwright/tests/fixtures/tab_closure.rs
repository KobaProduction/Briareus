use super::*;

async fn locked_new_tab(browser: &Browser) -> String {
    let opened = browser
        .open("chrome://newtab/".into(), String::new())
        .await
        .unwrap();
    let id = opened["page_id"].as_str().unwrap().to_owned();
    browser
        .set_label(&id, "Restored fixture", true)
        .await
        .unwrap();
    browser
        .policy()
        .update(|policy| {
            policy.blocked_target_ids.insert(id.clone());
        })
        .unwrap();
    id
}

async fn assert_delayed_close_ack(fixture: &Fixture, socket: &mut OperatorWs, id: &str) {
    operator_until(socket, WAIT, |value| {
        value["type"] == "frame" && value["page_id"] == id
    })
    .await;
    fixture.state.close_delay.store(350, Ordering::Relaxed);
    let started = tokio::time::Instant::now();
    operator_send(socket, json!({"type":"close_page","page_id":id})).await;
    let closed = operator_until(socket, WAIT, |value| {
        assert_ne!(value["type"], "error", "unexpected close error: {value}");
        value["type"] == "state"
    })
    .await;
    assert!(started.elapsed() >= Duration::from_millis(350));
    assert_eq!(closed["page_count"], 0);
    assert_eq!(closed["can_reopen_closed_tab"], true);
    fixture.state.close_delay.store(0, Ordering::Relaxed);
}

async fn assert_locked_new_tab_restored(
    socket: &mut OperatorWs,
    browser: &Browser,
    previous_id: &str,
) {
    operator_send(
        socket,
        json!({
            "type":"reopen_closed_page","request_id":"restore-test"
        }),
    )
    .await;
    let restored = operator_until(socket, WAIT, |value| {
        assert_ne!(value["type"], "error", "unexpected restore error: {value}");
        value["type"] == "state" && value["request_id"] == "restore-test"
    })
    .await;
    let id = assert_restored_locked_page(&restored, previous_id);
    assert!(browser.snapshot(id, None, None).await.is_err());
}

#[tokio::test]
async fn closing_selected_target_waits_for_disappearance_and_reopens_locked_new_tab() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let id = locked_new_tab(&browser).await;
    let (endpoint, server) = operator_listener(&browser).await;
    let mut socket = operator_socket(&endpoint).await;
    assert_delayed_close_ack(&fixture, &mut socket, &id).await;
    assert_locked_new_tab_restored(&mut socket, &browser, &id).await;
    release_operator_socket(&mut socket, &browser).await;
    drop(socket);
    browser.shutdown().await;
    server.abort();
}

async fn assert_empty_operator_state(browser: &Browser, token: &str) {
    let state = browser.operator_state(token).await.unwrap();
    assert_eq!(state["page_count"], 0);
    assert_eq!(state["selected_page_id"], "");
    assert_eq!(state["running"], true);
    assert_eq!(state["manually_stopped"], false);
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
}

fn assert_reserved_idle_page(fixture: &Fixture) -> String {
    let targets = fixture.state.targets.lock().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["url"], "about:blank#briareus-v1-idle");
    targets[0]["targetId"].as_str().unwrap().into()
}

async fn assert_idle_page_unaddressable(browser: &Browser, id: &str) {
    assert!(browser.close_page(id.into(), true).await.is_err());
    assert!(browser.debug_target(id).await.is_err());
    assert!(browser.snapshot(id.into(), None, None).await.is_err());
    assert_eq!(browser.close_all(true).await.unwrap()["closed_count"], 0);
}

async fn assert_still_attached(browser: &Browser, client: &Cdp) {
    assert_eq!(browser.status().await.unwrap()["context_usable"], true);
    assert!(client.same_connection(&browser.lifecycle().attached().unwrap()));
}

async fn assert_reopened_non_idle_page(
    fixture: &Fixture,
    browser: &Browser,
    old: [&Value; 2],
    idle: &str,
    client: &Cdp,
) {
    let opened = browser
        .open("chrome://newtab/".into(), String::new())
        .await
        .unwrap();
    for previous in old {
        assert_ne!(opened["page_id"], previous["page_id"]);
    }
    assert_eq!(browser.pages().await.unwrap()["count"], 1);
    let targets = fixture.state.targets.lock().unwrap();
    assert_eq!(targets.len(), 1);
    assert_ne!(targets[0]["targetId"], idle);
    drop(targets);
    assert!(client.same_connection(&browser.lifecycle().attached().unwrap()));
    assert_eq!(
        fixture.state.last_physical_closes.load(Ordering::Relaxed),
        0
    );
    assert_supervisor_read_only(fixture);
}

async fn assert_replacement_hand_does_not_publish_idle(fixture: &Fixture) {
    let (_root, replacement) = browser_fixture(fixture);
    let token = replacement.operator_acquire().await.unwrap();
    assert_eq!(
        replacement.operator_state(&token).await.unwrap()["page_count"],
        0
    );
    assert_eq!(fixture.state.targets.lock().unwrap().len(), 1);
    replacement.operator_release(&token);
    replacement.shutdown().await;
}

async fn assert_empty_browser_reuses_cdp(
    fixture: &Fixture,
    browser: &Browser,
    pages: [&Value; 2],
    client: &Cdp,
    token: &str,
) {
    assert_eq!(browser.close_all(true).await.unwrap()["closed_count"], 2);
    assert_empty_operator_state(browser, token).await;
    let idle = assert_reserved_idle_page(fixture);
    assert_idle_page_unaddressable(browser, &idle).await;
    browser.operator_release(token);
    let next = browser.operator_acquire().await.unwrap();
    assert_eq!(
        browser.operator_state(&next).await.unwrap()["page_count"],
        0
    );
    assert_still_attached(browser, client).await;
    assert_reopened_non_idle_page(fixture, browser, pages, &idle, client).await;
    browser.close_all(true).await.unwrap();
    browser.operator_release(&next);
}

#[tokio::test]
async fn closing_all_tabs_keeps_cdp_and_allows_an_empty_operator_to_open_again() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let first = browser
        .open("https://fixture.example/first".into(), String::new())
        .await
        .unwrap();
    let second = browser
        .open("https://fixture.example/second".into(), String::new())
        .await
        .unwrap();
    let client = browser.lifecycle().attached().unwrap();
    let token = browser.operator_acquire().await.unwrap();
    assert_empty_browser_reuses_cdp(&fixture, &browser, [&first, &second], &client, &token).await;
    browser.shutdown().await;
    assert_replacement_hand_does_not_publish_idle(&fixture).await;
}

async fn assert_last_tab_survives_idle_create_failure(
    fixture: &Fixture,
    browser: &Browser,
    id: &str,
) {
    fixture
        .state
        .reject_idle_target
        .store(true, Ordering::Relaxed);
    assert!(browser.close_page(id.into(), true).await.is_err());
    assert_eq!(browser.pages().await.unwrap()["count"], 1);
    assert_eq!(fixture.state.targets.lock().unwrap()[0]["targetId"], id);
    assert_eq!(
        fixture.state.last_physical_closes.load(Ordering::Relaxed),
        0
    );
}

#[tokio::test]
async fn failing_to_create_the_idle_page_does_not_destroy_the_last_real_tab() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let page = browser
        .open("https://fixture.example/last".into(), String::new())
        .await
        .unwrap();
    let id = page["page_id"].as_str().unwrap();
    assert_last_tab_survives_idle_create_failure(&fixture, &browser, id).await;
    browser.shutdown().await;
}
