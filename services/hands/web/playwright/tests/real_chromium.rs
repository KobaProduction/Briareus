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
    browser::{Browser, Interaction},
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
#[tokio::test]
#[ignore = "requires isolated Chromium, Supervisor and disposable profile/workspace/transfer storage"]
async fn real_chromium_native_interactions_and_transfers() {
    assert_eq!(
        std::env::var("BRIAREUS_ISOLATED_BROWSER_TEST").as_deref(),
        Ok("1")
    );
    let settings = Settings::from_env().unwrap();
    let workspace = settings.workspace.clone();
    assert_eq!(workspace, PathBuf::from("/workspace"));
    assert_eq!(settings.profile_dir, PathBuf::from("/browser/profile"));
    assert_eq!(settings.cdp_url, "http://127.0.0.1:9222");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/", get(|| async { Html(HTML) }))
        .route(
            "/download",
            get(|| async {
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
            }),
        );
    let fixture = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let browser = Browser::new(settings).unwrap();
    assert_eq!(browser.status().await.unwrap()["context_usable"], false);
    let initial = browser.pages().await.unwrap();
    eprintln!("real Chromium attached: {} initial pages", initial["count"]);
    let opened = browser.open(url, String::new()).await.unwrap();
    assert_eq!(opened["http_status"], 200, "{opened}");
    let id = opened["page_id"].as_str().unwrap().to_owned();
    eprintln!("navigation succeeded");
    let snapshot = browser.snapshot(id.clone(), None, None).await.unwrap();
    assert!(
        snapshot["text"]
            .as_str()
            .unwrap()
            .contains("Native fixture")
    );
    assert!(!snapshot.to_string().contains("fixture-only-secret"));
    browser
        .interact(
            id.clone(),
            Interaction::Fill {
                reference: reference(&snapshot, "Fixture text"),
                value: "Rust input".into(),
                press_enter: false,
            },
        )
        .await
        .unwrap();
    browser
        .interact(
            id.clone(),
            Interaction::Select {
                reference: reference(&snapshot, "Choice"),
                value: "b".into(),
            },
        )
        .await
        .unwrap();
    browser
        .interact(
            id.clone(),
            Interaction::Click {
                reference: reference(&snapshot, "Apply"),
            },
        )
        .await
        .unwrap();
    let snapshot = browser.snapshot(id.clone(), None, None).await.unwrap();
    assert!(snapshot["text"].as_str().unwrap().contains("Rust input"));
    assert!(matches!(
        browser
            .interact(
                id.clone(),
                Interaction::Click {
                    reference: reference(&snapshot, "Blocked")
                }
            )
            .await,
        Err(briareus_playwright::browser::BrowserError::Page(
            briareus_playwright::page::PageError::Overlay
        ))
    ));
    eprintln!("input, select, click and overlay rejection succeeded");
    std::fs::write(workspace.join("upload.txt"), b"upload fixture").unwrap();
    browser
        .interact(
            id.clone(),
            Interaction::Upload {
                reference: reference(&snapshot, "Upload fixture"),
                workspace_path: "upload.txt".into(),
            },
        )
        .await
        .unwrap();
    let snapshot = browser.snapshot(id.clone(), None, None).await.unwrap();
    assert!(snapshot["text"].as_str().unwrap().contains("upload.txt"));
    let image = browser
        .screenshot(id.clone(), "image.png".into(), true, false)
        .await
        .unwrap();
    assert!(image["size_bytes"].as_u64().unwrap() > 100);
    let saved = browser
        .download(
            id.clone(),
            reference(&snapshot, "Download fixture"),
            "received.txt".into(),
            false,
        )
        .await
        .unwrap();
    assert_eq!(saved["suggested_filename"], "fixture.txt");
    assert_eq!(
        std::fs::read(workspace.join("received.txt")).unwrap(),
        b"native download bytes"
    );
    eprintln!("upload, PNG screenshot and CDP download succeeded");
    let measured = browser
        .interact(
            id.clone(),
            Interaction::Viewport {
                width: 1024,
                height: 768,
            },
        )
        .await
        .unwrap();
    assert_eq!(measured["viewport"]["width"], 1024);
    browser
        .interact(
            id.clone(),
            Interaction::Wait {
                state: "networkidle".into(),
                timeout_seconds: 5.,
            },
        )
        .await
        .unwrap();
    browser
        .interact(id.clone(), Interaction::Reload)
        .await
        .unwrap();
    eprintln!("viewport, networkidle and reload succeeded");
    // Exercise the real operator page WebSocket on two static/background
    // tabs, not only the direct MCP page session.
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message, client::IntoClientRequest},
    };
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
    {
        let (_activity, page) = browser.page_session(&id, true).await.unwrap();
        assert_eq!(
            page.evaluate("document.visibilityState").await.unwrap(),
            "hidden"
        );
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/operator/ws", listener.local_addr().unwrap());
    let app = briareus_playwright::operator::router(browser.clone(), "fixture-operator".into());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut request = endpoint.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer fixture-operator".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["type"] == "state" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    let mut operator_clicks = 0;
    for target in [&second_id, &id, &second_id, &id] {
        let start = tokio::time::Instant::now();
        socket
            .send(Message::Text(
                serde_json::json!({"type":"select_page","page_id":target})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), async {
            let mut selected = false;
            loop {
                if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                    let v: Value = serde_json::from_str(&text).unwrap();
                    if v["type"] == "error" {
                        panic!("operator error: {}", v["message"]);
                    }
                    if v["type"] == "state" && v["selected_page_id"] == target.as_str() {
                        selected = true;
                    }
                    if selected && v["type"] == "frame" && v["page_id"] == target.as_str() {
                        return v;
                    }
                }
            }
        })
        .await
        .expect("selected static tab did not receive a frame");
        let data = frame["data"].as_str().unwrap();
        assert!(data.starts_with("/9j/"), "expected JPEG");
        assert!(data.len() > 100);
        eprintln!(
            "operator selection to first JPEG: {} ms",
            start.elapsed().as_millis()
        );
        if target == &id {
            // Exact CSS coordinate mapping matters independently of JPEG DPR.
            assert_eq!(frame["metadata"]["deviceWidth"].as_f64(), Some(1024.));
            assert_eq!(frame["metadata"]["deviceHeight"].as_f64(), Some(768.));
            // An initial JPEG alone is insufficient: exercise subsequent
            // pointer acknowledgements, focus, editing and a changed frame.
            operator_clicks += 1;
            let edit = format!("operator-{operator_clicks}");
            let barrier = format!("input-barrier:{operator_clicks}");
            let started = tokio::time::Instant::now();
            let mut commands = Vec::new();
            for y in [80, 160] {
                for (event, button, buttons) in [
                    ("mouseMoved", "none", 0),
                    ("mousePressed", "left", 1),
                    ("mouseReleased", "left", 0),
                ] {
                    commands.push(serde_json::json!({"type":"mouse","page_id":id,"event":event,"x":570,"y":y,"button":button,"buttons":buttons,"click_count":1}));
                }
            }
            commands.push(serde_json::json!({"type":"key","page_id":id,"key":"Control+a"}));
            commands.push(serde_json::json!({"type":"text","page_id":id,"text":edit}));
            commands.push(serde_json::json!({"type":"refresh_state","request_id":barrier}));
            tokio::time::timeout(Duration::from_secs(3), async {
                for command in commands {
                    socket.send(Message::Text(command.to_string().into())).await.unwrap();
                }
                let mut acknowledged = false;
                let mut updated = false;
                while !acknowledged || !updated {
                    if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                        let v: Value = serde_json::from_str(&text).unwrap();
                        assert!(!matches!(v["type"].as_str(), Some("error" | "state_unavailable" | "stream_unavailable")), "operator input failed: {v}");
                        if v["type"] == "state" && v["request_id"] == barrier {
                            acknowledged = true;
                        }
                        if v["type"] == "frame" && v["page_id"] == id
                            && v["stream_id"] == frame["stream_id"] && v["data"] != frame["data"] {
                            updated = true;
                        }
                    }
                }
                let (_activity, page) = browser.page_session(&id, true).await.unwrap();
                let actual = page.evaluate("({clicks:Number(document.querySelector('#operator-probe').dataset.clicks||0),focused:document.activeElement?.id,value:document.querySelector('#operator-edit').value})").await.unwrap();
                assert_eq!(actual["clicks"], operator_clicks);
                assert_eq!(actual["focused"], "operator-edit");
                assert_eq!(actual["value"], edit);
            }).await.expect("background operator input or frame stalled");
            eprintln!(
                "operator click, focus, editing and changed JPEG: {} ms",
                started.elapsed().as_millis()
            );
        }
    }
    // Rapid A/B/A selection with inventory refreshes queued between commands.
    let shared_before = browser.lifecycle().attached().unwrap();
    let mut expected = Vec::new();
    for i in 0..12 {
        let target = if i % 2 == 0 { &second_id } else { &id };
        let request_id = format!("rapid:{i}");
        expected.push((request_id.clone(), target.clone()));
        socket
            .send(Message::Text(
                serde_json::json!({"type":"select_page","page_id":target,"request_id":request_id})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        if i % 3 == 2 {
            let request_id = format!("rapid-refresh:{i}");
            expected.push((request_id.clone(), target.clone()));
            socket
                .send(Message::Text(
                    serde_json::json!({"type":"refresh_state","request_id":request_id})
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
        }
    }
    tokio::time::timeout(Duration::from_secs(12), async {
        let mut received = 0;
        let mut selected: Option<(String, String)> = None;
        loop {
            if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert!(
                    !matches!(
                        v["type"].as_str(),
                        Some("error" | "state_unavailable" | "stream_unavailable")
                    ),
                    "unexpected operator failure: {v}"
                );
                if v["type"] == "state" {
                    assert_eq!(v["request_id"], expected[received].0);
                    assert_eq!(v["selected_page_id"], expected[received].1);
                    selected = Some((
                        v["selected_page_id"].as_str().unwrap().into(),
                        v["stream_id"].as_str().unwrap().into(),
                    ));
                    received += 1;
                }
                if v["type"] == "frame"
                    && let Some((page, generation)) = &selected
                {
                    assert_eq!(v["page_id"], page.as_str());
                    assert_eq!(v["stream_id"], generation.as_str());
                    if received == expected.len() {
                        break;
                    }
                }
            }
        }
    })
    .await
    .expect("rapid real Chromium selection did not settle");
    assert!(shared_before.same_connection(&browser.lifecycle().attached().unwrap()));
    eprintln!(
        "12 rapid selections and 4 correlated refreshes retained the same browser-wide CDP connection"
    );
    eprintln!(
        "isolated New Tab committed URL: {}",
        browser.summary(&second_id, true).await.unwrap()["url"]
    );
    browser
        .set_label(&second_id, "Locked new tab", true)
        .await
        .unwrap();
    browser
        .policy()
        .update(|p| {
            p.blocked_target_ids.insert(second_id.clone());
        })
        .unwrap();
    // Closing a selected tab must stop its frame stream before destruction.
    socket
        .send(Message::Text(
            serde_json::json!({"type":"select_page","page_id":second_id})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(v["type"], "error");
                if v["type"] == "frame" && v["page_id"] == second_id {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    socket
        .send(Message::Text(
            serde_json::json!({"type":"close_page","page_id":second_id})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(v["type"], "error", "unexpected close error: {v}");
                if v["type"] == "state" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(
        !closed["pages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["page_id"] == second_id)
    );
    assert_eq!(closed["can_reopen_closed_tab"], true);
    socket
        .send(Message::Text(
            serde_json::json!({"type":"reopen_closed_page","request_id":"restore-test"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let restored = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(v["type"], "error", "unexpected restore error: {v}");
                if v["type"] == "state" && v["request_id"] == "restore-test" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    let restored_id = restored["selected_page_id"].as_str().unwrap().to_owned();
    assert_ne!(restored_id, second_id);
    let restored_page = restored["pages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["page_id"] == restored_id)
        .unwrap();
    assert_eq!(restored_page["label"], "Locked new tab");
    assert_eq!(restored_page["page_agent_access"], false);
    assert!(
        browser
            .snapshot(restored_id.clone(), None, None)
            .await
            .is_err()
    );
    eprintln!("operator close and correlated locked New Tab restore succeeded");
    socket
        .send(Message::Text(
            serde_json::json!({"type":"close_page","page_id":restored_id})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(v["type"], "error");
                if v["type"] == "state"
                    && !v["pages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|p| p["page_id"] == restored_id)
                {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    socket
        .send(Message::Text(r#"{"type":"release"}"#.into()))
        .await
        .unwrap();
    drop(socket);
    tokio::time::timeout(Duration::from_secs(5), async {
        while browser.tabs().operator_count().unwrap() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    server.abort();

    // Real Linux Chromium exits if its final window is closed. Verify the
    // managed empty state while retaining the same browser-wide connection.
    let client = browser.lifecycle().attached().unwrap();
    browser.close_page(id, false).await.unwrap();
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
    eprintln!("last tab closure, empty state and new tab reuse the same Chromium connection");
    browser.shutdown().await;
    assert!(browser.lifecycle().process_state().await.unwrap().running);
    fixture.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
}
