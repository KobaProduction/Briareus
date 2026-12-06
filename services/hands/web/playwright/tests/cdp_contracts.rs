//! Native HTTP discovery, WebSocket/CDP correlation, lifecycle and Supervisor
//! contracts. The fixture never contacts a real browser or production service.
use axum::{
    Router,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use briareus_playwright::{
    browser::{Browser, Interaction},
    cdp::{Cdp, CdpError, Endpoint},
    control::{Action, Control},
    lifecycle::{Deadlines, Lifecycle, LifecycleError},
    page::{PageConnection, PageError},
    settings::Settings,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

const WAIT: Duration = Duration::from_secs(3);

#[derive(Default)]
struct FixtureState {
    sockets: AtomicUsize,
    requests: Mutex<Vec<Value>>,
    rpc: Mutex<Vec<String>>,
    supervisor: AtomicI32,
    delay_discovery: AtomicUsize,
    delay_version: AtomicUsize,
    delay_attach: AtomicUsize,
    delay_detach: AtomicUsize,
    special_attach_sequence: AtomicUsize,
    reject_inventory_once: AtomicBool,
    reject_screencast_once: AtomicBool,
    first_request: Notify,
    targets: Mutex<Vec<Value>>,
    download_next: AtomicBool,
    suppress_frames: AtomicBool,
    viewport: Mutex<Option<(u64, u64)>>,
    screenshot_delay: AtomicUsize,
    navigation_delay: AtomicUsize,
    close_delay: AtomicUsize,
    last_physical_closes: AtomicUsize,
    reject_idle_target: AtomicBool,
    next_target: AtomicUsize,
    frame_on_navigation: Notify,
    transfer: Mutex<Option<std::path::PathBuf>>,
}

struct Fixture {
    state: Arc<FixtureState>,
    address: String,
    task: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new() -> Self {
        let state = Arc::new(FixtureState::default());
        state.supervisor.store(20, Ordering::Relaxed);
        let app = Router::new()
            .route("/json/version", get(discovery))
            .route("/devtools/browser/fixture", get(socket))
            .route("/devtools/page/{id}", get(socket))
            .route("/RPC2", post(supervisor))
            .route("/internal/runtime-settings/browser",get(||async{
                axum::Json(json!({"external_enabled":false,"external_mcp_url":"","call_timeout_seconds":300,
                    "auto_disconnect_enabled":false,"idle_timeout_seconds":300,"profile_dir_name":"Default","extension_token_configured":false}))
            }))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            state,
            address,
            task,
        }
    }
    fn endpoint(&self) -> Endpoint {
        Endpoint::parse(&self.address).unwrap()
    }
    fn control(&self) -> Control {
        Control::new(&format!("{}/RPC2", self.address), "fixture-token".into()).unwrap()
    }
    fn lifecycle(&self) -> Lifecycle {
        Lifecycle::new(
            self.endpoint(),
            self.control(),
            Deadlines {
                connect: WAIT,
                startup: WAIT,
                reconnect_backoff: WAIT,
            },
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn discovery(State(state): State<Arc<FixtureState>>) -> axum::Json<Value> {
    tokio::time::sleep(Duration::from_millis(
        state.delay_discovery.load(Ordering::Relaxed) as u64,
    ))
    .await;
    axum::Json(json!({"webSocketDebuggerUrl":"ws://untrusted.invalid/devtools/browser/fixture"}))
}
async fn socket(ws: WebSocketUpgrade, State(state): State<Arc<FixtureState>>) -> Response {
    ws.on_upgrade(move |socket| peer(socket, state))
}
async fn peer(socket: WebSocket, state: Arc<FixtureState>) {
    state.sockets.fetch_add(1, Ordering::Relaxed);
    let (mut output, mut input) = socket.split();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Message>(32);
    let sender = tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            if output.send(m).await.is_err() {
                break;
            }
        }
    });
    while let Some(Ok(message)) = input.next().await {
        let Message::Text(text) = message else {
            break;
        };
        let req: Value = serde_json::from_str(&text).unwrap();
        state.requests.lock().unwrap().push(req.clone());
        state.first_request.notify_one();
        let method = req["method"].as_str().unwrap();
        if method == "Test.close" {
            let _ = tx.send(Message::Close(None)).await;
            break;
        }
        let mut reply = json!({"id":req["id"],"result":{"method":method}});
        if let Some(session) = req.get("sessionId") {
            reply["sessionId"] = session.clone();
        }
        if method == "Target.attachToTarget" {
            let target = req["params"]["targetId"].as_str().unwrap_or("");
            let session = if matches!(target, "late-target" | "detach-target" | "cancel-target") {
                format!(
                    "{}-session-{}",
                    target,
                    state
                        .special_attach_sequence
                        .fetch_add(1, Ordering::Relaxed)
                )
            } else {
                "fixture-session".into()
            };
            reply["result"] = json!({"sessionId":session});
        }
        match method {
            "Target.getBrowserContexts" => reply["result"] = json!({"browserContextIds":[]}),
            "Target.getTargets" if state.reject_inventory_once.swap(false, Ordering::Relaxed) => {
                reply = json!({"id":req["id"],"error":{"code":-32000,"message":"fixture inventory unavailable"}});
            }
            "Target.getTargets" => {
                reply["result"] = json!({"targetInfos":*state.targets.lock().unwrap()})
            }
            "Target.createTarget"
                if req["params"]["url"] == "about:blank#briareus-v1-idle"
                    && state.reject_idle_target.load(Ordering::Relaxed) =>
            {
                reply = json!({"id": req["id"], "error": {"code": -32000, "message": "fixture: idle page creation failed"}});
            }
            "Target.createTarget" => {
                let mut targets = state.targets.lock().unwrap();
                let id = format!(
                    "page-{}",
                    state.next_target.fetch_add(1, Ordering::Relaxed) + 1
                );
                targets.push(
                    json!({"targetId":id,"type":"page","title":"","url":req["params"]["url"]}),
                );
                reply["result"] = json!({"targetId":id});
            }
            "Target.closeTarget" => {
                let id = req["params"]["targetId"].clone();
                {
                    let targets = state.targets.lock().unwrap();
                    if targets.len() == 1 && targets[0]["targetId"] == id {
                        state.last_physical_closes.fetch_add(1, Ordering::Relaxed);
                    }
                }
                let delay = state.close_delay.load(Ordering::Relaxed);
                if delay == 0 {
                    state
                        .targets
                        .lock()
                        .unwrap()
                        .retain(|t| t["targetId"] != id);
                } else {
                    let state = state.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                        state
                            .targets
                            .lock()
                            .unwrap()
                            .retain(|t| t["targetId"] != id);
                    });
                }
                reply["result"] = json!({"success":true});
            }
            "Page.navigate" => {
                if state.navigation_delay.load(Ordering::Relaxed) > 0 {
                    state.frame_on_navigation.notify_waiters();
                }
                {
                    let mut targets = state.targets.lock().unwrap();
                    targets.last_mut().unwrap()["url"] = req["params"]["url"].clone();
                    targets.last_mut().unwrap()["title"] = json!("Fixture document");
                }
                reply["result"] = json!({"frameId":"root","loaderId":"loader-1"});
                // Events may precede the command response. A loader from the
                // previous document must not complete the new navigation.
                for event in [
                    json!({"method":"Page.lifecycleEvent","sessionId":req["sessionId"],"params":{"frameId":"root","loaderId":"old","name":"DOMContentLoaded"}}),
                    json!({"method":"Network.responseReceived","sessionId":req["sessionId"],"params":{"frameId":"root","loaderId":"loader-1","type":"Document","response":{"status":201}}}),
                    json!({"method":"Page.lifecycleEvent","sessionId":req["sessionId"],"params":{"frameId":"root","loaderId":"loader-1","name":"DOMContentLoaded"}}),
                ] {
                    let delay = state.navigation_delay.load(Ordering::Relaxed);
                    if delay > 0
                        && event["method"] == "Page.lifecycleEvent"
                        && event["params"]["loaderId"] == "loader-1"
                    {
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                            let _ = tx.send(Message::Text(event.to_string().into())).await;
                        });
                    } else {
                        let _ = tx.send(Message::Text(event.to_string().into())).await;
                    }
                }
            }
            "Browser.setDownloadBehavior" => {
                if let Some(path) = req["params"]["downloadPath"].as_str() {
                    *state.transfer.lock().unwrap() = Some(path.into());
                }
            }
            "Page.getFrameTree" => {
                let url = state
                    .targets
                    .lock()
                    .unwrap()
                    .last()
                    .map(|t| t["url"].clone())
                    .unwrap_or(json!("about:blank"));
                reply["result"] =
                    json!({"frameTree":{"frame":{"id":"root","loaderId":"loader-1","url":url}}});
            }
            "Security.enable" => {
                let _ = tx.send(Message::Text(json!({"method":"Security.visibleSecurityStateChanged","params":{"visibleSecurityState":{"securityState":"secure","certificateSecurityState":{"protocol":"TLS 1.3","subjectName":"fixture.example","issuer":"Fixture CA","validFrom":1700000000,"validTo":1800000000,"certificate":["raw-certificate-chain"]}}}}).to_string().into())).await;
            }
            "DOM.getDocument" => reply["result"] = json!({"root":{"nodeId":1}}),
            "DOM.querySelectorAll" => reply["result"] = json!({"nodeIds":[2]}),
            "Page.captureScreenshot" => {
                if req["params"]["format"] == "jpeg"
                    && state.screenshot_delay.load(Ordering::Relaxed) > 0
                {
                    let _ = tx.send(Message::Text(json!({"method":"Page.screencastFrame","params":{"sessionId":3,"data":"fixture-live-during-fallback","metadata":{"deviceWidth":1280,"deviceHeight":720}}}).to_string().into())).await;
                }
                reply["result"] = if req["params"]["format"] == "jpeg" {
                    json!({"data":"fixture-fallback-jpeg"})
                } else {
                    json!({"data":"iVBORw0KGgo="})
                }
            }
            "Emulation.setDeviceMetricsOverride" => {
                *state.viewport.lock().unwrap() = Some((
                    req["params"]["width"].as_u64().unwrap(),
                    req["params"]["height"].as_u64().unwrap(),
                ));
            }
            "Page.getLayoutMetrics" => {
                let (w, h) = state.viewport.lock().unwrap().unwrap_or((1024, 768));
                reply["result"] = json!({"cssContentSize":{"x":0,"y":0,"width":100,"height":200},"cssVisualViewport":{"clientWidth":w,"clientHeight":h}})
            }
            "Input.dispatchMouseEvent"
                if req["params"]["type"] == "mouseReleased"
                    && state.download_next.swap(false, Ordering::Relaxed) =>
            {
                let path = state.transfer.lock().unwrap().clone().unwrap();
                std::fs::write(path.join("fixture-guid"), b"fixture-download").unwrap();
                for event in [
                    json!({"method":"Browser.downloadWillBegin","params":{"frameId":"root","guid":"fixture-guid","suggestedFilename":"fixture.txt"}}),
                    json!({"method":"Browser.downloadProgress","params":{"guid":"fixture-guid","state":"completed"}}),
                ] {
                    let _ = tx.send(Message::Text(event.to_string().into())).await;
                }
            }
            "Page.startScreencast"
                if state.reject_screencast_once.swap(false, Ordering::Relaxed) =>
            {
                reply = json!({"id":req["id"],"error":{"code":-32000,"message":"fixture renderer unavailable"}});
            }
            "Page.startScreencast" => {
                if !state.suppress_frames.load(Ordering::Relaxed) {
                    let _=tx.send(Message::Text(json!({"method":"Page.screencastFrame","sessionId":req["sessionId"],"params":{"sessionId":1,"data":"fixture-jpeg","metadata":{"deviceWidth":1280,"deviceHeight":720}}}).to_string().into())).await;
                }
                if state.suppress_frames.load(Ordering::Relaxed) {
                    let tx = tx.clone();
                    let state = state.clone();
                    tokio::spawn(async move {
                        if tokio::time::timeout(
                            Duration::from_secs(5),
                            state.frame_on_navigation.notified(),
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                        let _=tx.send(Message::Text(json!({"method":"Page.screencastFrame","params":{"sessionId":2,"data":"fixture-during-navigation","metadata":{"deviceWidth":1024,"deviceHeight":768}}}).to_string().into())).await;
                    });
                }
            }
            "Runtime.evaluate" => {
                let script = req["params"]["expression"].as_str().unwrap_or("");
                let value = if script.contains("chrome.developerPrivate") {
                    json!({"inDeveloperMode":false,"extensions":[],"eligibleExtensionIds":[]})
                } else if script.contains("document.readyState") {
                    json!(true)
                } else if script.contains("const elements = [...document.querySelectorAll") {
                    let args: Value = serde_json::from_str(
                        script
                            .rsplit_once(")(")
                            .unwrap()
                            .1
                            .strip_suffix(')')
                            .unwrap(),
                    )
                    .unwrap();
                    match args["ref"].as_str() {
                        Some("e2") => json!({"state":"overlay"}),
                        Some("e3") => json!({"state":"stale"}),
                        _ if args["action"] == "select" => {
                            json!({"state":"ready","selected":[args["value"]]})
                        }
                        _ => json!({"state":"ready","x":40,"y":50}),
                    }
                } else if script.contains("window.innerWidth") {
                    let (w, h) = state.viewport.lock().unwrap().unwrap_or((1280, 720));
                    json!({"width":w,"height":h})
                } else {
                    json!({"text":"fixture body","text_truncated":false,"elements":[],"element_count":0})
                };
                reply["result"] = json!({"result":{"type":"object","value":value}});
            }
            _ => {}
        }
        if method == "Test.detach" {
            let _ = tx.send(Message::Text(json!({"method":"Target.detachedFromTarget","params":{"sessionId":req["sessionId"]}}).to_string().into())).await;
        }
        if method == "Test.reject" {
            reply = json!({"id":req["id"],"error":{"code":-32000,"message":"never expose this provider payload"}});
        }
        if method == "Test.crossSession" {
            reply["sessionId"] = json!("wrong-session");
        }
        if method == "Test.event" {
            let _=tx.send(Message::Text(json!({"method":"Page.loadEventFired","sessionId":"fixture-session","params":{"timestamp":1}}).to_string().into())).await;
        }
        let delay = match method {
            "Browser.getVersion" => state.delay_version.load(Ordering::Relaxed) as u64,
            "Target.attachToTarget"
                if matches!(
                    req["params"]["targetId"].as_str(),
                    Some("late-target" | "cancel-target")
                ) =>
            {
                state.delay_attach.load(Ordering::Relaxed) as u64
            }
            "Target.detachFromTarget" => state.delay_detach.load(Ordering::Relaxed) as u64,
            "Test.slow" => 150,
            "Test.late" => 200,
            "Page.captureScreenshot" if req["params"]["format"] == "jpeg" => {
                state.screenshot_delay.load(Ordering::Relaxed) as u64
            }
            _ => 0,
        };
        let tx = tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            let _ = tx.send(Message::Text(reply.to_string().into())).await;
        });
    }
    drop(tx);
    let _ = sender.await;
}
async fn supervisor(
    State(state): State<Arc<FixtureState>>,
    headers: axum::http::HeaderMap,
    body: String,
) -> Response {
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Basic YnJvd3NlcjpmaXh0dXJlLXRva2Vu")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let method = {
        let doc = roxmltree::Document::parse(&body).unwrap();
        doc.descendants()
            .find(|n| n.has_tag_name("methodName"))
            .unwrap()
            .text()
            .unwrap()
            .to_owned()
    };
    state.rpc.lock().unwrap().push(method.clone());
    let response = match method.as_str() {
        "supervisor.getProcessInfo" => format!(
            "<struct><member><name>state</name><value><int>{}</int></value></member></struct>",
            state.supervisor.load(Ordering::Relaxed)
        ),
        "supervisor.stopProcess" => {
            state.supervisor.store(0, Ordering::Relaxed);
            "<boolean>1</boolean>".into()
        }
        "supervisor.startProcess" => {
            state.supervisor.store(20, Ordering::Relaxed);
            "<boolean>1</boolean>".into()
        }
        _ => panic!("unexpected supervisor method"),
    };
    format!(
        "<methodResponse><params><param><value>{response}</value></param></params></methodResponse>"
    )
    .into_response()
}

#[tokio::test]
async fn requests_correlate_sessions_and_events_without_replay() {
    let fixture = Fixture::new().await;
    let cdp = Cdp::connect(&fixture.endpoint(), WAIT).await.unwrap();
    let session = cdp.attach("target", WAIT).await.unwrap();
    assert_eq!(session, "fixture-session");
    let mut events = cdp.events();
    let slow = cdp.call_session(Some(&session), "Test.slow", json!({}), WAIT);
    let fast = cdp.call_session(Some(&session), "Test.event", json!({}), WAIT);
    let (slow, fast) = tokio::join!(slow, fast);
    assert_eq!(slow.unwrap()["method"], "Test.slow");
    assert_eq!(fast.unwrap()["method"], "Test.event");
    let event = tokio::time::timeout(WAIT, events.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.method, "Page.loadEventFired");
    assert_eq!(event.session_id.as_deref(), Some("fixture-session"));
    assert_eq!(event.params["timestamp"], 1);
    assert_eq!(
        cdp.call("Test.reject", json!({}), WAIT).await,
        Err(CdpError::Rejected(-32000))
    );
    assert_eq!(
        cdp.call_session(Some(&session), "Test.crossSession", json!({}), WAIT)
            .await,
        Err(CdpError::Protocol)
    );
    cdp.detach(&session, WAIT).await.unwrap();
    cdp.close().await;
    assert!(!cdp.alive());
    assert_eq!(
        cdp.call("Test.event", json!({}), WAIT).await,
        Err(CdpError::Disconnected)
    );
    assert!(
        !fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r["method"] == "Browser.close")
    );
}
#[tokio::test]
async fn deadline_and_disconnect_never_replay_sent_commands() {
    let fixture = Fixture::new().await;
    let cdp = Cdp::connect(&fixture.endpoint(), WAIT).await.unwrap();
    assert_eq!(
        cdp.call("Test.late", json!({}), Duration::from_millis(50))
            .await,
        Err(CdpError::Deadline)
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(
        cdp.call("Test.next", json!({}), WAIT).await.unwrap()["method"],
        "Test.next"
    );
    assert_eq!(
        cdp.call("Test.close", json!({}), WAIT).await,
        Err(CdpError::Disconnected)
    );
    cdp.close().await;
    let requests = fixture.state.requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["method"] == "Test.late")
            .count(),
        1
    );
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["method"] == "Test.close")
            .count(),
        1
    );
}
#[tokio::test]
async fn passive_status_and_cancelled_waiter_do_not_start_or_restart_chromium() {
    let fixture = Fixture::new().await;
    let lifecycle = fixture.lifecycle();
    assert!(lifecycle.attached().is_none());
    assert!(lifecycle.process_state().await.unwrap().running);
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 0);
    fixture.state.delay_discovery.store(200, Ordering::Relaxed);
    let first = tokio::spawn({
        let lifecycle = lifecycle.clone();
        async move { lifecycle.ensure().await }
    });
    tokio::time::sleep(Duration::from_millis(70)).await;
    first.abort();
    let (a, b) = tokio::join!(lifecycle.ensure(), lifecycle.ensure());
    assert!(a.unwrap().alive());
    assert!(b.unwrap().alive());
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 1);
    lifecycle.shutdown().await;
    assert!(lifecycle.attached().is_none());
    assert!(
        fixture
            .state
            .rpc
            .lock()
            .unwrap()
            .iter()
            .all(|m| m == "supervisor.getProcessInfo")
    );
}
#[tokio::test]
async fn explicit_lifecycle_is_idempotent_and_manual_stop_is_respected() {
    let fixture = Fixture::new().await;
    let lifecycle = fixture.lifecycle();
    let client = lifecycle.ensure().await.unwrap();
    lifecycle.hard_stop().await.unwrap();
    assert!(!client.alive());
    assert!(matches!(
        lifecycle.ensure().await,
        Err(LifecycleError::Stopped)
    ));
    assert!(lifecycle.process_state().await.unwrap().manually_stopped);
    let prepared = Arc::new(AtomicUsize::new(0));
    let p = prepared.clone();
    assert!(
        lifecycle
            .restart(move || {
                p.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
            .await
            .unwrap()
            .alive()
    );
    assert_eq!(prepared.load(Ordering::Relaxed), 1);
    assert!(
        fixture
            .control()
            .command(Action::Start, || panic!("already running"))
            .await
            .unwrap()
            .running
    );
    lifecycle.shutdown().await;
    let calls = fixture.state.rpc.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|s| *s == "supervisor.stopProcess")
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|s| *s == "supervisor.startProcess")
            .count(),
        1
    );
}

#[tokio::test]
async fn native_browser_inventory_navigation_and_session_reuse() {
    let fixture = Fixture::new().await;
    let (root, browser) = browser_fixture(&fixture);
    let _root = root;
    assert_eq!(browser.status().await.unwrap()["context_usable"], false);
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 0);
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
    let opened = browser
        .open("https://fixture.example/page".into(), String::new())
        .await
        .unwrap();
    let id = opened["page_id"].as_str().unwrap().to_owned();
    assert_eq!(opened["http_status"], 201);
    assert_eq!(opened["url"], "https://fixture.example/page");
    let snap = browser
        .snapshot(id.clone(), Some(100), Some(10))
        .await
        .unwrap();
    assert_eq!(snap["text"], "fixture body");
    browser.set_label(&id, "Fixture", false).await.unwrap();
    assert_eq!(
        browser.pages().await.unwrap()["pages"][0]["label"],
        "Fixture"
    );
    assert_eq!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|v| v["method"] == "Target.attachToTarget")
            .count(),
        2
    );
    browser
        .policy()
        .update(|p| {
            p.blocked_target_ids.insert(id.clone());
        })
        .unwrap();
    assert!(browser.snapshot(id.clone(), None, None).await.is_err());
    let locked = browser.pages().await.unwrap();
    assert_eq!(locked["pages"][0]["locked"], true);
    assert_eq!(locked["pages"][0]["url"], "");
    assert!(browser.close_page(id.clone(), false).await.is_err());
    browser.close_page(id.clone(), true).await.unwrap();
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
    browser.shutdown().await;
    assert!(
        !fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r["method"] == "Browser.close")
    );
}

fn browser_fixture(fixture: &Fixture) -> (tempfile::TempDir, Browser) {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let browser = Browser::new(Settings {
        cdp_url: fixture.address.clone(),
        endpoint: fixture.endpoint(),
        control_url: format!("{}/RPC2", fixture.address),
        control_token: "fixture-token".into(),
        workspace,
        profile_dir: root.path().join("profile"),
        transfer_dir: root.path().to_owned(),
        executable_path: "/usr/bin/chromium".into(),
        timezone: "UTC".into(),
        timeout: WAIT,
        click_timeout: Duration::from_millis(250),
        deadlines: Deadlines {
            connect: WAIT,
            startup: WAIT,
            reconnect_backoff: WAIT,
        },
        developer_sync_timeout: WAIT,
        idle_cleanup_interval: WAIT,
        max_snapshot_text_chars: 30000,
        max_snapshot_elements: 250,
    })
    .unwrap();
    (root, browser)
}

#[tokio::test]
async fn native_input_and_file_operations() {
    let fixture = Fixture::new().await;
    let (root, browser) = browser_fixture(&fixture);
    let opened = browser
        .open("https://fixture.example/page".into(), String::new())
        .await
        .unwrap();
    let id = opened["page_id"].as_str().unwrap().to_owned();
    browser.snapshot(id.clone(), None, None).await.unwrap();
    browser
        .interact(
            id.clone(),
            Interaction::Click {
                reference: "e1".into(),
            },
        )
        .await
        .unwrap();
    let pressed = fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| {
            r["method"] == "Input.dispatchMouseEvent" && r["params"]["type"] == "mousePressed"
        })
        .count();
    assert_eq!(pressed, 1);
    let blocked = browser
        .interact(
            id.clone(),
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
    assert_eq!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "Input.dispatchMouseEvent"
                && r["params"]["type"] == "mousePressed")
            .count(),
        pressed
    );
    browser
        .interact(
            id.clone(),
            Interaction::Fill {
                reference: "e1".into(),
                value: "fixture text".into(),
                press_enter: true,
            },
        )
        .await
        .unwrap();
    browser
        .interact(
            id.clone(),
            Interaction::Press {
                reference: "e1".into(),
                key: "Control+A".into(),
            },
        )
        .await
        .unwrap();
    let select = browser
        .interact(
            id.clone(),
            Interaction::Select {
                reference: "e1".into(),
                value: "option".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(select["selected"], json!(["option"]));
    std::fs::write(root.path().join("workspace/upload.txt"), b"upload").unwrap();
    browser
        .interact(
            id.clone(),
            Interaction::Upload {
                reference: "e1".into(),
                workspace_path: "upload.txt".into(),
            },
        )
        .await
        .unwrap();
    assert!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r["method"] == "DOM.setFileInputFiles")
    );
    let image = browser
        .screenshot(id.clone(), "image.png".into(), true, false)
        .await
        .unwrap();
    assert_eq!(image["mime_type"], "image/png");
    assert!(
        browser
            .screenshot(id.clone(), "image.png".into(), true, false)
            .await
            .is_err()
    );
    fixture.state.download_next.store(true, Ordering::Relaxed);
    let saved = browser
        .download(id.clone(), "e1".into(), "downloaded.txt".into(), false)
        .await
        .unwrap();
    assert_eq!(saved["suggested_filename"], "fixture.txt");
    assert_eq!(
        std::fs::read(root.path().join("workspace/downloaded.txt")).unwrap(),
        b"fixture-download"
    );
    assert!(
        !root
            .path()
            .join("workspace/browser/downloads/fixture.txt")
            .exists()
    );
    browser
        .interact(
            id,
            Interaction::Wait {
                state: "load".into(),
                timeout_seconds: 1.,
            },
        )
        .await
        .unwrap();
    browser.shutdown().await;
}

#[tokio::test]
async fn native_http_mcp_and_operator_contract() {
    use briareus_hand_core::{
        AuditReporter, AuditReporterConfig, ServiceIdentity, Telemetry, TelemetryConfig,
    };
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_playwright::{
        external::{External, PolicyClient},
        mcp::Hand,
        operator,
    };
    use rmcp::{
        ServiceExt, model::CallToolRequestParams, transport::StreamableHttpClientTransport,
    };
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as WsMessage, client::IntoClientRequest},
    };
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let external =
        External::new(PolicyClient::new(&fixture.address, "fixture-token".into()).unwrap());
    let audit = AuditReporter::start(
        &fixture.address,
        "fixture-token",
        AuditReporterConfig::default(),
    )
    .unwrap();
    let telemetry = Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-playwright".into(),
        scope: "playwright".into(),
        namespace: "test".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap();
    let app = private_mcp_router(
        Hand {
            browser: browser.clone(),
            external,
            telemetry,
            audit,
        },
        ServiceIdentity::new("playwright", "Playwright", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    )
    .merge(operator::router(browser.clone(), "fixture-token".into()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = ()
        .serve(StreamableHttpClientTransport::from_uri(format!(
            "http://{address}/mcp"
        )))
        .await
        .unwrap();
    let tools = client.peer().list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 28);
    let result = client
        .peer()
        .call_tool(CallToolRequestParams::new("browser_status"))
        .await
        .unwrap();
    assert_eq!(result.structured_content.unwrap()["context_usable"], false);
    let opened = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("browser_open").with_arguments(
                json!({"url":"https://fixture.example/page"})
                    .as_object()
                    .cloned()
                    .unwrap(),
            ),
        )
        .await
        .unwrap();
    assert_ne!(opened.is_error, Some(true));
    let opened = opened.structured_content.unwrap();
    let id = opened["page_id"].as_str().unwrap();
    assert_eq!(opened["http_status"], 201);
    let endpoint = format!("ws://{address}/operator/ws");
    let (mut unauthorized, _) = connect_async(&endpoint).await.unwrap();
    let message = unauthorized.next().await.unwrap().unwrap();
    assert!(matches!(message,WsMessage::Close(Some(frame)) if u16::from(frame.code)==4401));
    let mut request = endpoint.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer fixture-token".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();
    let state = async {
        loop {
            if let Some(Ok(WsMessage::Text(text))) = socket.next().await {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["type"] == "state" {
                    return value;
                }
            } else {
                panic!("operator socket closed");
            }
        }
    };
    let state = tokio::time::timeout(WAIT, state).await.unwrap();
    assert_eq!(state["selected_page_id"], id);
    let frame = async {
        loop {
            if let Some(Ok(WsMessage::Text(text))) = socket.next().await {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["type"] == "frame" {
                    return value;
                }
            } else {
                panic!("operator socket closed");
            }
        }
    };
    let frame = tokio::time::timeout(WAIT, frame).await.unwrap();
    assert_eq!(frame["data"], "fixture-jpeg");
    socket
        .send(WsMessage::Text(
            json!({"type":"set_page_agent_access","page_id":id,"allowed":false})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let state = tokio::time::timeout(WAIT, async {
        loop {
            let message = socket.next().await.unwrap().unwrap();
            if let WsMessage::Text(text) = message {
                let value: Value = serde_json::from_str(&text).unwrap();
                if value["type"] == "state" {
                    return value;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(state["pages"][0]["page_agent_access"], false);
    let denied = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("browser_snapshot")
                .with_arguments(json!({"page_id":id}).as_object().cloned().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(denied.is_error, Some(true));
    socket
        .send(WsMessage::Text(
            json!({"type":"release"}).to_string().into(),
        ))
        .await
        .unwrap();
    drop(socket);
    tokio::time::timeout(WAIT, async {
        while browser.tabs().operator_count().unwrap() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(client);
    browser.shutdown().await;
    server.abort();
    assert!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|r| r["method"] == "Page.screencastFrameAck")
    );
}

#[tokio::test]
async fn static_tab_gets_first_frame_and_navigation_does_not_block_stream() {
    use briareus_playwright::operator;
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as WsMessage, client::IntoClientRequest},
    };
    let fixture = Fixture::new().await;
    fixture.state.suppress_frames.store(true, Ordering::Relaxed);
    let (_root, browser) = browser_fixture(&fixture);
    let opened = browser
        .open("https://fixture.example/page".into(), String::new())
        .await
        .unwrap();
    let id = opened["page_id"].as_str().unwrap().to_owned();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/operator/ws", listener.local_addr().unwrap());
    let app = operator::router(browser.clone(), "fixture-token".into());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut request = endpoint.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer fixture-token".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();
    let start = tokio::time::Instant::now();
    let mut got_state = false;
    let fallback = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["type"] == "state" {
                    got_state = true;
                }
                if v["type"] == "frame" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(got_state, "state must precede selected-target frame");
    assert_eq!(fallback["data"], "fixture-fallback-jpeg");
    assert_eq!(fallback["page_id"], id);
    assert_eq!(fallback["metadata"]["deviceWidth"].as_f64(), Some(1024.));
    assert_eq!(fallback["metadata"]["deviceHeight"].as_f64(), Some(768.));
    assert!(start.elapsed() < Duration::from_secs(2));
    // The operator's current dimensions come from the selected target.
    socket
        .send(WsMessage::Text(
            json!({"type":"refresh_state"}).to_string().into(),
        ))
        .await
        .unwrap();
    let state = tokio::time::timeout(WAIT, async {
        loop {
            if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["type"] == "state" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(state["viewport"], json!({"width":1024,"height":768}));
    assert_eq!(state["capabilities"]["connection_info"], true);
    // Read only the selected, committed HTTPS document. No raw certificate
    // bytes, unrelated target or policy mutation may leave the Hand.
    for (request_id, page, url) in [
        ("security-ok", id.as_str(), "https://fixture.example/page"),
        (
            "security-stale-url",
            id.as_str(),
            "https://fixture.example/other",
        ),
        (
            "security-other-target",
            "stale-target",
            "https://fixture.example/page",
        ),
    ] {
        socket
            .send(WsMessage::Text(
                json!({"type":"connection_info","page_id":page,"request_id":request_id,"url":url})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        let response = tokio::time::timeout(WAIT, async {
            loop {
                if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
                    let v: Value = serde_json::from_str(&text).unwrap();
                    if v["request_id"] == request_id {
                        return v;
                    }
                }
            }
        })
        .await
        .unwrap();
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
    assert_eq!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "Security.enable")
            .count(),
        1
    );
    assert!(!fixture.state.requests.lock().unwrap().iter().any(|r| {
        r["method"]
            .as_str()
            .is_some_and(|m| m.starts_with("Security.set"))
    }));
    fixture
        .state
        .navigation_delay
        .store(1200, Ordering::Relaxed);
    // A stale selection must not navigate whichever tab is currently selected.
    let before = fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r["method"] == "Page.navigate")
        .count();
    socket.send(WsMessage::Text(json!({"type":"navigate","page_id":"stale-target","url":"https://fixture.example/wrong","request_id":"stale-navigation"}).to_string().into())).await.unwrap();
    let rejected = tokio::time::timeout(WAIT, async {
        loop {
            if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["type"] == "error" && v["request_id"] == "stale-navigation" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(rejected["request_id"], "stale-navigation");
    assert_eq!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "Page.navigate")
            .count(),
        before
    );
    socket.send(WsMessage::Text(json!({"type":"navigate","page_id":id,"url":"https://fixture.example/slow","request_id":"navigation-test"}).to_string().into())).await.unwrap();
    let during = tokio::time::timeout(Duration::from_millis(800), async {
        loop {
            if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(
                    v["type"], "navigation_complete",
                    "frame must not wait for DOMContentLoaded"
                );
                if v["type"] == "frame" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(during["data"], "fixture-during-navigation");
    assert_eq!(during["page_id"], id);
    let completed = tokio::time::timeout(WAIT, async {
        loop {
            if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["type"] == "navigation_complete" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(completed["request_id"], "navigation-test");
    assert_eq!(completed["page_id"], id);
    // Resize a static tab without selecting another tab or reconnecting Chromium.
    let streams_before = fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r["method"] == "Page.startScreencast")
        .count();
    let resized = browser
        .interact(
            id.clone(),
            Interaction::Viewport {
                width: 913,
                height: 517,
            },
        )
        .await
        .unwrap();
    assert_eq!(resized["viewport"], json!({"width":913,"height":517}));
    assert_eq!(resized["viewport_revision"], 1);
    assert!(!browser.tabs().observe_frame(&id, 0, Some((1024., 768.))));
    socket
        .send(WsMessage::Text(
            json!({"type":"refresh_state"}).to_string().into(),
        ))
        .await
        .unwrap();
    let frame = tokio::time::timeout(WAIT, async {
        let mut confirmed = false;
        loop {
            if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["type"] == "state" && v["viewport_revision"] == 1 {
                    assert_eq!(v["selected_page_id"], id);
                    assert_eq!(v["viewport"], json!({"width":913,"height":517}));
                    confirmed = true;
                }
                if confirmed && v["type"] == "frame" {
                    return v;
                }
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(frame["page_id"], id);
    assert_eq!(frame["viewport_revision"], 1);
    assert_eq!(frame["metadata"]["deviceWidth"].as_f64(), Some(913.));
    assert_eq!(frame["metadata"]["deviceHeight"].as_f64(), Some(517.));
    assert_eq!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "Page.startScreencast")
            .count(),
        streams_before + 1
    );
    {
        let requests = fixture.state.requests.lock().unwrap();
        let stream_commands: Vec<_> = requests
            .iter()
            .filter(|r| {
                matches!(
                    r["method"].as_str(),
                    Some("Emulation.setFocusEmulationEnabled" | "Page.startScreencast")
                )
            })
            .collect();
        assert_eq!(stream_commands.len(), (streams_before + 1) * 2);
        for pair in stream_commands.chunks_exact(2) {
            assert_eq!(pair[0]["method"], "Emulation.setFocusEmulationEnabled");
            assert_eq!(pair[0]["params"]["enabled"], true);
            assert_eq!(pair[1]["method"], "Page.startScreencast");
            // Both belong to the dedicated page socket, not the shared
            // browser-wide flattened input session.
            assert!(pair[0].get("sessionId").is_none());
            assert!(pair[1].get("sessionId").is_none());
        }
    }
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
    socket
        .send(WsMessage::Text(
            json!({"type":"release"}).to_string().into(),
        ))
        .await
        .unwrap();
    drop(socket);
    tokio::time::timeout(WAIT, async {
        while browser.tabs().operator_count().unwrap() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    browser.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn live_frame_preempts_slow_screenshot_and_selection_ack_is_correlated() {
    use briareus_playwright::operator;
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as WsMessage, client::IntoClientRequest},
    };
    let fixture = Fixture::new().await;
    fixture.state.suppress_frames.store(true, Ordering::Relaxed);
    fixture
        .state
        .screenshot_delay
        .store(1500, Ordering::Relaxed);
    let (_root, browser) = browser_fixture(&fixture);
    let a = browser
        .open("https://fixture.example/a".into(), String::new())
        .await
        .unwrap();
    let b = browser
        .open("https://fixture.example/b".into(), String::new())
        .await
        .unwrap();
    let a = a["page_id"].as_str().unwrap();
    let b = b["page_id"].as_str().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/operator/ws", listener.local_addr().unwrap());
    let app = operator::router(browser.clone(), "fixture-token".into());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut request = endpoint.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer fixture-token".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();
    let initial = tokio::time::timeout(WAIT, async {
        loop {
            let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() else {
                continue;
            };
            let v: Value = serde_json::from_str(&text).unwrap();
            if v["type"] == "state" {
                return v;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(initial["capabilities"]["correlated_selection"], true);
    for (id, request) in [(a, "select:1"), (b, "select:2"), (a, "select:3")] {
        socket
            .send(WsMessage::Text(
                json!({"type":"select_page","page_id":id,"request_id":request})
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
    }
    let frame = tokio::time::timeout(Duration::from_millis(1200), async {
        let mut acknowledgments = Vec::new();
        let mut generations = Vec::new();
        loop {
            let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() else {
                continue;
            };
            let v: Value = serde_json::from_str(&text).unwrap();
            assert_ne!(v["type"], "error");
            if v["type"] == "state" {
                generations.push(v["stream_id"].as_str().unwrap().to_owned());
                acknowledgments.push((
                    v["request_id"].as_str().unwrap().to_owned(),
                    v["selected_page_id"].as_str().unwrap().to_owned(),
                ));
            }
            if v["type"] == "frame" && acknowledgments.len() == 3 {
                assert_eq!(v["stream_id"], generations[2]);
                assert_ne!(generations[0], generations[2]);
                assert_ne!(generations[1], generations[2]);
                assert_eq!(
                    acknowledgments,
                    vec![
                        ("select:1".into(), a.into()),
                        ("select:2".into(), b.into()),
                        ("select:3".into(), a.into())
                    ]
                );
                return v;
            }
        }
    })
    .await
    .expect("live screencast must not wait for the slow screenshot");
    assert_eq!(frame["page_id"], a);
    assert_eq!(frame["data"], "fixture-live-during-fallback");
    drop(socket);
    browser.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn selected_operator_input_uses_cached_target_without_global_inventory_queries() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let opened = browser
        .open("https://fixture.example/page".into(), String::new())
        .await
        .unwrap();
    let id = opened["page_id"].as_str().unwrap();
    let before = fixture.state.requests.lock().unwrap().len();
    for _ in 0..5 {
        let (_lease, page) = browser.operator_input_session(id).await.unwrap();
        page.call(
            "Input.dispatchMouseEvent",
            json!({"type":"mouseMoved","x":1,"y":1}),
        )
        .await
        .unwrap();
    }
    {
        let requests = fixture.state.requests.lock().unwrap();
        assert_eq!(requests.len() - before, 5);
        assert!(
            requests[before..]
                .iter()
                .all(|v| v["method"] == "Input.dispatchMouseEvent")
        );
    }
    browser.shutdown().await;
}

#[tokio::test]
async fn closing_selected_target_waits_for_disappearance_and_reopens_locked_new_tab() {
    use briareus_playwright::operator;
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as WsMessage, client::IntoClientRequest},
    };
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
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
        .update(|p| {
            p.blocked_target_ids.insert(id.clone());
        })
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/operator/ws", listener.local_addr().unwrap());
    let app = operator::router(browser.clone(), "fixture-token".into());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut request = endpoint.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer fixture-token".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();
    tokio::time::timeout(WAIT, async {
        loop {
            if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["type"] == "frame" && v["page_id"] == id {
                    break;
                }
            }
        }
    })
    .await
    .unwrap();
    fixture.state.close_delay.store(350, Ordering::Relaxed);
    let start = tokio::time::Instant::now();
    socket
        .send(WsMessage::Text(
            json!({"type":"close_page","page_id":id}).to_string().into(),
        ))
        .await
        .unwrap();
    let closed = tokio::time::timeout(WAIT, async {
        loop {
            if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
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
    assert!(start.elapsed() >= Duration::from_millis(350));
    assert_eq!(closed["page_count"], 0);
    assert_eq!(closed["can_reopen_closed_tab"], true);
    fixture.state.close_delay.store(0, Ordering::Relaxed);
    socket
        .send(WsMessage::Text(
            json!({"type":"reopen_closed_page","request_id":"restore-test"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let restored = tokio::time::timeout(WAIT, async {
        loop {
            if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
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
    assert_eq!(restored["page_count"], 1);
    assert_eq!(restored["can_reopen_closed_tab"], false);
    assert_eq!(restored["pages"][0]["label"], "Restored fixture");
    assert_eq!(restored["pages"][0]["page_agent_access"], false);
    let new_id = restored["selected_page_id"].as_str().unwrap();
    assert_ne!(new_id, id);
    assert!(browser.snapshot(new_id.into(), None, None).await.is_err());
    socket
        .send(WsMessage::Text(
            json!({"type":"release"}).to_string().into(),
        ))
        .await
        .unwrap();
    drop(socket);
    tokio::time::timeout(WAIT, async {
        while browser.tabs().operator_count().unwrap() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    browser.shutdown().await;
    server.abort();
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

    let result = browser.close_all(true).await.unwrap();
    assert_eq!(result["closed_count"], 2);
    let state = browser.operator_state(&token).await.unwrap();
    assert_eq!(state["page_count"], 0);
    assert_eq!(state["selected_page_id"], "");
    assert_eq!(state["running"], true);
    assert_eq!(state["manually_stopped"], false);
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
    let keeper = {
        let targets = fixture.state.targets.lock().unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0]["url"], "about:blank#briareus-v1-idle");
        targets[0]["targetId"].as_str().unwrap().to_owned()
    };
    assert!(browser.close_page(keeper.clone(), true).await.is_err());
    assert!(browser.debug_target(&keeper).await.is_err());
    assert!(browser.snapshot(keeper.clone(), None, None).await.is_err());
    assert_eq!(browser.close_all(true).await.unwrap()["closed_count"], 0);
    browser.operator_release(&token);
    let token = browser.operator_acquire().await.unwrap();
    assert_eq!(
        browser.operator_state(&token).await.unwrap()["page_count"],
        0
    );
    assert_eq!(browser.status().await.unwrap()["context_usable"], true);
    assert!(client.same_connection(&browser.lifecycle().attached().unwrap()));

    let new_page = browser
        .open("chrome://newtab/".into(), String::new())
        .await
        .unwrap();
    assert_ne!(new_page["page_id"], first["page_id"]);
    assert_ne!(new_page["page_id"], second["page_id"]);
    assert_eq!(browser.pages().await.unwrap()["count"], 1);
    {
        let targets = fixture.state.targets.lock().unwrap();
        assert_eq!(targets.len(), 1);
        assert_ne!(targets[0]["targetId"], keeper);
    }
    assert!(client.same_connection(&browser.lifecycle().attached().unwrap()));
    assert_eq!(
        fixture.state.last_physical_closes.load(Ordering::Relaxed),
        0
    );
    assert!(
        fixture
            .state
            .rpc
            .lock()
            .unwrap()
            .iter()
            .all(|method| method == "supervisor.getProcessInfo")
    );

    browser.close_all(true).await.unwrap();
    browser.operator_release(&token);
    browser.shutdown().await;

    // A replacement Hand discovers the reserved page by its exact marker.
    // The marker does not become an ordinary page on reconnect.
    let (_root, replacement) = browser_fixture(&fixture);
    let token = replacement.operator_acquire().await.unwrap();
    assert_eq!(
        replacement.operator_state(&token).await.unwrap()["page_count"],
        0
    );
    assert_eq!(fixture.state.targets.lock().unwrap().len(), 1);
    replacement.operator_release(&token);
    replacement.shutdown().await;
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
    fixture
        .state
        .reject_idle_target
        .store(true, Ordering::Relaxed);
    assert!(browser.close_page(id.to_owned(), true).await.is_err());
    assert_eq!(browser.pages().await.unwrap()["count"], 1);
    assert_eq!(fixture.state.targets.lock().unwrap()[0]["targetId"], id);
    assert_eq!(
        fixture.state.last_physical_closes.load(Ordering::Relaxed),
        0
    );
    browser.shutdown().await;
}

#[tokio::test]
async fn late_page_attachment_and_detach_leave_shared_cdp_alive() {
    let fixture = Fixture::new().await;
    let cdp = Cdp::connect(&fixture.endpoint(), WAIT).await.unwrap();
    fixture.state.delay_attach.store(350, Ordering::Relaxed);
    let result =
        PageConnection::attach(cdp.clone(), "late-target".into(), Duration::from_millis(60)).await;
    assert!(matches!(result, Err(PageError::Cdp(CdpError::Deadline))));
    assert!(cdp.alive());
    assert_eq!(cdp.attach("late-target", WAIT).await, Err(CdpError::Busy));
    assert!(
        cdp.call("Browser.getVersion", json!({}), WAIT)
            .await
            .is_ok()
    );
    tokio::time::timeout(WAIT, async {
        loop {
            if fixture.state.requests.lock().unwrap().iter().any(|r| {
                r["method"] == "Target.detachFromTarget"
                    && r["params"]["sessionId"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("late-target-session-"))
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "Target.attachToTarget"
                && r["params"]["targetId"] == "late-target")
            .count(),
        1
    );
    fixture.state.delay_attach.store(0, Ordering::Relaxed);
    let page = PageConnection::attach(
        cdp.clone(),
        "detach-target".into(),
        Duration::from_millis(150),
    )
    .await
    .unwrap();
    fixture.state.delay_detach.store(350, Ordering::Relaxed);
    drop(page);
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert!(cdp.alive());
    assert!(
        cdp.call("Browser.getVersion", json!({}), WAIT)
            .await
            .is_ok()
    );
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 1);
    cdp.close().await;
}

#[tokio::test]
async fn one_delayed_health_probe_never_replaces_a_live_shared_connection() {
    let fixture = Fixture::new().await;
    let lifecycle = fixture.lifecycle();
    let original = lifecycle.ensure().await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    fixture.state.delay_version.store(2200, Ordering::Relaxed);
    assert!(matches!(
        lifecycle.ensure().await,
        Err(LifecycleError::Cdp(CdpError::Deadline))
    ));
    assert!(original.alive());
    assert!(
        lifecycle
            .attached()
            .is_some_and(|c| c.same_connection(&original))
    );
    fixture.state.delay_version.store(0, Ordering::Relaxed);
    assert!(lifecycle.ensure().await.unwrap().same_connection(&original));
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 1);
    lifecycle.shutdown().await;
}

#[tokio::test]
async fn cancelled_attachment_waiter_and_detached_page_reuse_other_sessions() {
    let fixture = Fixture::new().await;
    fixture.state.targets.lock().unwrap().push(json!({"targetId":"cancel-target","type":"page","title":"Cancel fixture","url":"https://fixture.example/cancel"}));
    let (_root, browser) = browser_fixture(&fixture);
    let original = browser.ensure().await.unwrap();
    fixture.state.delay_attach.store(350, Ordering::Relaxed);
    let waiting = tokio::spawn({
        let browser = browser.clone();
        async move { browser.operator_input_session("cancel-target").await }
    });
    tokio::time::timeout(WAIT, async {
        loop {
            if fixture.state.requests.lock().unwrap().iter().any(|r| {
                r["method"] == "Target.attachToTarget" && r["params"]["targetId"] == "cancel-target"
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    waiting.abort();
    let _ = waiting.await;
    let (lease, page) = browser
        .operator_input_session("cancel-target")
        .await
        .unwrap();
    let first_session = page.session_id().to_owned();
    assert_eq!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "Target.attachToTarget"
                && r["params"]["targetId"] == "cancel-target")
            .count(),
        1
    );
    page.call("Test.detach", json!({})).await.unwrap();
    tokio::time::timeout(WAIT, async {
        loop {
            if matches!(
                page.call("Test.read", json!({})).await,
                Err(PageError::Cdp(CdpError::Disconnected))
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    drop(page);
    drop(lease);
    fixture.state.delay_attach.store(0, Ordering::Relaxed);
    let (_lease, page) = browser
        .operator_input_session("cancel-target")
        .await
        .unwrap();
    assert_ne!(page.session_id(), first_session);
    assert!(
        browser
            .lifecycle()
            .attached()
            .is_some_and(|c| c.same_connection(&original))
    );
    assert_eq!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r["method"] == "Target.attachToTarget"
                && r["params"]["targetId"] == "cancel-target")
            .count(),
        2
    );
    drop(page);
    browser.shutdown().await;
}

#[tokio::test]
async fn failed_inventory_and_renderer_recover_on_the_same_operator_socket() {
    use briareus_playwright::operator;
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Message as WsMessage, client::IntoClientRequest},
    };
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let a = browser
        .open("https://fixture.example/a".into(), String::new())
        .await
        .unwrap();
    let b = browser
        .open("https://fixture.example/b".into(), String::new())
        .await
        .unwrap();
    let a = a["page_id"].as_str().unwrap();
    let b = b["page_id"].as_str().unwrap();
    let original = browser.lifecycle().attached().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/operator/ws", listener.local_addr().unwrap());
    let app = operator::router(browser.clone(), "fixture-token".into());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut request = endpoint.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer fixture-token".parse().unwrap());
    let (mut socket, _) = connect_async(request).await.unwrap();
    macro_rules! receive {
        ($kind:expr) => {{
            tokio::time::timeout(WAIT, async {
                loop {
                    if let WsMessage::Text(text) = socket.next().await.unwrap().unwrap() {
                        let value: Value = serde_json::from_str(&text).unwrap();
                        if value["type"] == $kind {
                            break value;
                        }
                    }
                }
            })
            .await
            .unwrap()
        }};
    }
    let initial = receive!("state");
    let initial_id = initial["stream_id"].as_str().unwrap().to_owned();
    assert_eq!(receive!("frame")["stream_id"], initial_id);
    fixture
        .state
        .reject_inventory_once
        .store(true, Ordering::Relaxed);
    socket
        .send(WsMessage::Text(
            json!({"type":"select_page","page_id":a,"request_id":"select:failed-inventory"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let failure = receive!("state_unavailable");
    assert_eq!(failure["request_id"], "select:failed-inventory");
    socket
        .send(WsMessage::Text(
            json!({"type":"refresh_state","request_id":"refresh:recovery"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let recovered = receive!("state");
    assert_eq!(recovered["request_id"], "refresh:recovery");
    assert_eq!(recovered["selected_page_id"], a);
    assert_ne!(recovered["stream_id"], initial_id);
    assert_eq!(receive!("frame")["stream_id"], recovered["stream_id"]);
    socket
        .send(WsMessage::Text(
            json!({"type":"key","page_id":a,"key":"UnsupportedFixtureKey"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    assert_eq!(receive!("error")["code"], "browser_input_rejected");
    fixture
        .state
        .reject_screencast_once
        .store(true, Ordering::Relaxed);
    socket
        .send(WsMessage::Text(
            json!({"type":"select_page","page_id":b,"request_id":"select:renderer"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let selected = receive!("state");
    assert_eq!(selected["selected_page_id"], b);
    let failure = receive!("stream_unavailable");
    assert_eq!(failure["stream_id"], selected["stream_id"]);
    assert_eq!(failure["page_id"], b);
    tokio::time::sleep(Duration::from_millis(30)).await;
    socket
        .send(WsMessage::Text(
            json!({"type":"refresh_state","request_id":"refresh:renderer"})
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    let recovered = receive!("state");
    assert_eq!(recovered["request_id"], "refresh:renderer");
    assert_eq!(recovered["selected_page_id"], b);
    assert_ne!(recovered["stream_id"], selected["stream_id"]);
    assert_eq!(receive!("frame")["stream_id"], recovered["stream_id"]);
    assert!(
        browser
            .lifecycle()
            .attached()
            .is_some_and(|c| c.same_connection(&original))
    );
    assert_eq!(
        fixture
            .state
            .rpc
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.contains("startProcess") || m.contains("stopProcess"))
            .count(),
        0
    );
    drop(socket);
    browser.shutdown().await;
    server.abort();
}
