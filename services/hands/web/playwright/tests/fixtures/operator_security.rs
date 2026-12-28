use super::*;

pub(super) async fn operator_until(
    socket: &mut OperatorWs,
    deadline: Duration,
    mut predicate: impl FnMut(&Value) -> bool,
) -> Value {
    tokio::time::timeout(deadline, async {
        loop {
            let response = operator_read(socket).await;
            if predicate(&response) {
                return response;
            }
        }
    })
    .await
    .unwrap()
}

async fn operator_request_id(socket: &mut OperatorWs, request_id: &str) -> Value {
    operator_until(socket, WAIT, |value| value["request_id"] == request_id).await
}

async fn static_operator_setup() -> (
    Fixture,
    tempfile::TempDir,
    Browser,
    String,
    OperatorWs,
    tokio::task::JoinHandle<()>,
) {
    let fixture = Fixture::new().await;
    fixture.state.suppress_frames.store(true, Ordering::Relaxed);
    let (root, browser) = browser_fixture(&fixture);
    let id = open_fixture_page(&browser).await;
    let (endpoint, server) = operator_listener(&browser).await;
    let socket = operator_socket(&endpoint).await;
    (fixture, root, browser, id, socket, server)
}

async fn assert_static_first_fallback(socket: &mut OperatorWs, id: &str) {
    let start = tokio::time::Instant::now();
    let mut got_state = false;
    let frame = operator_until(socket, Duration::from_secs(2), |value| {
        if value["type"] == "state" {
            got_state = true;
        }
        value["type"] == "frame"
    })
    .await;
    assert!(got_state, "state must precede selected-target frame");
    assert_eq!(frame["data"], "fixture-fallback-jpeg");
    assert_eq!(frame["page_id"], id);
    assert_eq!(frame["metadata"]["deviceWidth"].as_f64(), Some(1024.));
    assert_eq!(frame["metadata"]["deviceHeight"].as_f64(), Some(768.));
    assert!(start.elapsed() < Duration::from_secs(2));
}

async fn assert_static_viewport(socket: &mut OperatorWs) {
    operator_send(socket, json!({"type":"refresh_state"})).await;
    let state = operator_kind(socket, "state", WAIT).await;
    assert_eq!(state["viewport"], json!({"width":1024,"height":768}));
    assert_eq!(state["capabilities"]["connection_info"], true);
}

fn assert_security_projection(request_id: &str, response: &Value, id: &str) {
    match request_id {
        "security-ok" => {
            assert_eq!(response["type"], "connection_info");
            assert_eq!(response["page_id"], id);
            assert_eq!(response["info"]["state"], "secure");
            assert_eq!(response["info"]["certificate"]["issuer"], "Fixture CA");
            assert!(!response.to_string().contains("raw-certificate-chain"));
        }
        "security-stale-url" => {
            assert_eq!(response["type"], "connection_info");
            assert!(response["info"].is_null());
        }
        _ => assert_eq!(response["type"], "error"),
    }
}

pub(super) fn assert_no_supervisor_restarts(fixture: &Fixture) {
    assert_eq!(
        fixture
            .state
            .rpc
            .lock()
            .unwrap()
            .iter()
            .filter(|method| method.contains("startProcess") || method.contains("stopProcess"))
            .count(),
        0
    );
}

async fn assert_one_security_response(
    socket: &mut OperatorWs,
    request_id: &str,
    id: &str,
    url: &str,
) {
    let page = if request_id == "security-other-target" {
        "stale-target"
    } else {
        id
    };
    operator_send(
        socket,
        json!({
            "type":"connection_info","page_id":page,"request_id":request_id,"url":url
        }),
    )
    .await;
    let response = operator_request_id(socket, request_id).await;
    assert_security_projection(request_id, &response, id);
}

fn assert_security_is_read_only(fixture: &Fixture) {
    assert_eq!(fixture_request_count(&fixture.state, "Security.enable"), 1);
    assert!(
        !fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| {
                request["method"]
                    .as_str()
                    .is_some_and(|name| name.starts_with("Security.set"))
            })
    );
}

async fn assert_static_security(fixture: &Fixture, socket: &mut OperatorWs, id: &str) {
    for (request_id, url) in [
        ("security-ok", "https://fixture.example/page"),
        ("security-stale-url", "https://fixture.example/other"),
        ("security-other-target", "https://fixture.example/page"),
    ] {
        assert_one_security_response(socket, request_id, id, url).await;
    }
    assert_security_is_read_only(fixture);
}

async fn assert_stale_navigation_denied(fixture: &Fixture, socket: &mut OperatorWs) {
    fixture
        .state
        .navigation_delay
        .store(1200, Ordering::Relaxed);
    let before = fixture_request_count(&fixture.state, "Page.navigate");
    require_stale_navigation_error(socket).await;
    assert_eq!(
        fixture_request_count(&fixture.state, "Page.navigate"),
        before
    );
}

async fn assert_navigation_completion(socket: &mut OperatorWs, id: &str) {
    let completed = operator_kind(socket, "navigation_complete", WAIT).await;
    assert_eq!(completed["request_id"], "navigation-test");
    assert_eq!(completed["page_id"], id);
}

async fn send_slow_navigation(socket: &mut OperatorWs, id: &str) {
    operator_send(
        socket,
        json!({
            "type":"navigate","page_id":id,"url":"https://fixture.example/slow",
            "request_id":"navigation-test"
        }),
    )
    .await;
}

async fn assert_frame_precedes_navigation_commit(socket: &mut OperatorWs, id: &str) {
    send_slow_navigation(socket, id).await;
    let during = operator_until(socket, Duration::from_millis(800), |value| {
        assert_ne!(
            value["type"], "navigation_complete",
            "frame must not wait for DOMContentLoaded"
        );
        value["type"] == "frame"
    })
    .await;
    assert_eq!(during["data"], "fixture-during-navigation");
    assert_eq!(during["page_id"], id);
    assert_navigation_completion(socket, id).await;
}

async fn assert_native_viewport_override(browser: &Browser, id: &str) {
    let resized = browser
        .interact(
            id.into(),
            Interaction::Viewport {
                width: 913,
                height: 517,
            },
        )
        .await
        .unwrap();
    assert_eq!(resized["viewport"], json!({"width":913,"height":517}));
    assert_eq!(resized["viewport_revision"], 1);
    assert!(!browser.tabs().observe_frame(id, 0, Some((1024., 768.))));
}

async fn assert_operator_resized_frame(socket: &mut OperatorWs, id: &str) {
    operator_send(socket, json!({"type":"refresh_state"})).await;
    let mut confirmed = false;
    let frame = operator_until(socket, WAIT, |value| {
        if value["type"] == "state" && value["viewport_revision"] == 1 {
            assert_eq!(value["selected_page_id"], id);
            assert_eq!(value["viewport"], json!({"width":913,"height":517}));
            confirmed = true;
        }
        confirmed && value["type"] == "frame"
    })
    .await;
    assert_eq!(frame["page_id"], id);
    assert_eq!(frame["viewport_revision"], 1);
    assert_eq!(frame["metadata"]["deviceWidth"].as_f64(), Some(913.));
    assert_eq!(frame["metadata"]["deviceHeight"].as_f64(), Some(517.));
}

fn assert_screencast_socket_isolated(fixture: &Fixture, streams_before: usize) {
    let requests = fixture.state.requests.lock().unwrap();
    let stream: Vec<_> = requests
        .iter()
        .filter(|request| {
            matches!(
                request["method"].as_str(),
                Some("Emulation.setFocusEmulationEnabled" | "Page.startScreencast")
            )
        })
        .collect();
    assert_eq!(stream.len(), (streams_before + 1) * 2);
    for pair in stream.chunks_exact(2) {
        assert_eq!(pair[0]["method"], "Emulation.setFocusEmulationEnabled");
        assert_eq!(pair[0]["params"]["enabled"], true);
        assert_eq!(pair[1]["method"], "Page.startScreencast");
        assert!(pair[0].get("sessionId").is_none());
        assert!(pair[1].get("sessionId").is_none());
    }
}

async fn assert_static_resize_without_restart(
    fixture: &Fixture,
    browser: &Browser,
    socket: &mut OperatorWs,
    id: &str,
) {
    let before = fixture_request_count(&fixture.state, "Page.startScreencast");
    assert_native_viewport_override(browser, id).await;
    assert_operator_resized_frame(socket, id).await;
    assert_eq!(
        fixture_request_count(&fixture.state, "Page.startScreencast"),
        before + 1
    );
    assert_screencast_socket_isolated(fixture, before);
    assert_no_supervisor_restarts(fixture);
}

#[tokio::test]
async fn static_tab_gets_first_frame_and_navigation_does_not_block_stream() {
    let (fixture, _root, browser, id, mut socket, server) = static_operator_setup().await;
    assert_static_first_fallback(&mut socket, &id).await;
    assert_static_viewport(&mut socket).await;
    assert_static_security(&fixture, &mut socket, &id).await;
    assert_stale_navigation_denied(&fixture, &mut socket).await;
    assert_frame_precedes_navigation_commit(&mut socket, &id).await;
    assert_static_resize_without_restart(&fixture, &browser, &mut socket, &id).await;
    release_operator_socket(&mut socket, &browser).await;
    drop(socket);
    browser.shutdown().await;
    server.abort();
}
