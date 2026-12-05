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
    browser.close_page(id, false).await.unwrap();
    browser.shutdown().await;
    assert!(browser.lifecycle().process_state().await.unwrap().running);
    fixture.abort();
    tokio::time::sleep(Duration::from_millis(100)).await;
}
