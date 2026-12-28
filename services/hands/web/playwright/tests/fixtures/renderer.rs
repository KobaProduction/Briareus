use super::*;

async fn renderer_fixture() -> (
    Fixture,
    tempfile::TempDir,
    Browser,
    String,
    String,
    Cdp,
    OperatorWs,
    tokio::task::JoinHandle<()>,
) {
    let fixture = Fixture::new().await;
    let (root, browser) = browser_fixture(&fixture);
    let (a, b) = open_two_fixture_pages(&browser).await;
    let client = browser.lifecycle().attached().unwrap();
    let (endpoint, server) = operator_listener(&browser).await;
    let socket = operator_socket(&endpoint).await;
    (fixture, root, browser, a, b, client, socket, server)
}

async fn assert_initial_renderer(socket: &mut OperatorWs) -> String {
    let state = operator_kind(socket, "state", WAIT).await;
    let stream = state["stream_id"].as_str().unwrap().to_owned();
    assert_eq!(
        operator_kind(socket, "frame", WAIT).await["stream_id"],
        stream
    );
    stream
}

async fn fail_inventory_once(fixture: &Fixture, socket: &mut OperatorWs, id: &str) {
    fixture
        .state
        .reject_inventory_once
        .store(true, Ordering::Relaxed);
    operator_send(
        socket,
        json!({
            "type":"select_page","page_id":id,"request_id":"select:failed-inventory"
        }),
    )
    .await;
    let unavailable = operator_kind(socket, "state_unavailable", WAIT).await;
    assert_eq!(unavailable["request_id"], "select:failed-inventory");
}

pub(super) async fn assert_managed_policy_denied(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
) {
    use rmcp::model::CallToolRequestParams;
    let managed = client
        .peer()
        .call_tool(CallToolRequestParams::new("browser_sessions"))
        .await
        .unwrap();
    assert_eq!(managed.is_error, Some(true));
    let message = managed
        .content
        .iter()
        .find_map(|part| part.as_text())
        .unwrap()
        .text
        .as_str();
    assert_malformed_policy_error(message);
}

async fn assert_inventory_recovery(
    fixture: &Fixture,
    socket: &mut OperatorWs,
    id: &str,
    old_stream: &str,
) {
    fail_inventory_once(fixture, socket, id).await;
    operator_send(
        socket,
        json!({
            "type":"refresh_state","request_id":"refresh:recovery"
        }),
    )
    .await;
    let recovered = operator_kind(socket, "state", WAIT).await;
    assert_eq!(recovered["request_id"], "refresh:recovery");
    assert_eq!(recovered["selected_page_id"], id);
    assert_ne!(recovered["stream_id"], old_stream);
    assert_eq!(
        operator_kind(socket, "frame", WAIT).await["stream_id"],
        recovered["stream_id"]
    );
}

async fn assert_rejected_operator_input(socket: &mut OperatorWs, a: &str) {
    operator_send(
        socket,
        json!({
            "type":"key","page_id":a,"key":"UnsupportedFixtureKey"
        }),
    )
    .await;
    assert_eq!(
        operator_kind(socket, "error", WAIT).await["code"],
        "browser_input_rejected"
    );
}

async fn assert_renderer_failure(fixture: &Fixture, socket: &mut OperatorWs, b: &str) -> String {
    fixture
        .state
        .reject_screencast_once
        .store(true, Ordering::Relaxed);
    operator_send(
        socket,
        json!({
            "type":"select_page","page_id":b,"request_id":"select:renderer"
        }),
    )
    .await;
    let selected = operator_kind(socket, "state", WAIT).await;
    assert_eq!(selected["selected_page_id"], b);
    let failed = operator_kind(socket, "stream_unavailable", WAIT).await;
    assert_eq!(failed["stream_id"], selected["stream_id"]);
    assert_eq!(failed["page_id"], b);
    selected["stream_id"].as_str().unwrap().to_owned()
}

async fn assert_renderer_recovery(socket: &mut OperatorWs, b: &str, old_stream: &str) {
    tokio::time::sleep(Duration::from_millis(30)).await;
    operator_send(
        socket,
        json!({
            "type":"refresh_state","request_id":"refresh:renderer"
        }),
    )
    .await;
    let recovered = operator_kind(socket, "state", WAIT).await;
    assert_eq!(recovered["request_id"], "refresh:renderer");
    assert_eq!(recovered["selected_page_id"], b);
    assert_ne!(recovered["stream_id"], old_stream);
    assert_eq!(
        operator_kind(socket, "frame", WAIT).await["stream_id"],
        recovered["stream_id"]
    );
}

async fn assert_recovered_without_restart(browser: &Browser, fixture: &Fixture, original: &Cdp) {
    assert!(
        browser
            .lifecycle()
            .attached()
            .is_some_and(|client| client.same_connection(original))
    );
    assert_no_supervisor_restarts(fixture);
}

#[tokio::test]
async fn failed_inventory_and_renderer_recover_on_the_same_operator_socket() {
    let (fixture, _root, browser, a, b, original, mut socket, server) = renderer_fixture().await;
    let initial = assert_initial_renderer(&mut socket).await;
    assert_inventory_recovery(&fixture, &mut socket, &a, &initial).await;
    assert_rejected_operator_input(&mut socket, &a).await;
    let failed = assert_renderer_failure(&fixture, &mut socket, &b).await;
    assert_renderer_recovery(&mut socket, &b, &failed).await;
    assert_recovered_without_restart(&browser, &fixture, &original).await;
    drop(socket);
    browser.shutdown().await;
    server.abort();
}
