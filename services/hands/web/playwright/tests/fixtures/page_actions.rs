use super::*;

fn snapshot_evaluations(state: &FixtureState) -> usize {
    state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| {
            request["method"] == "Runtime.evaluate"
                && request["params"]["expression"]
                    .as_str()
                    .unwrap_or("")
                    .contains("const body = document.body")
        })
        .count()
}

fn assert_sanitized_snapshot_error(error: &briareus_playwright::browser::BrowserError) {
    assert!(matches!(
        error,
        briareus_playwright::browser::BrowserError::Snapshot {
            stage: "evaluate",
            source: _
        }
    ));
    assert_eq!(error.failure_category(), "javascript_exception");
    assert!(!error.to_string().contains("synthetic-private-page-content"));
}

async fn assert_snapshot_evaluation_error(fixture: &Fixture, browser: &Browser, id: &str) {
    fixture
        .state
        .fail_snapshot_evaluation_once
        .store(true, Ordering::Relaxed);
    let before = snapshot_evaluations(&fixture.state);
    let error = browser
        .snapshot(id.into(), Some(100), Some(10))
        .await
        .unwrap_err();
    assert_sanitized_snapshot_error(&error);
    assert_eq!(
        snapshot_evaluations(&fixture.state) - before,
        1,
        "failed snapshot must not be automatically replayed"
    );
}

fn assert_snapshot_socket_is_independent(fixture: &Fixture) {
    let requests = fixture.state.requests.lock().unwrap();
    let evaluations: Vec<_> = requests
        .iter()
        .filter(|request| {
            request["method"] == "Runtime.evaluate"
                && request["params"]["expression"]
                    .as_str()
                    .unwrap_or("")
                    .contains("const body = document.body")
        })
        .collect();
    assert_eq!(evaluations.len(), 2);
    assert!(
        evaluations
            .iter()
            .all(|request| request.get("sessionId").is_none()),
        "DOM snapshot must use a dedicated page socket, never the global CDP session"
    );
}

#[tokio::test]
async fn snapshot_failure_reports_exact_stage_without_replaying_or_leaking_page_text() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let id = open_fixture_page(&browser).await;
    assert_snapshot_evaluation_error(&fixture, &browser, &id).await;
    let recovery = browser.snapshot(id, Some(100), Some(10)).await.unwrap();
    assert_eq!(recovery["text"], "fixture body");
    assert_snapshot_socket_is_independent(&fixture);
    browser.shutdown().await;
}

fn mouse_press_count(state: &FixtureState) -> usize {
    state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| {
            request["method"] == "Input.dispatchMouseEvent"
                && request["params"]["type"] == "mousePressed"
        })
        .count()
}

fn focus_mouse_sequence(state: &FixtureState) -> Vec<String> {
    state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| match request["method"].as_str()? {
            "Emulation.setFocusEmulationEnabled" => {
                Some(format!("focus:{}", request["params"]["enabled"].as_bool()?))
            }
            "Input.dispatchMouseEvent" => {
                Some(format!("mouse:{}", request["params"]["type"].as_str()?))
            }
            _ => None,
        })
        .collect()
}

fn assert_click_focus_sequence(fixture: &Fixture) {
    assert_eq!(
        focus_mouse_sequence(&fixture.state),
        [
            "focus:true",
            "mouse:mouseMoved",
            "mouse:mousePressed",
            "mouse:mouseReleased",
            "focus:false",
        ],
        "background-tab click must emulate focus only for its CDP input sequence"
    );
}

async fn assert_single_background_click(fixture: &Fixture, browser: &Browser, id: &str) -> usize {
    browser
        .interact(
            id.into(),
            Interaction::Click {
                reference: "e1".into(),
            },
        )
        .await
        .unwrap();
    let pressed = mouse_press_count(&fixture.state);
    assert_eq!(pressed, 1);
    assert_click_focus_sequence(fixture);
    pressed
}

async fn assert_overlay_does_not_repeat_click(
    fixture: &Fixture,
    browser: &Browser,
    id: &str,
    pressed: usize,
) {
    let blocked = browser
        .interact(
            id.into(),
            Interaction::Click {
                reference: "e2".into(),
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        blocked,
        briareus_playwright::browser::BrowserError::Page(
            briareus_playwright::page::PageError::Overlay
        )
    ));
    assert_eq!(mouse_press_count(&fixture.state), pressed);
}

async fn fill_fixture_input(browser: &Browser, id: &str) {
    browser
        .interact(
            id.into(),
            Interaction::Fill {
                reference: "e1".into(),
                value: "fixture text".into(),
                press_enter: true,
            },
        )
        .await
        .unwrap();
}

async fn press_fixture_shortcut(browser: &Browser, id: &str) {
    browser
        .interact(
            id.into(),
            Interaction::Press {
                reference: "e1".into(),
                key: "Control+A".into(),
            },
        )
        .await
        .unwrap();
}

async fn assert_fill_and_press(browser: &Browser, id: &str) {
    fill_fixture_input(browser, id).await;
    press_fixture_shortcut(browser, id).await;
}

fn focus_changes(state: &FixtureState) -> Vec<Option<bool>> {
    state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == "Emulation.setFocusEmulationEnabled")
        .map(|request| request["params"]["enabled"].as_bool())
        .collect()
}

async fn assert_restored_keyboard_focus(fixture: &Fixture, browser: &Browser, id: &str) {
    assert_fill_and_press(browser, id).await;
    assert_eq!(
        focus_changes(&fixture.state),
        [
            Some(true),
            Some(false),
            Some(true),
            Some(false),
            Some(true),
            Some(false),
        ],
        "click, fill and press must each restore background-tab focus"
    );
}

async fn select_fixture_option(browser: &Browser, id: &str) {
    let selected = browser
        .interact(
            id.into(),
            Interaction::Select {
                reference: "e1".into(),
                value: "option".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(selected["selected"], json!(["option"]));
}

async fn upload_fixture_file(browser: &Browser, id: &str, root: &std::path::Path) {
    std::fs::write(root.join("workspace/upload.txt"), b"upload").unwrap();
    browser
        .interact(
            id.into(),
            Interaction::Upload {
                reference: "e1".into(),
                workspace_path: "upload.txt".into(),
            },
        )
        .await
        .unwrap();
}

async fn assert_select_and_upload(
    fixture: &Fixture,
    browser: &Browser,
    id: &str,
    root: &std::path::Path,
) {
    select_fixture_option(browser, id).await;
    upload_fixture_file(browser, id, root).await;
    assert!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request["method"] == "DOM.setFileInputFiles")
    );
}

fn assert_capture_properties(capture: &Value) {
    assert_eq!(capture["params"]["captureBeyondViewport"], true);
    assert_eq!(capture["params"]["clip"]["width"].as_f64(), Some(100.0));
    assert_eq!(capture["params"]["clip"]["height"].as_f64(), Some(200.0));
}

fn assert_screenshot_packets(full: &[&Value]) {
    assert!(
        full.iter()
            .any(|request| request["method"] == "Page.getLayoutMetrics")
    );
    let capture = full
        .iter()
        .find(|request| request["method"] == "Page.captureScreenshot")
        .expect("full-page capture command");
    assert_capture_properties(capture);
}

fn assert_screenshot_socket(fixture: &Fixture) {
    let requests = fixture.state.requests.lock().unwrap();
    let full: Vec<_> = requests
        .iter()
        .filter(|request| {
            matches!(
                request["method"].as_str(),
                Some("Page.getLayoutMetrics" | "Page.captureScreenshot")
            )
        })
        .collect();
    assert_screenshot_packets(&full);
    assert!(
        full.iter()
            .all(|request| request.get("sessionId").is_none()),
        "screenshot must not share browser-wide CDP session"
    );
}

fn full_screenshot_options() -> ScreenshotOptions {
    ScreenshotOptions {
        full_page: true,
        overwrite: false,
    }
}

async fn assert_dedicated_screenshot(fixture: &Fixture, browser: &Browser, id: &str) {
    let image = browser
        .screenshot(id.into(), "image.png".into(), full_screenshot_options())
        .await
        .unwrap();
    assert_eq!(image["mime_type"], "image/png");
    assert_screenshot_socket(fixture);
    assert!(
        browser
            .screenshot(id.into(), "image.png".into(), full_screenshot_options())
            .await
            .is_err()
    );
}

async fn assert_ready_after_download(browser: &Browser, id: &str) {
    browser
        .interact(
            id.into(),
            Interaction::Wait {
                state: "load".into(),
                timeout_seconds: 1.,
            },
        )
        .await
        .unwrap();
}

async fn assert_download_and_page_wait(
    fixture: &Fixture,
    browser: &Browser,
    id: &str,
    root: &std::path::Path,
) {
    fixture.state.download_next.store(true, Ordering::Relaxed);
    let saved = browser
        .download(id.into(), "e1".into(), "downloaded.txt".into(), false)
        .await
        .unwrap();
    assert_eq!(saved["suggested_filename"], "fixture.txt");
    assert_eq!(
        std::fs::read(root.join("workspace/downloaded.txt")).unwrap(),
        b"fixture-download"
    );
    assert!(
        !root
            .join("workspace/browser/downloads/fixture.txt")
            .exists()
    );
    assert_ready_after_download(browser, id).await;
}

#[tokio::test]
async fn native_input_and_file_operations() {
    let fixture = Fixture::new().await;
    let (root, browser) = browser_fixture(&fixture);
    let id = open_fixture_page(&browser).await;
    browser.snapshot(id.clone(), None, None).await.unwrap();
    let pressed = assert_single_background_click(&fixture, &browser, &id).await;
    assert_overlay_does_not_repeat_click(&fixture, &browser, &id, pressed).await;
    assert_restored_keyboard_focus(&fixture, &browser, &id).await;
    assert_select_and_upload(&fixture, &browser, &id, root.path()).await;
    assert_dedicated_screenshot(&fixture, &browser, &id).await;
    assert_download_and_page_wait(&fixture, &browser, &id, root.path()).await;
    browser.shutdown().await;
}

async fn reject_one_mouse_press(fixture: &Fixture, browser: &Browser, id: &str) {
    fixture
        .state
        .reject_mouse_press_once
        .store(true, Ordering::Relaxed);
    assert!(
        browser
            .interact(
                id.into(),
                Interaction::Click {
                    reference: "e1".into()
                }
            )
            .await
            .is_err()
    );
}

fn assert_failed_click_released_focus(fixture: &Fixture) {
    assert_eq!(
        focus_mouse_sequence(&fixture.state),
        [
            "focus:true",
            "mouse:mouseMoved",
            "mouse:mousePressed",
            "focus:false",
        ],
        "an uncertain click must not be replayed and must release emulated focus"
    );
}

#[tokio::test]
async fn rejected_mouse_press_restores_focus_without_replaying_click() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let id = open_fixture_page(&browser).await;
    browser.snapshot(id.clone(), None, None).await.unwrap();
    reject_one_mouse_press(&fixture, &browser, &id).await;
    assert_failed_click_released_focus(&fixture);
    browser.shutdown().await;
}
