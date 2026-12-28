use super::*;

use super::catalog::finish_unified;
async fn assert_timeout_preserves_upstream_session(h: &Harness, client: &Client) {
    h.upstream.lock().unwrap().stall_next_list = true;
    let delayed = ok(client, "browser_pages", json!({"mode":"external"})).await;
    assert_eq!(delayed["count"], 2);
    let status = ok(client, "browser_status", json!({"mode":"external"})).await;
    assert_eq!(status["connected"], true, "{status}");
    assert_eq!(status["browser_ready"], true, "{status}");
    assert_eq!(status["session_connect_count"], 1, "{status}");
}

async fn assert_revalidation_preserves_handles(h: &Harness, client: &Client, before: &Value) {
    h.ready(client).await;
    let after = ok(client, "browser_pages", json!({"mode":"external"})).await;
    let id = before["pages"][0]["page_id"].as_str().unwrap();
    assert_eq!(after["pages"][0]["page_id"], id);
    assert_eq!(after["pages"][1]["page_id"], before["pages"][1]["page_id"]);
    assert_eq!(
        ok(client, "browser_status", json!({"mode":"external"})).await["session_connect_count"],
        1
    );
    assert_eq!(
        ok(client, "browser_snapshot", json!({"page_id":id})).await["page_id"],
        id
    );
}

#[tokio::test]
async fn revalidation_on_same_upstream_session_preserves_page_ids() {
    let h = Harness::new().await;
    let client = h.client().await;
    h.ready(&client).await;
    let before = ok(&client, "browser_pages", json!({"mode":"external"})).await;
    assert_eq!(before["count"], 2);
    assert_timeout_preserves_upstream_session(&h, &client).await;
    assert_revalidation_preserves_handles(&h, &client, &before).await;
    client.cancel().await.unwrap();
    finish_unified(&h).await;
}

async fn assert_cross_page_references_are_rejected(h: &Harness, a: &Client, id: &str, other: &str) {
    let snapshot = ok(a, "browser_snapshot", json!({"page_id":id})).await;
    let reference = ref_for(&snapshot, "Apply");
    error(a, "browser_click", json!({"page_id":other,"ref":reference})).await;
    h.upstream.lock().unwrap().drift_on_select = true;
    error(a, "browser_click", json!({"page_id":id,"ref":reference})).await;
    assert_eq!(action_count(h, "browser_click"), 0);
}

async fn assert_drift_keeps_unambiguous_handles(a: &Client, id: &str, other: &str) {
    let pages = ok(a, "browser_pages", json!({"mode":"external"})).await;
    assert_eq!(pages["count"], 3);
    assert_eq!(pages["pages"][1]["page_id"], id);
    assert_eq!(pages["pages"][2]["page_id"], other);
}

async fn assert_duplicate_tabs_are_unaddressable(h: &Harness, a: &Client) -> Value {
    h.upstream
        .lock()
        .unwrap()
        .tabs
        .push(("First".into(), "https://one.example/".into()));
    let pages = ok(a, "browser_pages", json!({"mode":"external"})).await;
    assert_eq!(pages["pages"][1]["addressable"], false);
    error(
        a,
        "browser_close_page",
        json!({
            "page_id":pages["pages"][1]["page_id"]
        }),
    )
    .await;
    assert_eq!(h.upstream.lock().unwrap().tabs.len(), 4);
    pages
}

async fn assert_unknown_tool_does_not_reach_upstream(h: &Harness, a: &Client, pages: &Value) {
    let before = h.upstream.lock().unwrap().calls.len();
    error(
        a,
        "browser_capability",
        json!({
            "page_id":pages["pages"][0]["page_id"],
            "operation":"future_unknown_tool","arguments":{}
        }),
    )
    .await;
    assert_eq!(h.upstream.lock().unwrap().calls.len(), before);
}

async fn assert_ambiguous_inventory_fences_actions(h: &Harness, a: &Client) -> Value {
    let pages = assert_duplicate_tabs_are_unaddressable(h, a).await;
    assert_unknown_tool_does_not_reach_upstream(h, a, &pages).await;
    pages
}

async fn assert_disconnected_named_session_stays_external(
    h: &Harness,
    a: &Client,
    b: &Client,
    pages: &Value,
) {
    h.ready(b).await;
    ok(a, "browser_disconnect", json!({"mode":"external"})).await;
    error(b, "browser_pages", json!({"mode":"external"})).await;
    let status = ok(b, "browser_status", json!({"mode":"external"})).await;
    assert_eq!(status["mode"], "external");
    assert_eq!(status["connected"], false);
    h.ready(b).await;
    error(
        b,
        "browser_snapshot",
        json!({"page_id":pages["pages"][0]["page_id"]}),
    )
    .await;
}

async fn cancel_clients_and_finish(h: &Harness, a: Client, b: Client) {
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
    finish_unified(h).await;
}

#[tokio::test]
async fn external_handles_reject_inventory_drift_ambiguity_and_disconnect() {
    let h = Harness::new().await;
    let a = h.client().await;
    h.ready(&a).await;
    let inventory = ok(&a, "browser_pages", json!({"mode":"external"})).await;
    let id = inventory["pages"][0]["page_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let other = inventory["pages"][1]["page_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_cross_page_references_are_rejected(&h, &a, &id, &other).await;
    assert_drift_keeps_unambiguous_handles(&a, &id, &other).await;
    let pages = assert_ambiguous_inventory_fences_actions(&h, &a).await;
    let b = h.client().await;
    assert_disconnected_named_session_stays_external(&h, &a, &b, &pages).await;
    cancel_clients_and_finish(&h, a, b).await;
}

async fn open_two_named_pages(h: &Harness, a: &Client) -> String {
    ok(
        a,
        "browser_open",
        json!({
            "mode":"external","url":"https://new.example/"
        }),
    )
    .await;
    assert_eq!(h.upstream.lock().unwrap().tabs.len(), 3);
    let opened = ok(
        a,
        "browser_open",
        json!({
            "mode":"external","url":"https://new-second.example/","new_tab":true
        }),
    )
    .await;
    opened["page_id"].as_str().unwrap().into()
}

async fn assert_authorized_navigation_keeps_handle(a: &Client, id: &str) {
    let navigated = ok(
        a,
        "browser_open",
        json!({
            "page_id":id,"url":"https://navigated.example/"
        }),
    )
    .await;
    assert_eq!(navigated["url"], "https://navigated.example/");
    assert_eq!(navigated["page_id"], id);
}

async fn assert_named_navigation_preserves_handle(h: &Harness, a: &Client) -> String {
    let id = open_two_named_pages(h, a).await;
    assert_authorized_navigation_keeps_handle(a, &id).await;
    id
}

async fn assert_advanced_action_uses_owner_session(h: &Harness, a: &Client, id: &str) {
    let snapshot = ok(a, "browser_snapshot", json!({"page_id":id})).await;
    let reference = ref_for(&snapshot, "Apply");
    let reply = call(
        a,
        "browser_capability",
        json!({
            "page_id":id,"operation":"hover","arguments":{"target":reference}
        }),
    )
    .await;
    assert_ne!(reply.is_error, Some(true));
    assert_eq!(action_count(h, "browser_hover"), 1);
}

async fn assert_screenshot_does_not_publish_remote_path(h: &Harness, a: &Client, id: &str) {
    error(
        a,
        "browser_screenshot",
        json!({
            "page_id":id,"workspace_path":"capture.png"
        }),
    )
    .await;
    assert!(!h.browser.settings().workspace.join("capture.png").exists());
}

async fn assert_external_close_is_confirmed(a: &Client, id: &str) {
    let closed = ok(a, "browser_close_page", json!({"page_id":id})).await;
    assert_eq!(closed["closed"], true);
    assert_eq!(
        ok(a, "browser_pages", json!({"mode":"external"})).await["count"],
        3
    );
}

#[tokio::test]
async fn external_navigation_and_capability_semantics_are_explicit() {
    let h = Harness::new().await;
    let a = h.client().await;
    h.ready(&a).await;
    let id = assert_named_navigation_preserves_handle(&h, &a).await;
    assert_advanced_action_uses_owner_session(&h, &a, &id).await;
    assert_screenshot_does_not_publish_remote_path(&h, &a, &id).await;
    assert_external_close_is_confirmed(&a, &id).await;
    a.cancel().await.unwrap();
    finish_unified(&h).await;
}
