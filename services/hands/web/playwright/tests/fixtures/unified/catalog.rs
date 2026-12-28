use super::*;

async fn initial_unified_catalog(h: &Harness, a: &Client) -> Vec<Tool> {
    let initial = a.peer().list_all_tools().await.unwrap();
    assert_eq!(initial.len(), 30);
    assert!(initial.iter().any(|tool| tool.name == "get_help"));
    assert!(
        initial
            .iter()
            .all(|tool| !tool.name.starts_with("external_")
                && !tool.name.starts_with("browser_external_"))
    );
    assert!(h.upstream.lock().unwrap().calls.is_empty());
    initial
}

async fn assert_stable_unified_catalog(a: &Client, b: &Client, initial: Vec<Tool>) {
    assert_eq!(
        serde_json::to_value(a.peer().list_all_tools().await.unwrap()).unwrap(),
        serde_json::to_value(initial).unwrap()
    );
    assert_eq!(b.peer().list_all_tools().await.unwrap().len(), 30);
    assert_eq!(ok(b, "browser_pages", json!({})).await["count"], 1);
    assert_eq!(ok(b, "browser_status", json!({})).await["running"], true);
}

async fn assert_two_backend_catalogs(h: &Harness, a: &Client, b: &Client) -> String {
    let initial = initial_unified_catalog(h, a).await;
    let internal = ok(
        b,
        "browser_open",
        json!({"url":"https://internal.example/"}),
    )
    .await;
    let internal_id = internal["page_id"].as_str().unwrap().to_owned();
    h.ready(a).await;
    assert_stable_unified_catalog(a, b, initial).await;
    internal_id
}

async fn assert_named_handle(a: &Client, b: &Client) -> String {
    let inventory = ok(a, "browser_pages", json!({"mode":"external"})).await;
    assert_eq!(inventory["count"], 2);
    let id = inventory["pages"][1]["page_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(id.starts_with("ext_"));
    assert_eq!(
        ok(b, "browser_snapshot", json!({"page_id":id})).await["page_id"],
        id
    );
    assert_eq!(ok(b, "browser_pages", json!({})).await["count"], 1);
    id
}

async fn assert_contradictory_modes_are_rejected(
    a: &Client,
    b: &Client,
    internal_id: &str,
    external_id: &str,
) {
    error(
        a,
        "browser_snapshot",
        json!({
            "page_id":internal_id,"mode":"external"
        }),
    )
    .await;
    error(
        b,
        "browser_snapshot",
        json!({
            "page_id":external_id,"mode":"internal"
        }),
    )
    .await;
}

async fn assert_named_route_and_conflicting_modes(
    a: &Client,
    b: &Client,
    internal_id: &str,
) -> String {
    let id = assert_named_handle(a, b).await;
    assert_contradictory_modes_are_rejected(a, b, internal_id, &id).await;
    id
}

async fn assert_fill_rotates_refs(h: &Harness, a: &Client, id: &str) -> String {
    let snap = ok(a, "browser_snapshot", json!({"page_id":id})).await;
    let input = ref_for(&snap, "Value");
    let stale = ref_for(&snap, "Apply");
    assert!(input.starts_with("xref_"));
    ok(
        a,
        "browser_fill",
        json!({"page_id":id,"ref":input,"value":"roundtrip"}),
    )
    .await;
    let before = action_count(h, "browser_click");
    error(a, "browser_click", json!({"page_id":id,"ref":stale})).await;
    assert_eq!(action_count(h, "browser_click"), before);
    let updated = ok(a, "browser_snapshot", json!({"page_id":id})).await;
    ref_for(&updated, "Apply")
}

async fn assert_click_roundtrip(h: &Harness, a: &Client, id: &str, button: &str) -> Value {
    ok(a, "browser_click", json!({"page_id":id,"ref":button})).await;
    let read = ok(a, "browser_snapshot", json!({"page_id":id})).await;
    assert!(read["text"].as_str().unwrap().contains("roundtrip"));
    assert_eq!(h.upstream.lock().unwrap().clicked, "roundtrip");
    assert_eq!(h.upstream.lock().unwrap().selected, 1);
    read
}

async fn assert_upstream_ref_rotation(h: &Harness, a: &Client, id: &str) -> Value {
    let button = assert_fill_rotates_refs(h, a, id).await;
    assert_click_roundtrip(h, a, id, &button).await
}

async fn assert_tool_level_rejection_keeps_connected(
    h: &Harness,
    a: &Client,
    id: &str,
    read: &Value,
) {
    h.upstream.lock().unwrap().reject_click = true;
    let reference = ref_for(read, "Apply");
    let rejected = error(a, "browser_click", json!({"page_id":id,"ref":reference})).await;
    assert!(rejected.content.iter().any(|content| {
        content
            .as_text()
            .is_some_and(|text| text.text.contains("fixture upstream action rejected"))
    }));
    assert_eq!(
        ok(a, "browser_status", json!({"mode":"external"})).await["connected"],
        true
    );
}

async fn assert_unsupported_external_never_touches_native(h: &Harness, a: &Client, id: &str) {
    let native_calls = h.native.state.requests.lock().unwrap().len();
    error(a, "browser_restart", json!({"mode":"external"})).await;
    error(
        a,
        "browser_upload",
        json!({
            "page_id":id,"ref":"e1","workspace_path":"secret"
        }),
    )
    .await;
    error(a, "external_browser_click", json!({"target":"e3"})).await;
    assert_eq!(h.native.state.requests.lock().unwrap().len(), native_calls);
}

async fn assert_stateless_modes_stay_explicit(h: &Harness, a: &Client, b: &Client) {
    assert_eq!(ok(a, "browser_pages", json!({})).await["count"], 1);
    assert_eq!(
        ok(b, "browser_pages", json!({"mode":"external"})).await["count"],
        2
    );
    assert_eq!(ok(b, "browser_pages", json!({})).await["count"], 1);
    assert_eq!(h.sessions.status(SESSION).await.unwrap()["connected"], true);
}

async fn assert_upstream_retained_after_client_close(h: &Harness, a: Client, b: Client) {
    a.cancel().await.unwrap();
    b.cancel().await.unwrap();
    let retained = h.sessions.status(SESSION).await.unwrap();
    assert_eq!(retained["connected"], true);
    assert_eq!(retained["session_connect_count"], 1);
    let c = h.client().await;
    assert_eq!(
        ok(&c, "browser_pages", json!({"mode":"external"})).await["count"],
        2
    );
    assert_eq!(
        ok(&c, "browser_status", json!({"mode":"external"})).await["session_connect_count"],
        1
    );
    c.cancel().await.unwrap();
}

pub(super) async fn finish_unified(h: &Harness) {
    h.sessions.disconnect(SESSION).await.unwrap();
    h.browser.shutdown().await;
}

#[tokio::test]
async fn unified_catalog_session_routing_and_real_upstream_roundtrip() {
    let h = Harness::new().await;
    let a = h.client().await;
    let b = h.client().await;
    let internal = assert_two_backend_catalogs(&h, &a, &b).await;
    let id = assert_named_route_and_conflicting_modes(&a, &b, &internal).await;
    let read = assert_upstream_ref_rotation(&h, &a, &id).await;
    assert_tool_level_rejection_keeps_connected(&h, &a, &id, &read).await;
    assert_unsupported_external_never_touches_native(&h, &a, &id).await;
    assert_stateless_modes_stay_explicit(&h, &a, &b).await;
    assert_upstream_retained_after_client_close(&h, a, b).await;
    finish_unified(&h).await;
}
