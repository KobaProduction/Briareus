use super::*;

pub(super) async fn open_two_fixture_pages(browser: &Browser) -> (String, String) {
    let a = browser
        .open("https://fixture.example/a".into(), String::new())
        .await
        .unwrap();
    let b = browser
        .open("https://fixture.example/b".into(), String::new())
        .await
        .unwrap();
    (
        a["page_id"].as_str().unwrap().into(),
        b["page_id"].as_str().unwrap().into(),
    )
}

async fn live_frame_setup() -> (
    Fixture,
    tempfile::TempDir,
    Browser,
    String,
    String,
    OperatorWs,
    tokio::task::JoinHandle<()>,
) {
    let fixture = Fixture::new().await;
    fixture.state.suppress_frames.store(true, Ordering::Relaxed);
    fixture
        .state
        .screenshot_delay
        .store(1500, Ordering::Relaxed);
    let (root, browser) = browser_fixture(&fixture);
    let (a, b) = open_two_fixture_pages(&browser).await;
    let (socket, server) = live_operator_socket(&browser).await;
    (fixture, root, browser, a, b, socket, server)
}

async fn send_correlated_selections(socket: &mut OperatorWs, a: &str, b: &str) {
    for (id, request) in [(a, "select:1"), (b, "select:2"), (a, "select:3")] {
        operator_send(
            socket,
            json!({
                "type":"select_page","page_id":id,"request_id":request
            }),
        )
        .await;
    }
}

fn assert_selection_generations(
    acknowledgments: &[(String, String)],
    generations: &[String],
    a: &str,
    b: &str,
) {
    assert_eq!(
        acknowledgments,
        &[
            ("select:1".into(), a.into()),
            ("select:2".into(), b.into()),
            ("select:3".into(), a.into()),
        ]
    );
    assert_ne!(generations[0], generations[2]);
    assert_ne!(generations[1], generations[2]);
}

fn record_selection_state(
    value: &Value,
    acknowledgments: &mut Vec<(String, String)>,
    generations: &mut Vec<String>,
) {
    if value["type"] != "state" {
        return;
    }
    generations.push(value["stream_id"].as_str().unwrap().into());
    acknowledgments.push((
        value["request_id"].as_str().unwrap().into(),
        value["selected_page_id"].as_str().unwrap().into(),
    ));
}

pub(super) fn assert_restored_locked_page(restored: &Value, previous_id: &str) -> String {
    assert_eq!(restored["page_count"], 1);
    assert_eq!(restored["can_reopen_closed_tab"], false);
    assert_eq!(restored["pages"][0]["label"], "Restored fixture");
    assert_eq!(restored["pages"][0]["page_agent_access"], false);
    let id = restored["selected_page_id"].as_str().unwrap();
    assert_ne!(id, previous_id);
    id.into()
}

async fn assert_live_selection_acknowledgments(socket: &mut OperatorWs, a: &str, b: &str) {
    send_correlated_selections(socket, a, b).await;
    let mut acknowledgments = Vec::new();
    let mut generations = Vec::new();
    let frame = operator_until(socket, Duration::from_millis(1200), |value| {
        assert_ne!(value["type"], "error");
        record_selection_state(value, &mut acknowledgments, &mut generations);
        value["type"] == "frame" && acknowledgments.len() == 3
    })
    .await;
    assert_eq!(frame["stream_id"], generations[2]);
    assert_selection_generations(&acknowledgments, &generations, a, b);
    assert_eq!(frame["page_id"], a);
    assert_eq!(frame["data"], "fixture-live-during-fallback");
}

#[tokio::test]
async fn live_frame_preempts_slow_screenshot_and_selection_ack_is_correlated() {
    let (_fixture, _root, browser, a, b, mut socket, server) = live_frame_setup().await;
    assert_live_selection_acknowledgments(&mut socket, &a, &b).await;
    drop(socket);
    browser.shutdown().await;
    server.abort();
}

async fn send_operator_moves(browser: &Browser, id: &str) {
    for _ in 0..5 {
        let (_lease, page) = browser.operator_input_session(id).await.unwrap();
        page.call(
            "Input.dispatchMouseEvent",
            json!({
                "type":"mouseMoved","x":1,"y":1
            }),
        )
        .await
        .unwrap();
    }
}

fn assert_no_inventory_queries(fixture: &Fixture, before: usize) {
    let requests = fixture.state.requests.lock().unwrap();
    assert_eq!(requests.len() - before, 5);
    assert!(
        requests[before..]
            .iter()
            .all(|request| request["method"] == "Input.dispatchMouseEvent")
    );
}

#[tokio::test]
async fn selected_operator_input_uses_cached_target_without_global_inventory_queries() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let id = open_fixture_page(&browser).await;
    let before = fixture.state.requests.lock().unwrap().len();
    send_operator_moves(&browser, &id).await;
    assert_no_inventory_queries(&fixture, before);
    browser.shutdown().await;
}
