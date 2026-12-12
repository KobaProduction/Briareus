//! Opt-in acceptance against an isolated, operator-provisioned Chromium.
//! Run only with disposable profile, workspace and transfer storage. The
//! ordinary test suite never connects to a real browser.
use axum::{
    Router,
    http::header,
    response::{Html, IntoResponse},
    routing::get,
};
use briareus_playwright::{
    browser::{Browser, Interaction, ScreenshotOptions},
    settings::Settings,
};
use serde_json::Value;
use std::{path::PathBuf, time::Duration};

const HTML: &str = r#"<!doctype html><html><head><title>Native Playwright fixture</title></head>
<body><h1>Native fixture</h1>
<input id="text" aria-label="Fixture text" value="old">
<input id="password" type="password" aria-label="Password" value="fixture-only-secret">
<select aria-label="Choice"><option value="a">A</option><option value="b">B</option></select>
<button id="apply" onclick="document.getElementById('result').textContent=document.getElementById('text').value">Apply</button>
<input type="file" aria-label="Upload fixture" onchange="document.getElementById('file').textContent=this.files[0]?.name||''">
<div id="result">waiting</div><div id="file"></div>
<div style="position:relative;width:200px;height:40px"><button id="blocked" style="width:200px;height:40px" onclick="document.getElementById('result').textContent='unexpected'">Blocked</button><div style="position:absolute;inset:0;z-index:5;background:rgba(0,0,0,0.2)">Overlay</div></div>
<a href="/download" download>Download fixture</a>
<button id="operator-probe" style="position:fixed;left:480px;top:50px;width:180px;height:60px" onclick="this.dataset.clicks=String(Number(this.dataset.clicks||0)+1);this.textContent='Clicked '+this.dataset.clicks;this.style.background=Number(this.dataset.clicks)%2?'lime':'red'">Operator probe</button>
<input id="operator-edit" aria-label="Operator edit" style="position:fixed;left:480px;top:130px;width:180px;height:60px" onfocus="this.style.background='yellow'" oninput="this.style.background='cyan'">
</body></html>"#;

fn reference(snapshot: &Value, name: &str) -> String {
    snapshot["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == name)
        .unwrap_or_else(|| panic!("missing ref {name}: {snapshot}"))["ref"]
        .as_str()
        .unwrap()
        .into()
}
type RealWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

fn assert_isolated_settings() -> Settings {
    assert_eq!(
        std::env::var("BRIAREUS_ISOLATED_BROWSER_TEST").as_deref(),
        Ok("1")
    );
    let settings = Settings::from_env().unwrap();
    assert_eq!(settings.workspace, PathBuf::from("/workspace"));
    assert_eq!(settings.profile_dir, PathBuf::from("/browser/profile"));
    assert_eq!(settings.cdp_url, "http://127.0.0.1:9222");
    settings
}

fn download_response() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/plain"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=fixture.txt",
            ),
        ],
        "native download bytes",
    )
        .into_response()
}

async fn real_http_fixture() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/", get(|| async { Html(HTML) }))
        .route("/download", get(|| async { download_response() }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

async fn real_chromium_fixture() -> (Browser, String, tokio::task::JoinHandle<()>) {
    let settings = assert_isolated_settings();
    let (url, fixture) = real_http_fixture().await;
    let browser = Browser::new(settings).unwrap();
    assert_eq!(browser.status().await.unwrap()["context_usable"], false);
    let initial = browser.pages().await.unwrap();
    eprintln!("real Chromium attached: {} initial pages", initial["count"]);
    let opened = browser.open(url, String::new()).await.unwrap();
    assert_eq!(opened["http_status"], 200, "{opened}");
    let id = opened["page_id"].as_str().unwrap().to_owned();
    eprintln!("navigation succeeded");
    (browser, id, fixture)
}

async fn assert_sensitive_snapshot(browser: &Browser, id: &str) -> Value {
    let snapshot = browser.snapshot(id.into(), None, None).await.unwrap();
    assert!(
        snapshot["text"]
            .as_str()
            .unwrap()
            .contains("Native fixture")
    );
    assert!(!snapshot.to_string().contains("fixture-only-secret"));
    snapshot
}

async fn fill_fixture_form(browser: &Browser, id: &str, snapshot: &Value) {
    browser
        .interact(
            id.into(),
            Interaction::Fill {
                reference: reference(snapshot, "Fixture text"),
                value: "Rust input".into(),
                press_enter: false,
            },
        )
        .await
        .unwrap();
}

async fn select_fixture_choice(browser: &Browser, id: &str, snapshot: &Value) {
    browser
        .interact(
            id.into(),
            Interaction::Select {
                reference: reference(snapshot, "Choice"),
                value: "b".into(),
            },
        )
        .await
        .unwrap();
}

async fn fill_and_select(browser: &Browser, id: &str, snapshot: &Value) {
    fill_fixture_form(browser, id, snapshot).await;
    select_fixture_choice(browser, id, snapshot).await;
}

async fn click_apply(browser: &Browser, id: &str, snapshot: &Value) {
    browser
        .interact(
            id.into(),
            Interaction::Click {
                reference: reference(snapshot, "Apply"),
            },
        )
        .await
        .unwrap();
}

async fn assert_overlay_rejected(browser: &Browser, id: &str, snapshot: &Value) {
    assert!(matches!(
        browser
            .interact(
                id.into(),
                Interaction::Click {
                    reference: reference(snapshot, "Blocked"),
                }
            )
            .await,
        Err(briareus_playwright::browser::BrowserError::Page(
            briareus_playwright::page::PageError::Overlay
        ))
    ));
}

async fn assert_native_form_interactions(browser: &Browser, id: &str) -> Value {
    let initial = assert_sensitive_snapshot(browser, id).await;
    fill_and_select(browser, id, &initial).await;
    click_apply(browser, id, &initial).await;
    let updated = browser.snapshot(id.into(), None, None).await.unwrap();
    assert!(updated["text"].as_str().unwrap().contains("Rust input"));
    assert_overlay_rejected(browser, id, &updated).await;
    eprintln!("input, select, click and overlay rejection succeeded");
    updated
}

async fn assert_real_upload(browser: &Browser, id: &str, snapshot: &Value) {
    std::fs::write(
        browser.settings().workspace.join("upload.txt"),
        b"upload fixture",
    )
    .unwrap();
    browser
        .interact(
            id.into(),
            Interaction::Upload {
                reference: reference(snapshot, "Upload fixture"),
                workspace_path: "upload.txt".into(),
            },
        )
        .await
        .unwrap();
    let updated = browser.snapshot(id.into(), None, None).await.unwrap();
    assert!(updated["text"].as_str().unwrap().contains("upload.txt"));
}

async fn assert_real_screenshot(browser: &Browser, id: &str) {
    let image = browser
        .screenshot(
            id.into(),
            "image.png".into(),
            ScreenshotOptions {
                full_page: true,
                overwrite: false,
            },
        )
        .await
        .unwrap();
    assert!(image["size_bytes"].as_u64().unwrap() > 100);
}

async fn assert_real_download(browser: &Browser, id: &str, snapshot: &Value) {
    let saved = browser
        .download(
            id.into(),
            reference(snapshot, "Download fixture"),
            "received.txt".into(),
            false,
        )
        .await
        .unwrap();
    assert_eq!(saved["suggested_filename"], "fixture.txt");
    assert_eq!(
        std::fs::read(browser.settings().workspace.join("received.txt")).unwrap(),
        b"native download bytes"
    );
}

async fn assert_real_transfers(browser: &Browser, id: &str, snapshot: &Value) {
    assert_real_upload(browser, id, snapshot).await;
    assert_real_screenshot(browser, id).await;
    assert_real_download(browser, id, snapshot).await;
    eprintln!("upload, PNG screenshot and CDP download succeeded");
}

async fn wait_and_reload_real_page(browser: &Browser, id: &str) {
    browser
        .interact(
            id.into(),
            Interaction::Wait {
                state: "networkidle".into(),
                timeout_seconds: 5.,
            },
        )
        .await
        .unwrap();
    browser
        .interact(id.into(), Interaction::Reload)
        .await
        .unwrap();
}

async fn assert_real_navigation_actions(browser: &Browser, id: &str) {
    let measured = browser
        .interact(
            id.into(),
            Interaction::Viewport {
                width: 1024,
                height: 768,
            },
        )
        .await
        .unwrap();
    assert_eq!(measured["viewport"]["width"], 1024);
    wait_and_reload_real_page(browser, id).await;
    eprintln!("viewport, networkidle and reload succeeded");
}

async fn assert_background_visibility(browser: &Browser, id: &str) -> String {
    let second = browser
        .open("chrome://newtab/".into(), String::new())
        .await
        .unwrap();
    let second_id = second["page_id"].as_str().unwrap().to_owned();
    {
        let (_activity, page) = browser.page_session(&second_id, true).await.unwrap();
        page.call("Page.bringToFront", serde_json::json!({}))
            .await
            .unwrap();
    }
    let (_activity, page) = browser.page_session(id, true).await.unwrap();
    assert_eq!(
        page.evaluate("document.visibilityState").await.unwrap(),
        "hidden"
    );
    second_id
}

async fn real_operator_socket(browser: &Browser) -> (RealWs, tokio::task::JoinHandle<()>) {
    use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/operator/ws", listener.local_addr().unwrap());
    let app = briareus_playwright::operator::router(browser.clone(), "fixture-operator".into());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut request = endpoint.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer fixture-operator".parse().unwrap());
    let socket = connect_async(request).await.unwrap().0;
    (socket, server)
}

async fn real_ws_next(socket: &mut RealWs) -> Value {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    loop {
        if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

async fn real_ws_send(socket: &mut RealWs, value: Value) {
    use futures_util::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn real_ws_until(
    socket: &mut RealWs,
    deadline: Duration,
    mut predicate: impl FnMut(&Value) -> bool,
) -> Value {
    tokio::time::timeout(deadline, async {
        loop {
            let response = real_ws_next(socket).await;
            if predicate(&response) {
                return response;
            }
        }
    })
    .await
    .unwrap()
}

async fn real_ws_kind(socket: &mut RealWs, kind: &str) -> Value {
    real_ws_until(socket, Duration::from_secs(5), |value| {
        value["type"] == kind
    })
    .await
}

fn assert_real_operator_message(value: &Value) {
    assert!(
        !matches!(
            value["type"].as_str(),
            Some("error" | "state_unavailable" | "stream_unavailable")
        ),
        "operator input failed: {value}"
    );
}

fn assert_real_jpeg(frame: &Value, started: tokio::time::Instant) {
    let data = frame["data"].as_str().unwrap();
    assert!(data.starts_with("/9j/"), "expected JPEG");
    assert!(data.len() > 100);
    eprintln!(
        "operator selection to first JPEG: {} ms",
        started.elapsed().as_millis()
    );
}

async fn select_real_operator_frame(socket: &mut RealWs, target: &str) -> Value {
    let started = tokio::time::Instant::now();
    real_ws_send(
        socket,
        serde_json::json!({"type":"select_page","page_id":target}),
    )
    .await;
    let mut selected = false;
    let frame = real_ws_until(socket, Duration::from_secs(5), |value| {
        assert_real_operator_message(value);
        if value["type"] == "state" && value["selected_page_id"] == target {
            selected = true;
        }
        selected && value["type"] == "frame" && value["page_id"] == target
    })
    .await;
    assert_real_jpeg(&frame, started);
    frame
}

fn operator_input_commands(id: &str, edit: &str, barrier: &str) -> Vec<Value> {
    let mut commands = Vec::new();
    for y in [80, 160] {
        for (event, button, buttons) in [
            ("mouseMoved", "none", 0),
            ("mousePressed", "left", 1),
            ("mouseReleased", "left", 0),
        ] {
            commands.push(serde_json::json!({
                "type":"mouse","page_id":id,"event":event,"x":570,"y":y,
                "button":button,"buttons":buttons,"click_count":1
            }));
        }
    }
    commands.push(serde_json::json!({"type":"key","page_id":id,"key":"Control+a"}));
    commands.push(serde_json::json!({"type":"text","page_id":id,"text":edit}));
    commands.push(serde_json::json!({"type":"refresh_state","request_id":barrier}));
    commands
}

async fn assert_real_input_ack(socket: &mut RealWs, id: &str, frame: &Value, barrier: &str) {
    let mut acknowledged = false;
    let mut updated = false;
    real_ws_until(socket, Duration::from_secs(3), |value| {
        assert_real_operator_message(value);
        if value["type"] == "state" && value["request_id"] == barrier {
            acknowledged = true;
        }
        if value["type"] == "frame"
            && value["page_id"] == id
            && value["stream_id"] == frame["stream_id"]
            && value["data"] != frame["data"]
        {
            updated = true;
        }
        acknowledged && updated
    })
    .await;
}

async fn assert_real_input_dom(browser: &Browser, id: &str, count: i32, edit: &str) {
    let (_activity, page) = browser.page_session(id, true).await.unwrap();
    let actual = page.evaluate("({clicks:Number(document.querySelector('#operator-probe').dataset.clicks||0),focused:document.activeElement?.id,value:document.querySelector('#operator-edit').value})")
        .await.unwrap();
    assert_eq!(actual["clicks"], count);
    assert_eq!(actual["focused"], "operator-edit");
    assert_eq!(actual["value"], edit);
}

async fn assert_real_operator_edit(
    browser: &Browser,
    socket: &mut RealWs,
    id: &str,
    frame: &Value,
    count: i32,
) {
    let edit = format!("operator-{count}");
    let barrier = format!("input-barrier:{count}");
    let started = tokio::time::Instant::now();
    let commands = operator_input_commands(id, &edit, &barrier);
    let work = async {
        for command in commands {
            real_ws_send(socket, command).await;
        }
        assert_real_input_ack(socket, id, frame, &barrier).await;
        assert_real_input_dom(browser, id, count, &edit).await;
    };
    tokio::time::timeout(Duration::from_secs(3), work)
        .await
        .expect("background operator input or frame stalled");
    eprintln!(
        "operator click, focus, editing and changed JPEG: {} ms",
        started.elapsed().as_millis()
    );
}

async fn assert_operator_selections(
    browser: &Browser,
    socket: &mut RealWs,
    id: &str,
    second: &str,
) {
    let mut clicks = 0;
    for target in [second, id, second, id] {
        let frame = select_real_operator_frame(socket, target).await;
        if target == id {
            assert_eq!(frame["metadata"]["deviceWidth"].as_f64(), Some(1024.));
            assert_eq!(frame["metadata"]["deviceHeight"].as_f64(), Some(768.));
            clicks += 1;
            assert_real_operator_edit(browser, socket, id, &frame, clicks).await;
        }
    }
}

async fn send_rapid_refresh(socket: &mut RealWs, id: &str) {
    real_ws_send(
        socket,
        serde_json::json!({
            "type":"refresh_state","request_id":id
        }),
    )
    .await;
}

async fn send_rapid_select(socket: &mut RealWs, target: &str, request_id: &str) {
    real_ws_send(
        socket,
        serde_json::json!({
            "type":"select_page","page_id":target,"request_id":request_id
        }),
    )
    .await;
}

async fn send_rapid_operator_selections(
    socket: &mut RealWs,
    id: &str,
    second: &str,
) -> Vec<(String, String)> {
    let mut expected = Vec::new();
    for index in 0..12 {
        let target = if index % 2 == 0 { second } else { id };
        let request_id = format!("rapid:{index}");
        expected.push((request_id.clone(), target.into()));
        send_rapid_select(socket, target, &request_id).await;
        if index % 3 == 2 {
            let request_id = format!("rapid-refresh:{index}");
            expected.push((request_id.clone(), target.into()));
            send_rapid_refresh(socket, &request_id).await;
        }
    }
    expected
}

#[derive(Default)]
struct RapidAcks {
    received: usize,
    selected: Option<(String, String)>,
}

impl RapidAcks {
    fn observe(&mut self, value: &Value, expected: &[(String, String)]) -> bool {
        assert_real_operator_message(value);
        if value["type"] == "state" {
            assert_eq!(value["request_id"], expected[self.received].0);
            assert_eq!(value["selected_page_id"], expected[self.received].1);
            self.selected = Some((
                value["selected_page_id"].as_str().unwrap().into(),
                value["stream_id"].as_str().unwrap().into(),
            ));
            self.received += 1;
        }
        if value["type"] == "frame"
            && let Some((page, generation)) = &self.selected
        {
            assert_eq!(value["page_id"], page.as_str());
            assert_eq!(value["stream_id"], generation.as_str());
            return self.received == expected.len();
        }
        false
    }
}

async fn assert_rapid_selection_and_refresh(
    browser: &Browser,
    socket: &mut RealWs,
    id: &str,
    second: &str,
) {
    let shared = browser.lifecycle().attached().unwrap();
    let expected = send_rapid_operator_selections(socket, id, second).await;
    let mut acks = RapidAcks::default();
    real_ws_until(socket, Duration::from_secs(12), |value| {
        acks.observe(value, &expected)
    })
    .await;
    assert!(shared.same_connection(&browser.lifecycle().attached().unwrap()));
    eprintln!(
        "12 rapid selections and 4 correlated refreshes retained the same browser-wide CDP connection"
    );
}
async fn lock_real_new_tab(browser: &Browser, second: &str) {
    eprintln!(
        "isolated New Tab committed URL: {}",
        browser.summary(second, true).await.unwrap()["url"]
    );
    browser
        .set_label(second, "Locked new tab", true)
        .await
        .unwrap();
    browser
        .policy()
        .update(|policy| {
            policy.blocked_target_ids.insert(second.into());
        })
        .unwrap();
}

async fn select_locked_tab_frame(socket: &mut RealWs, second: &str) {
    real_ws_send(
        socket,
        serde_json::json!({"type":"select_page","page_id":second}),
    )
    .await;
    real_ws_until(socket, Duration::from_secs(5), |value| {
        assert_real_operator_message(value);
        value["type"] == "frame" && value["page_id"] == second
    })
    .await;
}

fn assert_closed_tab_not_published(state: &Value, id: &str) {
    assert!(
        !state["pages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|page| page["page_id"] == id)
    );
    assert_eq!(state["can_reopen_closed_tab"], true);
}

async fn assert_real_tab_close(socket: &mut RealWs, second: &str) {
    select_locked_tab_frame(socket, second).await;
    real_ws_send(
        socket,
        serde_json::json!({
            "type":"close_page","page_id":second
        }),
    )
    .await;
    let closed = real_ws_until(socket, Duration::from_secs(5), |value| {
        assert_real_operator_message(value);
        value["type"] == "state"
    })
    .await;
    assert_closed_tab_not_published(&closed, second);
}

fn assert_real_locked_reopened(state: &Value, previous: &str) -> String {
    let id = state["selected_page_id"].as_str().unwrap();
    assert_ne!(id, previous);
    let page = state["pages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|page| page["page_id"] == id)
        .unwrap();
    assert_eq!(page["label"], "Locked new tab");
    assert_eq!(page["page_agent_access"], false);
    id.into()
}

async fn assert_real_tab_reopen(browser: &Browser, socket: &mut RealWs, previous: &str) -> String {
    real_ws_send(
        socket,
        serde_json::json!({
            "type":"reopen_closed_page","request_id":"restore-test"
        }),
    )
    .await;
    let restored = real_ws_until(socket, Duration::from_secs(5), |value| {
        assert_real_operator_message(value);
        value["type"] == "state" && value["request_id"] == "restore-test"
    })
    .await;
    let id = assert_real_locked_reopened(&restored, previous);
    assert!(browser.snapshot(id.clone(), None, None).await.is_err());
    eprintln!("operator close and correlated locked New Tab restore succeeded");
    id
}

async fn assert_restored_tab_closed(socket: &mut RealWs, restored: &str) {
    real_ws_send(
        socket,
        serde_json::json!({
            "type":"close_page","page_id":restored
        }),
    )
    .await;
    real_ws_until(socket, Duration::from_secs(5), |value| {
        assert_real_operator_message(value);
        value["type"] == "state"
            && !value["pages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|page| page["page_id"] == restored)
    })
    .await;
}

async fn assert_locked_new_tab_cycle(browser: &Browser, socket: &mut RealWs, second: &str) {
    lock_real_new_tab(browser, second).await;
    assert_real_tab_close(socket, second).await;
    let restored = assert_real_tab_reopen(browser, socket, second).await;
    assert_restored_tab_closed(socket, &restored).await;
}

async fn release_real_operator(
    browser: &Browser,
    mut socket: RealWs,
    server: tokio::task::JoinHandle<()>,
) {
    real_ws_send(&mut socket, serde_json::json!({"type":"release"})).await;
    drop(socket);
    tokio::time::timeout(Duration::from_secs(5), async {
        while browser.tabs().operator_count().unwrap() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    server.abort();
}

async fn assert_final_window_keeps_browser(
    browser: &Browser,
    id: &str,
) -> briareus_playwright::cdp::Cdp {
    let client = browser.lifecycle().attached().unwrap();
    browser.close_page(id.into(), false).await.unwrap();
    let remaining = browser.pages().await.unwrap()["count"].as_u64().unwrap();
    assert_eq!(
        browser.close_all(true).await.unwrap()["closed_count"],
        remaining
    );
    let status = browser.status().await.unwrap();
    assert_eq!(status["page_count"], 0);
    assert_eq!(status["context_usable"], true);
    assert_eq!(status["process_running"], true);
    assert!(client.same_connection(&browser.lifecycle().attached().unwrap()));
    client
}

async fn assert_operator_reopens_empty_browser(
    browser: &Browser,
    client: &briareus_playwright::cdp::Cdp,
) {
    let token = browser.operator_acquire().await.unwrap();
    let empty = browser.operator_state(&token).await.unwrap();
    assert_eq!(empty["pages"], serde_json::json!([]));
    assert_eq!(empty["selected_page_id"], "");
    let page = browser.operator_open(&token, "", None).await.unwrap();
    assert_eq!(
        browser.operator_state(&token).await.unwrap()["page_count"],
        1
    );
    browser
        .operator_close(&token, page["page_id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
    assert!(client.same_connection(&browser.lifecycle().attached().unwrap()));
    browser.operator_release(&token);
}

async fn assert_real_chromium_survives_hand_shutdown(browser: &Browser, id: &str) {
    let client = assert_final_window_keeps_browser(browser, id).await;
    assert_operator_reopens_empty_browser(browser, &client).await;
    eprintln!("last tab closure, empty state and new tab reuse the same Chromium connection");
    browser.shutdown().await;
    assert!(browser.lifecycle().process_state().await.unwrap().running);
}

#[tokio::test]
#[ignore = "requires isolated Chromium, Supervisor and disposable profile/workspace/transfer storage"]
async fn real_chromium_native_interactions_and_transfers() {
    let (browser, id, fixture) = real_chromium_fixture().await;
    let snapshot = assert_native_form_interactions(&browser, &id).await;
    assert_real_transfers(&browser, &id, &snapshot).await;
    assert_real_navigation_actions(&browser, &id).await;
    let second = assert_background_visibility(&browser, &id).await;
    let (mut socket, server) = real_operator_socket(&browser).await;
    real_ws_kind(&mut socket, "state").await;
    assert_operator_selections(&browser, &mut socket, &id, &second).await;
    assert_rapid_selection_and_refresh(&browser, &mut socket, &id, &second).await;
    assert_locked_new_tab_cycle(&browser, &mut socket, &second).await;
    release_real_operator(&browser, socket, server).await;
    assert_real_chromium_survives_hand_shutdown(&browser, &id).await;
    fixture.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
}
