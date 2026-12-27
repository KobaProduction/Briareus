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
    browser::{Browser, Interaction, ScreenshotOptions},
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
    fail_snapshot_evaluation_once: AtomicBool,
    reject_mouse_press_once: AtomicBool,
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
#[derive(Clone)]
struct MockPeer {
    state: Arc<FixtureState>,
    tx: tokio::sync::mpsc::Sender<Message>,
}

enum FakeRoute {
    Target,
    Page,
    Runtime,
    Test,
    Input,
}

fn fake_route(method: &str) -> FakeRoute {
    if method.starts_with("Target.") {
        return FakeRoute::Target;
    }
    if MockPeer::page_method(method) {
        return FakeRoute::Page;
    }
    if method == "Runtime.evaluate" {
        return FakeRoute::Runtime;
    }
    if method.starts_with("Test.") {
        return FakeRoute::Test;
    }
    FakeRoute::Input
}

impl MockPeer {
    async fn emit(&self, value: Value) {
        let _ = self.tx.send(Message::Text(value.to_string().into())).await;
    }

    fn initial_reply(&self, request: &Value) -> Value {
        let method = request["method"].as_str().unwrap();
        let mut reply = json!({"id":request["id"],"result":{"method":method}});
        if let Some(session) = request.get("sessionId") {
            reply["sessionId"] = session.clone();
        }
        if method == "Target.attachToTarget" {
            reply["result"] = json!({"sessionId":self.attachment_session(request)});
        }
        reply
    }

    fn attachment_session(&self, request: &Value) -> String {
        let target = request["params"]["targetId"].as_str().unwrap_or("");
        if matches!(target, "late-target" | "detach-target" | "cancel-target") {
            let index = self
                .state
                .special_attach_sequence
                .fetch_add(1, Ordering::Relaxed);
            format!("{target}-session-{index}")
        } else {
            "fixture-session".into()
        }
    }

    fn target_inventory(&self, request: &Value, reply: &mut Value) {
        if self
            .state
            .reject_inventory_once
            .swap(false, Ordering::Relaxed)
        {
            *reply = json!({"id":request["id"],"error":{
                "code":-32000,"message":"fixture inventory unavailable"
            }});
        } else {
            reply["result"] = json!({"targetInfos":*self.state.targets.lock().unwrap()});
        }
    }

    fn target_create(&self, request: &Value, reply: &mut Value) {
        if request["params"]["url"] == "about:blank#briareus-v1-idle"
            && self.state.reject_idle_target.load(Ordering::Relaxed)
        {
            *reply = json!({"id":request["id"],"error":{
                "code":-32000,"message":"fixture: idle page creation failed"
            }});
            return;
        }
        let id = format!(
            "page-{}",
            self.state.next_target.fetch_add(1, Ordering::Relaxed) + 1
        );
        self.state.targets.lock().unwrap().push(json!({
            "targetId":id,"type":"page","title":"","url":request["params"]["url"]
        }));
        reply["result"] = json!({"targetId":id});
    }

    fn remove_target(&self, target: &Value) {
        self.state
            .targets
            .lock()
            .unwrap()
            .retain(|t| t["targetId"] != *target);
    }

    fn schedule_target_removal(&self, id: Value, delay: usize) {
        if delay == 0 {
            self.remove_target(&id);
        } else {
            let owner = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                owner.remove_target(&id);
            });
        }
    }

    fn count_last_target_close(&self, id: &Value) {
        let targets = self.state.targets.lock().unwrap();
        if targets.len() == 1 && targets[0]["targetId"] == *id {
            self.state
                .last_physical_closes
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn target_close(&self, request: &Value, reply: &mut Value) {
        let id = request["params"]["targetId"].clone();
        self.count_last_target_close(&id);
        let delay = self.state.close_delay.load(Ordering::Relaxed);
        self.schedule_target_removal(id, delay);
        reply["result"] = json!({"success":true});
    }

    fn target(&self, method: &str, request: &Value, reply: &mut Value) {
        match method {
            "Target.getBrowserContexts" => reply["result"] = json!({"browserContextIds":[]}),
            "Target.getTargets" => self.target_inventory(request, reply),
            "Target.createTarget" => self.target_create(request, reply),
            "Target.closeTarget" => self.target_close(request, reply),
            _ => {}
        }
    }

    async fn navigation_event(&self, event: Value) {
        let delay = self.state.navigation_delay.load(Ordering::Relaxed);
        if delay > 0
            && event["method"] == "Page.lifecycleEvent"
            && event["params"]["loaderId"] == "loader-1"
        {
            let owner = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay as u64)).await;
                owner.emit(event).await;
            });
        } else {
            self.emit(event).await;
        }
    }

    async fn navigate(&self, request: &Value, reply: &mut Value) {
        if self.state.navigation_delay.load(Ordering::Relaxed) > 0 {
            self.state.frame_on_navigation.notify_waiters();
        }
        {
            let mut targets = self.state.targets.lock().unwrap();
            targets.last_mut().unwrap()["url"] = request["params"]["url"].clone();
            targets.last_mut().unwrap()["title"] = json!("Fixture document");
        }
        reply["result"] = json!({"frameId":"root","loaderId":"loader-1"});
        self.navigation_events(request).await;
    }

    async fn navigation_events(&self, request: &Value) {
        for event in [
            json!({"method":"Page.lifecycleEvent","sessionId":request["sessionId"],"params":{"frameId":"root","loaderId":"old","name":"DOMContentLoaded"}}),
            json!({"method":"Network.responseReceived","sessionId":request["sessionId"],"params":{"frameId":"root","loaderId":"loader-1","type":"Document","response":{"status":201}}}),
            json!({"method":"Page.lifecycleEvent","sessionId":request["sessionId"],"params":{"frameId":"root","loaderId":"loader-1","name":"DOMContentLoaded"}}),
        ] {
            self.navigation_event(event).await;
        }
    }

    fn frame_tree(&self, reply: &mut Value) {
        let url = self
            .state
            .targets
            .lock()
            .unwrap()
            .last()
            .map(|target| target["url"].clone())
            .unwrap_or(json!("about:blank"));
        reply["result"] = json!({
            "frameTree":{"frame":{"id":"root","loaderId":"loader-1","url":url}}
        });
    }

    async fn security_state(&self) {
        self.emit(
            json!({"method":"Security.visibleSecurityStateChanged","params":{
                "visibleSecurityState":{"securityState":"secure","certificateSecurityState":{
                    "protocol":"TLS 1.3","subjectName":"fixture.example","issuer":"Fixture CA",
                    "validFrom":1700000000,"validTo":1800000000,
                    "certificate":["raw-certificate-chain"]
                }}
            }}),
        )
        .await;
    }

    async fn screenshot(&self, request: &Value, reply: &mut Value) {
        let jpeg = request["params"]["format"] == "jpeg";
        if jpeg && self.state.screenshot_delay.load(Ordering::Relaxed) > 0 {
            self.emit(json!({"method":"Page.screencastFrame","params":{
                "sessionId":3,"data":"fixture-live-during-fallback","metadata":{
                    "deviceWidth":1280,"deviceHeight":720
                }
            }}))
            .await;
        }
        reply["result"] = if jpeg {
            json!({"data":"fixture-fallback-jpeg"})
        } else {
            json!({"data":"iVBORw0KGgo="})
        };
    }

    fn layout_metrics(&self, reply: &mut Value) {
        let (w, h) = self.state.viewport.lock().unwrap().unwrap_or((1024, 768));
        reply["result"] = json!({
            "cssContentSize":{"x":0,"y":0,"width":100,"height":200},
            "cssVisualViewport":{"clientWidth":w,"clientHeight":h}
        });
    }

    async fn page(&self, method: &str, request: &Value, reply: &mut Value) {
        match method {
            "Page.navigate" => self.navigate(request, reply).await,
            "Page.getFrameTree" => self.frame_tree(reply),
            "Security.enable" => self.security_state().await,
            "Page.captureScreenshot" => self.screenshot(request, reply).await,
            "Page.getLayoutMetrics" => self.layout_metrics(reply),
            "Page.startScreencast" => self.screencast(request, reply).await,
            _ => {}
        }
    }

    async fn send_delayed_frame(&self) {
        if tokio::time::timeout(
            Duration::from_secs(5),
            self.state.frame_on_navigation.notified(),
        )
        .await
        .is_err()
        {
            return;
        }
        self.emit(json!({"method":"Page.screencastFrame","params":{
            "sessionId":2,"data":"fixture-during-navigation",
            "metadata":{"deviceWidth":1024,"deviceHeight":768}
        }}))
        .await;
    }

    async fn emit_screencast_frame(&self, request: &Value) {
        self.emit(json!({"method":"Page.screencastFrame",
            "sessionId":request["sessionId"],"params":{
                "sessionId":1,"data":"fixture-jpeg","metadata":{
                    "deviceWidth":1280,"deviceHeight":720
                }
            }
        }))
        .await;
    }

    async fn screencast(&self, request: &Value, reply: &mut Value) {
        if self
            .state
            .reject_screencast_once
            .swap(false, Ordering::Relaxed)
        {
            *reply = json!({"id":request["id"],"error":{
                "code":-32000,"message":"fixture renderer unavailable"
            }});
            return;
        }
        if self.state.suppress_frames.load(Ordering::Relaxed) {
            let owner = self.clone();
            tokio::spawn(async move { owner.send_delayed_frame().await });
        } else {
            self.emit_screencast_frame(request).await;
        }
    }

    fn set_viewport(&self, request: &Value) {
        *self.state.viewport.lock().unwrap() = Some((
            request["params"]["width"].as_u64().unwrap(),
            request["params"]["height"].as_u64().unwrap(),
        ));
    }

    async fn download_events(&self) {
        let path = self.state.transfer.lock().unwrap().clone().unwrap();
        std::fs::write(path.join("fixture-guid"), b"fixture-download").unwrap();
        for event in [
            json!({"method":"Browser.downloadWillBegin","params":{
                "frameId":"root","guid":"fixture-guid","suggestedFilename":"fixture.txt"
            }}),
            json!({"method":"Browser.downloadProgress","params":{
                "guid":"fixture-guid","state":"completed"
            }}),
        ] {
            self.emit(event).await;
        }
    }

    async fn input(&self, method: &str, request: &Value, reply: &mut Value) {
        match method {
            "Storage.getCookies" => {
                reply["result"] = json!({"cookies":[
                    {"domain":"fixture.example","path":"/private","name":"sid","value":"cookie-private"},
                    {"domain":"elsewhere.example","path":"/","name":"keep","value":"unrelated"}
                ]})
            }
            "Browser.setDownloadBehavior" => {
                if let Some(path) = request["params"]["downloadPath"].as_str() {
                    *self.state.transfer.lock().unwrap() = Some(path.into());
                }
            }
            "Emulation.setDeviceMetricsOverride" => self.set_viewport(request),
            "DOM.getDocument" => reply["result"] = json!({"root":{"nodeId":1}}),
            "DOM.querySelectorAll" => reply["result"] = json!({"nodeIds":[2]}),
            "Input.dispatchMouseEvent" => self.mouse(request, reply).await,
            _ => {}
        }
    }

    async fn mouse(&self, request: &Value, reply: &mut Value) {
        let kind = &request["params"]["type"];
        if *kind == "mousePressed"
            && self
                .state
                .reject_mouse_press_once
                .swap(false, Ordering::Relaxed)
        {
            *reply = json!({"id":request["id"],"error":{
                "code":-32000,"message":"fixture rejected mouse press"
            }});
        } else if *kind == "mouseReleased"
            && self.state.download_next.swap(false, Ordering::Relaxed)
        {
            self.download_events().await;
        }
    }

    fn evaluate_element(&self, script: &str) -> Value {
        let params: Value = serde_json::from_str(
            script
                .rsplit_once(")(")
                .unwrap()
                .1
                .strip_suffix(')')
                .unwrap(),
        )
        .unwrap();
        match params["ref"].as_str() {
            Some("e2") => json!({"state":"overlay"}),
            Some("e3") => json!({"state":"stale"}),
            _ if params["action"] == "select" => {
                json!({"state":"ready","selected":[params["value"]]})
            }
            _ => json!({"state":"ready","x":40,"y":50}),
        }
    }

    fn viewport_dimensions(&self) -> Value {
        let (width, height) = self.state.viewport.lock().unwrap().unwrap_or((1280, 720));
        json!({"width":width,"height":height})
    }

    fn evaluated_value(&self, script: &str) -> Value {
        if script.contains("chrome.developerPrivate") {
            return json!({"inDeveloperMode":false,"extensions":[],"eligibleExtensionIds":[]});
        }
        if script.contains("document.readyState") {
            return json!(true);
        }
        if script.contains("const elements = [...document.querySelectorAll") {
            return self.evaluate_element(script);
        }
        if script.contains("window.innerWidth") {
            return self.viewport_dimensions();
        }
        json!({"text":"fixture body","text_truncated":false,"elements":[],"element_count":0})
    }

    fn evaluate(&self, request: &Value, reply: &mut Value) -> bool {
        let script = request["params"]["expression"].as_str().unwrap_or("");
        if script.contains("const body = document.body")
            && self
                .state
                .fail_snapshot_evaluation_once
                .swap(false, Ordering::Relaxed)
        {
            reply["result"] = json!({
                "exceptionDetails":{"text":"synthetic-private-page-content"}
            });
            return true;
        }
        reply["result"] = json!({"result":{
            "type":"object","value":self.evaluated_value(script)
        }});
        false
    }

    async fn emit_fixture_event(&self, method: &str, request: &Value) {
        let event = match method {
            "Test.detach" => json!({
                "method":"Target.detachedFromTarget",
                "params":{"sessionId":request["sessionId"]}
            }),
            "Test.event" => json!({
                "method":"Page.loadEventFired","sessionId":"fixture-session",
                "params":{"timestamp":1}
            }),
            _ => return,
        };
        self.emit(event).await;
    }

    async fn test_actions(&self, method: &str, request: &Value, reply: &mut Value) {
        match method {
            "Test.reject" => {
                *reply = json!({"id":request["id"],"error":{
                    "code":-32000,"message":"never expose this provider payload"
                }})
            }
            "Test.crossSession" => reply["sessionId"] = json!("wrong-session"),
            _ => self.emit_fixture_event(method, request).await,
        }
    }

    fn delay(&self, method: &str, request: &Value) -> u64 {
        match method {
            "Browser.getVersion" => self.state.delay_version.load(Ordering::Relaxed) as u64,
            "Target.attachToTarget"
                if matches!(
                    request["params"]["targetId"].as_str(),
                    Some("late-target" | "cancel-target")
                ) =>
            {
                self.state.delay_attach.load(Ordering::Relaxed) as u64
            }
            "Target.detachFromTarget" => self.state.delay_detach.load(Ordering::Relaxed) as u64,
            "Test.slow" => 150,
            "Test.late" => 200,
            "Page.captureScreenshot" if request["params"]["format"] == "jpeg" => {
                self.state.screenshot_delay.load(Ordering::Relaxed) as u64
            }
            _ => 0,
        }
    }

    fn page_method(method: &str) -> bool {
        matches!(
            method,
            "Page.navigate"
                | "Page.getFrameTree"
                | "Security.enable"
                | "Page.captureScreenshot"
                | "Page.getLayoutMetrics"
                | "Page.startScreencast"
        )
    }

    async fn route(&self, method: &str, request: &Value, reply: &mut Value) -> bool {
        match fake_route(method) {
            FakeRoute::Target => self.target(method, request, reply),
            FakeRoute::Page => self.page(method, request, reply).await,
            FakeRoute::Runtime => return self.evaluate(request, reply),
            FakeRoute::Test => self.test_actions(method, request, reply).await,
            FakeRoute::Input => self.input(method, request, reply).await,
        }
        false
    }

    fn schedule_reply(&self, reply: Value, delay: u64) {
        let owner = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            owner.emit(reply).await;
        });
    }

    async fn handle(&self, request: Value) -> bool {
        self.state.requests.lock().unwrap().push(request.clone());
        self.state.first_request.notify_one();
        let method = request["method"].as_str().unwrap();
        if method == "Test.close" {
            let _ = self.tx.send(Message::Close(None)).await;
            return false;
        }
        let mut reply = self.initial_reply(&request);
        if self.route(method, &request, &mut reply).await {
            self.emit(reply).await;
        } else {
            self.schedule_reply(reply, self.delay(method, &request));
        }
        true
    }
}

async fn pump_peer_output(
    mut output: futures_util::stream::SplitSink<WebSocket, Message>,
    mut rx: tokio::sync::mpsc::Receiver<Message>,
) {
    while let Some(message) = rx.recv().await {
        if output.send(message).await.is_err() {
            break;
        }
    }
}

async fn read_peer_requests(
    mut input: futures_util::stream::SplitStream<WebSocket>,
    owner: &MockPeer,
) {
    while let Some(Ok(message)) = input.next().await {
        let Message::Text(text) = message else { break };
        let request: Value = serde_json::from_str(&text).unwrap();
        if !owner.handle(request).await {
            break;
        }
    }
}

async fn peer(socket: WebSocket, state: Arc<FixtureState>) {
    state.sockets.fetch_add(1, Ordering::Relaxed);
    let (output, input) = socket.split();
    let (tx, rx) = tokio::sync::mpsc::channel::<Message>(32);
    let sender = tokio::spawn(pump_peer_output(output, rx));
    let owner = MockPeer { state, tx };
    read_peer_requests(input, &owner).await;
    drop(owner);
    let _ = sender.await;
}
fn supervisor_method(body: &str) -> String {
    let document = roxmltree::Document::parse(body).unwrap();
    document
        .descendants()
        .find(|node| node.has_tag_name("methodName"))
        .unwrap()
        .text()
        .unwrap()
        .into()
}

fn supervisor_body(state: &FixtureState, method: &str) -> String {
    match method {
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
    }
}

async fn supervisor(
    State(state): State<Arc<FixtureState>>,
    headers: axum::http::HeaderMap,
    body: String,
) -> Response {
    if headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        != Some("Basic YnJvd3NlcjpmaXh0dXJlLXRva2Vu")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let method = supervisor_method(&body);
    state.rpc.lock().unwrap().push(method.clone());
    let response = supervisor_body(&state, &method);
    format!(
        "<methodResponse><params><param><value>{response}</value></param></params></methodResponse>"
    )
    .into_response()
}

fn fixture_request_count(state: &FixtureState, method: &str) -> usize {
    state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["method"] == method)
        .count()
}

fn assert_no_browser_close(fixture: &Fixture) {
    assert_eq!(fixture_request_count(&fixture.state, "Browser.close"), 0);
}

async fn assert_concurrent_cdp_replies(cdp: &Cdp, session: &str) {
    let mut events = cdp.events();
    let slow = cdp.call_session(Some(session), "Test.slow", json!({}), WAIT);
    let fast = cdp.call_session(Some(session), "Test.event", json!({}), WAIT);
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
}

async fn assert_cross_session_rejection(cdp: &Cdp, session: &str) {
    assert_eq!(
        cdp.call("Test.reject", json!({}), WAIT).await,
        Err(CdpError::Rejected(-32000))
    );
    assert_eq!(
        cdp.call_session(Some(session), "Test.crossSession", json!({}), WAIT)
            .await,
        Err(CdpError::Protocol)
    );
}

async fn assert_closed_cdp_rejects_reuse(cdp: Cdp, session: &str, fixture: &Fixture) {
    cdp.detach(session, WAIT).await.unwrap();
    cdp.close().await;
    assert!(!cdp.alive());
    assert_eq!(
        cdp.call("Test.event", json!({}), WAIT).await,
        Err(CdpError::Disconnected)
    );
    assert_no_browser_close(fixture);
}

#[tokio::test]
async fn requests_correlate_sessions_and_events_without_replay() {
    let fixture = Fixture::new().await;
    let cdp = Cdp::connect(&fixture.endpoint(), WAIT).await.unwrap();
    let session = cdp.attach("target", WAIT).await.unwrap();
    assert_eq!(session, "fixture-session");
    assert_concurrent_cdp_replies(&cdp, &session).await;
    assert_cross_session_rejection(&cdp, &session).await;
    assert_closed_cdp_rejects_reuse(cdp, &session, &fixture).await;
}

async fn assert_timeout_never_replayed(cdp: &Cdp) {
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
}

#[tokio::test]
async fn deadline_and_disconnect_never_replay_sent_commands() {
    let fixture = Fixture::new().await;
    let cdp = Cdp::connect(&fixture.endpoint(), WAIT).await.unwrap();
    assert_timeout_never_replayed(&cdp).await;
    cdp.close().await;
    assert_eq!(fixture_request_count(&fixture.state, "Test.late"), 1);
    assert_eq!(fixture_request_count(&fixture.state, "Test.close"), 1);
}

async fn cancelled_owner_waiter_keeps_single_transport(lifecycle: &Lifecycle) {
    let first = tokio::spawn({
        let owner = lifecycle.clone();
        async move { owner.ensure().await }
    });
    tokio::time::sleep(Duration::from_millis(70)).await;
    first.abort();
    let (a, b) = tokio::join!(lifecycle.ensure(), lifecycle.ensure());
    assert!(a.unwrap().alive());
    assert!(b.unwrap().alive());
}

fn assert_supervisor_read_only(fixture: &Fixture) {
    assert!(
        fixture
            .state
            .rpc
            .lock()
            .unwrap()
            .iter()
            .all(|method| method == "supervisor.getProcessInfo")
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
    cancelled_owner_waiter_keeps_single_transport(&lifecycle).await;
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 1);
    lifecycle.shutdown().await;
    assert!(lifecycle.attached().is_none());
    assert_supervisor_read_only(&fixture);
}

async fn assert_manually_stopped(lifecycle: &Lifecycle) {
    let client = lifecycle.ensure().await.unwrap();
    lifecycle.hard_stop().await.unwrap();
    assert!(!client.alive());
    assert!(matches!(
        lifecycle.ensure().await,
        Err(LifecycleError::Stopped)
    ));
    assert!(lifecycle.process_state().await.unwrap().manually_stopped);
}

async fn assert_no_duplicate_supervisor_start(fixture: &Fixture) {
    assert!(
        fixture
            .control()
            .command(Action::Start, || panic!("already running"))
            .await
            .unwrap()
            .running
    );
}

async fn assert_explicit_restart(fixture: &Fixture, lifecycle: &Lifecycle) {
    let prepared = Arc::new(AtomicUsize::new(0));
    let count = prepared.clone();
    assert!(
        lifecycle
            .restart(move || {
                count.fetch_add(1, Ordering::Relaxed);
                Ok(())
            })
            .await
            .unwrap()
            .alive()
    );
    assert_eq!(prepared.load(Ordering::Relaxed), 1);
    assert_no_duplicate_supervisor_start(fixture).await;
}

fn assert_exact_supervisor_commands(fixture: &Fixture) {
    let calls = fixture.state.rpc.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|method| *method == "supervisor.stopProcess")
            .count(),
        2
    );
    assert_eq!(
        calls
            .iter()
            .filter(|method| *method == "supervisor.startProcess")
            .count(),
        1
    );
}

#[tokio::test]
async fn explicit_lifecycle_is_idempotent_and_manual_stop_is_respected() {
    let fixture = Fixture::new().await;
    let lifecycle = fixture.lifecycle();
    assert_manually_stopped(&lifecycle).await;
    assert_explicit_restart(&fixture, &lifecycle).await;
    lifecycle.shutdown().await;
    assert_exact_supervisor_commands(&fixture);
}

async fn assert_native_browser_baseline(fixture: &Fixture, browser: &Browser) {
    assert_eq!(browser.status().await.unwrap()["context_usable"], false);
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 0);
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
}

async fn open_fixture_page(browser: &Browser) -> String {
    let opened = browser
        .open("https://fixture.example/page".into(), String::new())
        .await
        .unwrap();
    assert_eq!(opened["http_status"], 201);
    assert_eq!(opened["url"], "https://fixture.example/page");
    opened["page_id"].as_str().unwrap().into()
}

async fn assert_native_snapshot_and_label(fixture: &Fixture, browser: &Browser, id: &str) {
    let snapshot = browser
        .snapshot(id.into(), Some(100), Some(10))
        .await
        .unwrap();
    assert_eq!(snapshot["text"], "fixture body");
    browser.set_label(id, "Fixture", false).await.unwrap();
    assert_eq!(
        browser.pages().await.unwrap()["pages"][0]["label"],
        "Fixture"
    );
    assert_eq!(
        fixture_request_count(&fixture.state, "Target.attachToTarget"),
        2
    );
}

async fn assert_native_policy_lock(browser: &Browser, id: &str) {
    browser
        .policy()
        .update(|policy| {
            policy.blocked_target_ids.insert(id.into());
        })
        .unwrap();
    assert!(browser.snapshot(id.into(), None, None).await.is_err());
    let locked = browser.pages().await.unwrap();
    assert_eq!(locked["pages"][0]["locked"], true);
    assert_eq!(locked["pages"][0]["url"], "");
    assert!(browser.close_page(id.into(), false).await.is_err());
    browser.close_page(id.into(), true).await.unwrap();
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
}

#[tokio::test]
async fn native_browser_inventory_navigation_and_session_reuse() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    assert_native_browser_baseline(&fixture, &browser).await;
    let id = open_fixture_page(&browser).await;
    assert_native_snapshot_and_label(&fixture, &browser, &id).await;
    assert_native_policy_lock(&browser, &id).await;
    browser.shutdown().await;
    assert_no_browser_close(&fixture);
}

#[tokio::test]
async fn idle_cleanup_does_not_attach_or_probe_a_disconnected_browser() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);

    assert_eq!(browser.cleanup_idle().await.unwrap(), 0);
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 0);
    assert!(fixture.state.rpc.lock().unwrap().is_empty());
    assert!(fixture.state.requests.lock().unwrap().is_empty());
}

fn fixture_browser_deadlines() -> Deadlines {
    Deadlines {
        connect: WAIT,
        startup: WAIT,
        reconnect_backoff: WAIT,
    }
}

fn fixture_settings(fixture: &Fixture, root: &std::path::Path) -> Settings {
    Settings {
        cdp_url: fixture.address.clone(),
        endpoint: fixture.endpoint(),
        control_url: format!("{}/RPC2", fixture.address),
        control_token: "fixture-token".into(),
        workspace: root.join("workspace"),
        profile_dir: root.join("profile"),
        transfer_dir: root.to_owned(),
        executable_path: "/usr/bin/chromium".into(),
        timezone: "UTC".into(),
        timeout: WAIT,
        click_timeout: Duration::from_millis(250),
        deadlines: fixture_browser_deadlines(),
        developer_sync_timeout: WAIT,
        idle_cleanup_interval: WAIT,
        max_snapshot_text_chars: 30000,
        max_snapshot_elements: 250,
    }
}

fn browser_fixture(fixture: &Fixture) -> (tempfile::TempDir, Browser) {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("workspace")).unwrap();
    let browser = Browser::new(fixture_settings(fixture, root.path())).unwrap();
    (root, browser)
}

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

async fn seed_corrupt_configuration(pool: &sqlx::SqlitePool) {
    sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
        .bind("{not-json")
        .execute(pool)
        .await
        .unwrap();
}

fn assert_malformed_policy_error(message: &str) {
    assert!(message.contains("stored Playwright session policy JSON is malformed"));
    assert!(
        !message.contains("{not-json"),
        "stored data must not leak into MCP errors"
    );
}

async fn corrupted_session_store(
    path: &std::path::Path,
) -> briareus_playwright::session_policy::Store {
    use briareus_playwright::session_policy::Store;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    seed_corrupt_configuration(&pool).await;
    Store::Sqlite(pool)
}

async fn start_corrupt_managed_hand(
    browser: Browser,
    store: briareus_playwright::session_policy::Store,
) -> (String, tokio::task::JoinHandle<()>) {
    use briareus_hand_core::ServiceIdentity;
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_playwright::{mcp::Hand, sessions::Sessions};
    let app = private_mcp_router(
        Hand {
            browser,
            sessions: Some(Sessions::new(store)),
            telemetry: owner_test_telemetry(),
            user_guidance: None,
        },
        ServiceIdentity::new("playwright", "Playwright", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

async fn assert_corrupted_storage_fails_managed_only(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
) {
    use rmcp::model::CallToolRequestParams;
    assert_eq!(client.peer().list_all_tools().await.unwrap().len(), 30);
    let internal = client
        .peer()
        .call_tool(CallToolRequestParams::new("browser_status"))
        .await
        .unwrap();
    assert_ne!(internal.is_error, Some(true));
    assert_managed_policy_denied(client).await;
}

#[tokio::test]
async fn malformed_managed_policy_reports_explicit_mcp_error_without_disabling_internal() {
    use rmcp::{ServiceExt, transport::StreamableHttpClientTransport};
    let fixture = Fixture::new().await;
    let (root, browser) = browser_fixture(&fixture);
    let store = corrupted_session_store(&root.path().join("corrupted-policy.sqlite")).await;
    let (url, server) = start_corrupt_managed_hand(browser.clone(), store).await;
    let client = ().serve(StreamableHttpClientTransport::from_uri(url)).await.unwrap();
    assert_corrupted_storage_fails_managed_only(&client).await;
    client.cancel().await.unwrap();
    server.abort();
    browser.shutdown().await;
}

type OperatorWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn operator_read(socket: &mut OperatorWs) -> Value {
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    loop {
        match socket.next().await {
            Some(Ok(WsMessage::Text(text))) => return serde_json::from_str(&text).unwrap(),
            Some(Ok(_)) => {}
            _ => panic!("operator socket closed unexpectedly"),
        }
    }
}

async fn operator_kind(socket: &mut OperatorWs, kind: &str, deadline: Duration) -> Value {
    tokio::time::timeout(deadline, async {
        loop {
            let value = operator_read(socket).await;
            if value["type"] == kind {
                return value;
            }
        }
    })
    .await
    .unwrap()
}

async fn operator_send(socket: &mut OperatorWs, value: Value) {
    use tokio_tungstenite::tungstenite::Message as WsMessage;
    socket
        .send(WsMessage::Text(value.to_string().into()))
        .await
        .unwrap();
}

async fn operator_socket(endpoint: &str) -> OperatorWs {
    use tokio_tungstenite::{connect_async, tungstenite::client::IntoClientRequest};
    let mut request = endpoint.into_client_request().unwrap();
    request
        .headers_mut()
        .insert("authorization", "Bearer fixture-token".parse().unwrap());
    connect_async(request).await.unwrap().0
}

async fn operator_listener(browser: &Browser) -> (String, tokio::task::JoinHandle<()>) {
    use briareus_playwright::operator;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("ws://{}/operator/ws", listener.local_addr().unwrap());
    let app = operator::router(browser.clone(), "fixture-token".into());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (endpoint, server)
}

fn owner_test_telemetry() -> briareus_hand_core::Telemetry {
    use briareus_hand_core::{Telemetry, TelemetryConfig};
    Telemetry::start(TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-playwright".into(),
        scope: "playwright".into(),
        namespace: "test".into(),
        metric_interval: Duration::from_secs(30),
    })
    .unwrap()
}

async fn serve_mcp_fixture(
    app: axum::Router,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, server)
}

async fn native_mcp_app(browser: &Browser) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    use briareus_hand_core::ServiceIdentity;
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_playwright::{mcp::Hand, operator};
    let app = private_mcp_router(
        Hand {
            browser: browser.clone(),
            sessions: None,
            telemetry: owner_test_telemetry(),
            user_guidance: None,
        },
        ServiceIdentity::new("playwright", "Playwright", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    )
    .merge(operator::router(browser.clone(), "fixture-token".into()));
    serve_mcp_fixture(app).await
}

async fn assert_mcp_passive_status(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
) {
    use rmcp::model::CallToolRequestParams;
    assert_eq!(client.peer().list_all_tools().await.unwrap().len(), 30);
    let status = client
        .peer()
        .call_tool(CallToolRequestParams::new("browser_status"))
        .await
        .unwrap();
    assert_eq!(status.structured_content.unwrap()["context_usable"], false);
}

fn assert_native_operator_frame_ack(fixture: &Fixture) {
    assert!(
        fixture
            .state
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request["method"] == "Page.screencastFrameAck")
    );
}

async fn finish_native_operator(
    fixture: &Fixture,
    browser: &Browser,
    server: tokio::task::JoinHandle<()>,
) {
    browser.shutdown().await;
    server.abort();
    assert_native_operator_frame_ack(fixture);
}

async fn assert_mcp_owner_catalog(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
) -> String {
    use rmcp::model::CallToolRequestParams;
    assert_mcp_passive_status(client).await;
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
    let body = opened.structured_content.unwrap();
    assert_eq!(body["http_status"], 201);
    body["page_id"].as_str().unwrap().into()
}

async fn assert_operator_rejects_unauthenticated(endpoint: &str) {
    use tokio_tungstenite::{connect_async, tungstenite::Message as WsMessage};
    let (mut socket, _) = connect_async(endpoint).await.unwrap();
    let message = socket.next().await.unwrap().unwrap();
    assert!(matches!(message, WsMessage::Close(Some(frame)) if u16::from(frame.code) == 4401));
}

async fn require_live_operator_jpeg(socket: &mut OperatorWs) {
    // A fallback frame may precede the live stream; neither grants access.
    let frame = operator_until(socket, WAIT, |value| {
        value["type"] == "frame" && value["data"] == "fixture-jpeg"
    })
    .await;
    assert_eq!(frame["data"], "fixture-jpeg");
}

async fn assert_operator_frame_and_revoke(socket: &mut OperatorWs, id: &str) {
    let state = operator_kind(socket, "state", WAIT).await;
    assert_eq!(state["selected_page_id"], id);
    require_live_operator_jpeg(socket).await;
    operator_send(
        socket,
        json!({
            "type":"set_page_agent_access","page_id":id,"allowed":false
        }),
    )
    .await;
    let revoked = operator_kind(socket, "state", WAIT).await;
    assert_eq!(revoked["pages"][0]["page_agent_access"], false);
}

async fn assert_revoked_mcp_snapshot(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    id: &str,
) {
    use rmcp::model::CallToolRequestParams;
    let denied = client
        .peer()
        .call_tool(
            CallToolRequestParams::new("browser_snapshot")
                .with_arguments(json!({"page_id":id}).as_object().cloned().unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(denied.is_error, Some(true));
}

async fn release_operator_socket(socket: &mut OperatorWs, browser: &Browser) {
    operator_send(socket, json!({"type":"release"})).await;
    tokio::time::timeout(WAIT, async {
        while browser.tabs().operator_count().unwrap() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn assert_native_operator_protocol(
    address: std::net::SocketAddr,
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
    browser: &Browser,
) {
    let id = assert_mcp_owner_catalog(client).await;
    let endpoint = format!("ws://{address}/operator/ws");
    assert_operator_rejects_unauthenticated(&endpoint).await;
    let mut socket = operator_socket(&endpoint).await;
    assert_operator_frame_and_revoke(&mut socket, &id).await;
    assert_revoked_mcp_snapshot(client, &id).await;
    release_operator_socket(&mut socket, browser).await;
}

#[tokio::test]
async fn native_http_mcp_and_operator_contract() {
    use rmcp::{ServiceExt, transport::StreamableHttpClientTransport};
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let (address, server) = native_mcp_app(&browser).await;
    let client = ()
        .serve(StreamableHttpClientTransport::from_uri(format!(
            "http://{address}/mcp"
        )))
        .await
        .unwrap();
    assert_native_operator_protocol(address, &client, &browser).await;
    drop(client);
    finish_native_operator(&fixture, &browser, server).await;
}

async fn operator_until(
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

fn assert_no_supervisor_restarts(fixture: &Fixture) {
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

async fn open_two_fixture_pages(browser: &Browser) -> (String, String) {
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

fn assert_restored_locked_page(restored: &Value, previous_id: &str) -> String {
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

async fn locked_new_tab(browser: &Browser) -> String {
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
        .update(|policy| {
            policy.blocked_target_ids.insert(id.clone());
        })
        .unwrap();
    id
}

async fn assert_delayed_close_ack(fixture: &Fixture, socket: &mut OperatorWs, id: &str) {
    operator_until(socket, WAIT, |value| {
        value["type"] == "frame" && value["page_id"] == id
    })
    .await;
    fixture.state.close_delay.store(350, Ordering::Relaxed);
    let started = tokio::time::Instant::now();
    operator_send(socket, json!({"type":"close_page","page_id":id})).await;
    let closed = operator_until(socket, WAIT, |value| {
        assert_ne!(value["type"], "error", "unexpected close error: {value}");
        value["type"] == "state"
    })
    .await;
    assert!(started.elapsed() >= Duration::from_millis(350));
    assert_eq!(closed["page_count"], 0);
    assert_eq!(closed["can_reopen_closed_tab"], true);
    fixture.state.close_delay.store(0, Ordering::Relaxed);
}

async fn assert_locked_new_tab_restored(
    socket: &mut OperatorWs,
    browser: &Browser,
    previous_id: &str,
) {
    operator_send(
        socket,
        json!({
            "type":"reopen_closed_page","request_id":"restore-test"
        }),
    )
    .await;
    let restored = operator_until(socket, WAIT, |value| {
        assert_ne!(value["type"], "error", "unexpected restore error: {value}");
        value["type"] == "state" && value["request_id"] == "restore-test"
    })
    .await;
    let id = assert_restored_locked_page(&restored, previous_id);
    assert!(browser.snapshot(id, None, None).await.is_err());
}

#[tokio::test]
async fn closing_selected_target_waits_for_disappearance_and_reopens_locked_new_tab() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let id = locked_new_tab(&browser).await;
    let (endpoint, server) = operator_listener(&browser).await;
    let mut socket = operator_socket(&endpoint).await;
    assert_delayed_close_ack(&fixture, &mut socket, &id).await;
    assert_locked_new_tab_restored(&mut socket, &browser, &id).await;
    release_operator_socket(&mut socket, &browser).await;
    drop(socket);
    browser.shutdown().await;
    server.abort();
}

async fn assert_empty_operator_state(browser: &Browser, token: &str) {
    let state = browser.operator_state(token).await.unwrap();
    assert_eq!(state["page_count"], 0);
    assert_eq!(state["selected_page_id"], "");
    assert_eq!(state["running"], true);
    assert_eq!(state["manually_stopped"], false);
    assert_eq!(browser.pages().await.unwrap()["count"], 0);
}

fn assert_reserved_idle_page(fixture: &Fixture) -> String {
    let targets = fixture.state.targets.lock().unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0]["url"], "about:blank#briareus-v1-idle");
    targets[0]["targetId"].as_str().unwrap().into()
}

async fn assert_idle_page_unaddressable(browser: &Browser, id: &str) {
    assert!(browser.close_page(id.into(), true).await.is_err());
    assert!(browser.debug_target(id).await.is_err());
    assert!(browser.snapshot(id.into(), None, None).await.is_err());
    assert_eq!(browser.close_all(true).await.unwrap()["closed_count"], 0);
}

async fn assert_still_attached(browser: &Browser, client: &Cdp) {
    assert_eq!(browser.status().await.unwrap()["context_usable"], true);
    assert!(client.same_connection(&browser.lifecycle().attached().unwrap()));
}

async fn assert_reopened_non_idle_page(
    fixture: &Fixture,
    browser: &Browser,
    old: [&Value; 2],
    idle: &str,
    client: &Cdp,
) {
    let opened = browser
        .open("chrome://newtab/".into(), String::new())
        .await
        .unwrap();
    for previous in old {
        assert_ne!(opened["page_id"], previous["page_id"]);
    }
    assert_eq!(browser.pages().await.unwrap()["count"], 1);
    let targets = fixture.state.targets.lock().unwrap();
    assert_eq!(targets.len(), 1);
    assert_ne!(targets[0]["targetId"], idle);
    drop(targets);
    assert!(client.same_connection(&browser.lifecycle().attached().unwrap()));
    assert_eq!(
        fixture.state.last_physical_closes.load(Ordering::Relaxed),
        0
    );
    assert_supervisor_read_only(fixture);
}

async fn assert_replacement_hand_does_not_publish_idle(fixture: &Fixture) {
    let (_root, replacement) = browser_fixture(fixture);
    let token = replacement.operator_acquire().await.unwrap();
    assert_eq!(
        replacement.operator_state(&token).await.unwrap()["page_count"],
        0
    );
    assert_eq!(fixture.state.targets.lock().unwrap().len(), 1);
    replacement.operator_release(&token);
    replacement.shutdown().await;
}

async fn assert_empty_browser_reuses_cdp(
    fixture: &Fixture,
    browser: &Browser,
    pages: [&Value; 2],
    client: &Cdp,
    token: &str,
) {
    assert_eq!(browser.close_all(true).await.unwrap()["closed_count"], 2);
    assert_empty_operator_state(browser, token).await;
    let idle = assert_reserved_idle_page(fixture);
    assert_idle_page_unaddressable(browser, &idle).await;
    browser.operator_release(token);
    let next = browser.operator_acquire().await.unwrap();
    assert_eq!(
        browser.operator_state(&next).await.unwrap()["page_count"],
        0
    );
    assert_still_attached(browser, client).await;
    assert_reopened_non_idle_page(fixture, browser, pages, &idle, client).await;
    browser.close_all(true).await.unwrap();
    browser.operator_release(&next);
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
    assert_empty_browser_reuses_cdp(&fixture, &browser, [&first, &second], &client, &token).await;
    browser.shutdown().await;
    assert_replacement_hand_does_not_publish_idle(&fixture).await;
}

async fn assert_last_tab_survives_idle_create_failure(
    fixture: &Fixture,
    browser: &Browser,
    id: &str,
) {
    fixture
        .state
        .reject_idle_target
        .store(true, Ordering::Relaxed);
    assert!(browser.close_page(id.into(), true).await.is_err());
    assert_eq!(browser.pages().await.unwrap()["count"], 1);
    assert_eq!(fixture.state.targets.lock().unwrap()[0]["targetId"], id);
    assert_eq!(
        fixture.state.last_physical_closes.load(Ordering::Relaxed),
        0
    );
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
    assert_last_tab_survives_idle_create_failure(&fixture, &browser, id).await;
    browser.shutdown().await;
}

fn attached_target_count(fixture: &Fixture, target: &str) -> usize {
    fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| {
            request["method"] == "Target.attachToTarget" && request["params"]["targetId"] == target
        })
        .count()
}

fn orphan_detach_seen(fixture: &Fixture, prefix: &str) -> bool {
    fixture
        .state
        .requests
        .lock()
        .unwrap()
        .iter()
        .any(|request| {
            request["method"] == "Target.detachFromTarget"
                && request["params"]["sessionId"]
                    .as_str()
                    .is_some_and(|session| session.starts_with(prefix))
        })
}

async fn live_operator_socket(browser: &Browser) -> (OperatorWs, tokio::task::JoinHandle<()>) {
    let (endpoint, server) = operator_listener(browser).await;
    let mut socket = operator_socket(&endpoint).await;
    let initial = operator_kind(&mut socket, "state", WAIT).await;
    assert_eq!(initial["capabilities"]["correlated_selection"], true);
    (socket, server)
}

#[tokio::test]
async fn operator_site_cookies_are_scoped_and_redacted() {
    let fixture = Fixture::new().await;
    let (_root, browser) = browser_fixture(&fixture);
    let id = open_fixture_page(&browser).await;
    let (mut socket, server) = live_operator_socket(&browser).await;
    for (action, minutes, host) in [
        ("list", 0, "fixture.example"),
        ("timer", 60, "fixture.example"),
        ("timer", 0, "fixture.example"),
        ("cookies", 0, "elsewhere.example"),
        ("cookies", 0, "fixture.example"),
    ] {
        check_site_command(&mut socket, &id, action, minutes, host).await;
    }
    server.abort();
    check_deleted_cookie(&fixture);
}
async fn check_site_command(
    socket: &mut OperatorWs,
    id: &str,
    action: &str,
    minutes: u16,
    host: &str,
) {
    operator_send(socket,json!({"type":"site_cookies","action":action,"minutes":minutes,"host":host,"page_id":id,"request_id":"sites"})).await;
    let reply = operator_until(socket, WAIT, |v| v["request_id"] == "sites").await;
    if host == "elsewhere.example" {
        assert_eq!(reply["type"], "error");
        return;
    }
    assert_eq!(reply["type"], "site_cookies");
    assert!(!reply.to_string().contains("cookie-private"));
    let row = &reply["rows"][0];
    assert_eq!(row["count"], 1);
    assert_eq!(row["expires"].as_u64().unwrap() > 0, minutes > 0);
    assert!(row["lastActivity"].is_number());
}

fn check_deleted_cookie(fixture: &Fixture) {
    let requests = fixture.state.requests.lock().unwrap();
    let deleted: Vec<_> = requests
        .iter()
        .filter(|v| v["method"] == "Network.deleteCookies")
        .collect();
    assert_eq!(deleted.len(), 1);
    assert_eq!(
        deleted[0]["params"],
        json!({"name":"sid","domain":"fixture.example","path":"/private"})
    );
}

async fn require_stale_navigation_error(socket: &mut OperatorWs) {
    operator_send(
        socket,
        json!({
            "type":"navigate","page_id":"stale-target","url":"https://fixture.example/wrong",
            "request_id":"stale-navigation"
        }),
    )
    .await;
    let rejected = operator_until(socket, WAIT, |value| {
        value["type"] == "error" && value["request_id"] == "stale-navigation"
    })
    .await;
    assert_eq!(rejected["request_id"], "stale-navigation");
}

async fn wait_for_orphan_detach(fixture: &Fixture, target: &str) {
    let prefix = format!("{target}-session-");
    tokio::time::timeout(WAIT, async {
        while !orphan_detach_seen(fixture, &prefix) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn assert_late_attach_not_replayed(fixture: &Fixture, cdp: &Cdp) {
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
    wait_for_orphan_detach(fixture, "late-target").await;
    assert_eq!(attached_target_count(fixture, "late-target"), 1);
}

async fn assert_detach_preserves_browser_transport(fixture: &Fixture, cdp: &Cdp) {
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
}

#[tokio::test]
async fn late_page_attachment_and_detach_leave_shared_cdp_alive() {
    let fixture = Fixture::new().await;
    let cdp = Cdp::connect(&fixture.endpoint(), WAIT).await.unwrap();
    assert_late_attach_not_replayed(&fixture, &cdp).await;
    assert_detach_preserves_browser_transport(&fixture, &cdp).await;
    cdp.close().await;
}

async fn assert_one_slow_probe_keeps_transport(
    fixture: &Fixture,
    lifecycle: &Lifecycle,
    original: &Cdp,
) {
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
            .is_some_and(|client| client.same_connection(original))
    );
    fixture.state.delay_version.store(0, Ordering::Relaxed);
}

#[tokio::test]
async fn one_delayed_health_probe_never_replaces_a_live_shared_connection() {
    let fixture = Fixture::new().await;
    let lifecycle = fixture.lifecycle();
    let original = lifecycle.ensure().await.unwrap();
    assert_one_slow_probe_keeps_transport(&fixture, &lifecycle, &original).await;
    assert!(lifecycle.ensure().await.unwrap().same_connection(&original));
    assert_eq!(fixture.state.sockets.load(Ordering::Relaxed), 1);
    lifecycle.shutdown().await;
}

async fn wait_for_attach_request(fixture: &Fixture, target: &str) {
    tokio::time::timeout(WAIT, async {
        while attached_target_count(fixture, target) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

async fn cancel_page_waiter(fixture: &Fixture, browser: &Browser) {
    fixture.state.delay_attach.store(350, Ordering::Relaxed);
    let waiting = tokio::spawn({
        let owner = browser.clone();
        async move { owner.operator_input_session("cancel-target").await }
    });
    wait_for_attach_request(fixture, "cancel-target").await;
    waiting.abort();
    let _ = waiting.await;
}

async fn wait_until_detached(page: &briareus_playwright::page::PageSession) {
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
}

async fn assert_cancelled_attachment_reused(fixture: &Fixture, browser: &Browser) -> String {
    let (lease, page) = browser
        .operator_input_session("cancel-target")
        .await
        .unwrap();
    let session_id = page.session_id().to_owned();
    assert_eq!(attached_target_count(fixture, "cancel-target"), 1);
    page.call("Test.detach", json!({})).await.unwrap();
    wait_until_detached(&page).await;
    drop(page);
    drop(lease);
    session_id
}

async fn assert_replacement_attachment_preserves_cdp(
    fixture: &Fixture,
    browser: &Browser,
    original: &Cdp,
    first_id: &str,
) {
    fixture.state.delay_attach.store(0, Ordering::Relaxed);
    let (_lease, page) = browser
        .operator_input_session("cancel-target")
        .await
        .unwrap();
    assert_ne!(page.session_id(), first_id);
    assert!(
        browser
            .lifecycle()
            .attached()
            .is_some_and(|client| client.same_connection(original))
    );
    assert_eq!(attached_target_count(fixture, "cancel-target"), 2);
    drop(page);
}

#[tokio::test]
async fn cancelled_attachment_waiter_and_detached_page_reuse_other_sessions() {
    let fixture = Fixture::new().await;
    fixture.state.targets.lock().unwrap().push(json!({
        "targetId":"cancel-target","type":"page","title":"Cancel fixture",
        "url":"https://fixture.example/cancel"
    }));
    let (_root, browser) = browser_fixture(&fixture);
    let original = browser.ensure().await.unwrap();
    cancel_page_waiter(&fixture, &browser).await;
    let first = assert_cancelled_attachment_reused(&fixture, &browser).await;
    assert_replacement_attachment_preserves_cdp(&fixture, &browser, &original, &first).await;
    browser.shutdown().await;
}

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

async fn assert_managed_policy_denied(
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

mod unified {
    use super::*;
    use briareus_hand_core::{ServiceIdentity, Telemetry, TelemetryConfig};
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_playwright::{
        mcp::Hand,
        session_policy::{Rights, Session, Store},
        sessions::Sessions,
    };
    use rmcp::{
        ErrorData, ServerHandler, ServiceExt,
        model::*,
        service::{RequestContext, RoleClient, RoleServer, RunningService},
        transport::StreamableHttpClientTransport,
    };

    #[derive(Default)]
    struct UpstreamState {
        tabs: Vec<(String, String)>,
        selected: usize,
        calls: Vec<(String, Value)>,
        input: String,
        clicked: String,
        reject_click: bool,
        drift_on_select: bool,
        stall_next_list: bool,
    }
    impl UpstreamState {
        fn tabs_reply(&self) -> CallToolResult {
            let lines = self
                .tabs
                .iter()
                .enumerate()
                .map(|(i, (title, url))| {
                    format!(
                        "- {i}: {}[{title}]({url})",
                        if i == self.selected { "(current) " } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            CallToolResult::success(vec![ContentBlock::text(format!("### Result\n{lines}"))])
        }

        fn select_tab(&mut self, args: &Value) -> std::result::Result<(), ErrorData> {
            let index = args["index"].as_u64().unwrap() as usize;
            if self.drift_on_select {
                self.drift_on_select = false;
                self.tabs
                    .insert(0, ("Intruder".into(), "https://drift.example/".into()));
            }
            if index >= self.tabs.len() {
                return Err(ErrorData::invalid_params("invalid fixture index", None));
            }
            self.selected = index;
            Ok(())
        }

        fn apply_tab_action(&mut self, args: &Value) -> std::result::Result<(), ErrorData> {
            match args["action"].as_str().unwrap_or("") {
                "list" => {}
                "select" => self.select_tab(args)?,
                "new" => {
                    let url = args["url"].as_str().unwrap().to_owned();
                    self.tabs.push(("New fixture".into(), url));
                    self.selected = self.tabs.len() - 1;
                }
                "close" => {
                    let index = args["index"].as_u64().unwrap() as usize;
                    self.tabs.remove(index);
                    self.selected = 0;
                }
                _ => return Err(ErrorData::invalid_params("invalid fixture action", None)),
            }
            Ok(())
        }

        fn snapshot(&self) -> CallToolResult {
            CallToolResult::success(vec![ContentBlock::text(format!(
                "### Page\n- Page URL: {}\n### Snapshot\n```yaml\n- generic [ref=e1]:\n  - textbox \"Value\" [ref=e2]: {}\n  - button \"Apply\" [ref=e3]\n  - paragraph [ref=e4]: {}\n```",
                self.tabs[self.selected].1, self.input, self.clicked,
            ))])
        }

        fn navigate(&mut self, url: &str) -> CallToolResult {
            self.tabs[self.selected].1 = url.into();
            CallToolResult::success(vec![ContentBlock::text("navigated")])
        }

        fn click(&mut self, args: &Value) -> CallToolResult {
            assert_eq!(args["target"], "e3");
            if self.reject_click {
                CallToolResult::error(vec![ContentBlock::text("fixture upstream action rejected")])
            } else {
                self.clicked = self.input.clone();
                CallToolResult::success(vec![ContentBlock::text("clicked")])
            }
        }

        fn passthrough_reply(name: &str) -> Option<CallToolResult> {
            let text = match name {
                "browser_evaluate" => "### Result\ntrue\n### Ran Playwright code",
                "browser_press_key" | "browser_select_option" | "browser_hover" => "action",
                "browser_take_screenshot" => "remote output path only",
                _ => return None,
            };
            Some(CallToolResult::success(vec![ContentBlock::text(text)]))
        }

        fn tool_result(
            &mut self,
            name: &str,
            args: &Value,
        ) -> std::result::Result<CallToolResult, ErrorData> {
            Ok(match name {
                "browser_tabs" => {
                    self.apply_tab_action(args)?;
                    self.tabs_reply()
                }
                "browser_navigate" => self.navigate(args["url"].as_str().unwrap()),
                "browser_navigate_back" => self.navigate_back(),
                "browser_snapshot" => self.snapshot(),
                "browser_type" => self.type_text(args),
                "browser_click" => self.click(args),
                _ => Self::passthrough_reply(name)
                    .ok_or_else(|| ErrorData::invalid_params("unexpected fixture tool", None))?,
            })
        }

        fn navigate_back(&mut self) -> CallToolResult {
            self.tabs[self.selected].1 = "https://back.example/".into();
            CallToolResult::success(vec![ContentBlock::text("back")])
        }

        fn type_text(&mut self, args: &Value) -> CallToolResult {
            assert_eq!(args["target"], "e2");
            self.input = args["text"].as_str().unwrap().into();
            CallToolResult::success(vec![ContentBlock::text("filled")])
        }
    }
    #[derive(Clone)]
    struct Upstream(Arc<Mutex<UpstreamState>>);
    const UPSTREAM_TOOL_NAMES: &[&str] = &[
        "browser_tabs",
        "browser_navigate",
        "browser_snapshot",
        "browser_click",
        "browser_type",
        "browser_evaluate",
        "browser_press_key",
        "browser_select_option",
        "browser_navigate_back",
        "browser_take_screenshot",
        "browser_hover",
        "browser_run_code_unsafe",
        "future_unknown_tool",
    ];

    fn upstream_tool_catalog() -> Vec<Tool> {
        serde_json::from_value(json!(UPSTREAM_TOOL_NAMES.iter().map(|name| json!({
            "name":name,"inputSchema":{"type":"object","properties":{},"additionalProperties":true}
        })).collect::<Vec<_>>()))
        .unwrap()
    }

    impl Upstream {
        fn stalled_inventory(&self, request: &CallToolRequestParams) -> bool {
            request.name == "browser_tabs"
                && request
                    .arguments
                    .as_ref()
                    .and_then(|args| args.get("action"))
                    .and_then(Value::as_str)
                    == Some("list")
                && std::mem::take(&mut self.0.lock().unwrap().stall_next_list)
        }
    }

    impl ServerHandler for Upstream {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
                .with_server_info(Implementation::new("official-playwright-fixture", "1"))
        }
        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> std::result::Result<ListToolsResult, ErrorData> {
            Ok(ListToolsResult::with_all_items(upstream_tool_catalog()))
        }
        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> std::result::Result<CallToolResponse, ErrorData> {
            if self.stalled_inventory(&request) {
                tokio::time::sleep(Duration::from_secs(6)).await;
            }
            let mut state = self.0.lock().unwrap();
            let name = request.name.to_string();
            let args = Value::Object(request.arguments.unwrap_or_default());
            state.calls.push((name.clone(), args.clone()));
            let response = state.tool_result(&name, &args)?;
            Ok(CallToolResponse::Complete(response))
        }
    }

    const SESSION: &str = "bs_unified_fixture";
    struct Harness {
        _root: tempfile::TempDir,
        native: Fixture,
        browser: Browser,
        sessions: Sessions,
        upstream: Arc<Mutex<UpstreamState>>,
        upstream_task: tokio::task::JoinHandle<()>,
        hand_task: tokio::task::JoinHandle<()>,
        url: String,
    }
    fn upstream_state() -> Arc<Mutex<UpstreamState>> {
        Arc::new(Mutex::new(UpstreamState {
            tabs: vec![
                ("First".into(), "https://one.example/".into()),
                ("Second".into(), "https://two.example/".into()),
            ],
            ..Default::default()
        }))
    }

    async fn start_upstream() -> (
        Arc<Mutex<UpstreamState>>,
        String,
        tokio::task::JoinHandle<()>,
    ) {
        let state = upstream_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let app = private_mcp_router(
            Upstream(state.clone()),
            ServiceIdentity::new("playwright", "Upstream fixture", "web").unwrap(),
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (state, url, task)
    }

    fn named_fixture_session() -> Session {
        Session {
            id: SESSION.into(),
            label: "Fixture".into(),
            rights: Rights::default(),
            auto_connect: true,
            connection_armed: false,
            tabs: vec![],
        }
    }

    async fn new_unified_store(url: String) -> Store {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool).await.unwrap();
        let config = briareus_playwright::session_policy::Configuration::default();
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
            .bind(serde_json::to_string(&config).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        let store = Store::Sqlite(pool);
        let mut config = store.read().await.unwrap();
        config.external_mcp_url = url;
        config.sessions.push(named_fixture_session());
        store.replace(config).await.unwrap();
        store
    }

    fn unified_telemetry() -> Telemetry {
        Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "briareus-playwright".into(),
            scope: "playwright".into(),
            namespace: "test".into(),
            metric_interval: Duration::from_secs(30),
        })
        .unwrap()
    }

    async fn start_hand(
        browser: Browser,
        sessions: Sessions,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let app = private_mcp_router(
            Hand {
                browser,
                sessions: Some(sessions),
                telemetry: unified_telemetry(),
                user_guidance: None,
            },
            ServiceIdentity::new("playwright", "Playwright", "web").unwrap(),
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, task)
    }

    impl Harness {
        async fn new() -> Self {
            let (upstream, upurl, upstream_task) = start_upstream().await;
            let native = Fixture::new().await;
            let (root, browser) = browser_fixture(&native);
            let store = new_unified_store(upurl).await;
            let sessions = Sessions::new(store);
            let (url, hand_task) = start_hand(browser.clone(), sessions.clone()).await;
            Self {
                _root: root,
                native,
                browser,
                sessions,
                upstream,
                upstream_task,
                hand_task,
                url,
            }
        }
        async fn client(&self) -> RunningService<RoleClient, ()> {
            ().serve(StreamableHttpClientTransport::from_uri(self.url.clone()))
                .await
                .unwrap()
        }
        async fn ready(&self, client: &RunningService<RoleClient, ()>) {
            call(client, "browser_connect", json!({"session_id":SESSION})).await;
            tokio::time::timeout(Duration::from_secs(7), async {
                loop {
                    let status = ok(client, "browser_status", json!({"mode":"external"})).await;
                    assert_eq!(status["mode"], "external");
                    if status["connecting"] == false {
                        assert_eq!(status["browser_ready"], true, "{status}");
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
        }
    }
    impl Drop for Harness {
        fn drop(&mut self) {
            self.upstream_task.abort();
            self.hand_task.abort();
        }
    }
    fn named_route_arguments(name: &str, mut args: Value) -> Value {
        let map = args.as_object_mut().unwrap();
        let external = map.get("mode") == Some(&json!("external"))
            || map
                .get("page_id")
                .and_then(Value::as_str)
                .is_some_and(|id| id.starts_with("ext_"))
            || matches!(name, "browser_connect" | "browser_disconnect");
        if external {
            if map.get("mode") == Some(&json!("external")) {
                map.remove("mode");
            }
            map.insert("session_id".into(), json!(SESSION));
        }
        args
    }

    async fn call(c: &RunningService<RoleClient, ()>, name: &str, args: Value) -> CallToolResult {
        let args = named_route_arguments(name, args);
        c.peer()
            .call_tool(
                CallToolRequestParams::new(name.to_owned())
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap()
    }
    async fn ok(c: &RunningService<RoleClient, ()>, name: &str, args: Value) -> Value {
        let r = call(c, name, args).await;
        assert_ne!(r.is_error, Some(true), "{name}: {r:?}");
        r.structured_content.unwrap()
    }
    async fn error(c: &RunningService<RoleClient, ()>, name: &str, args: Value) -> CallToolResult {
        let r = call(c, name, args.clone()).await;
        if r.is_error != Some(true) {
            eprintln!("Expected error from {name}: args={args:?}, reply={r:?}");
        }
        assert_eq!(r.is_error, Some(true), "{name}: {r:?}");
        r
    }
    fn ref_for(s: &Value, name: &str) -> String {
        s["elements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap()["ref"]
            .as_str()
            .unwrap()
            .to_owned()
    }
    fn action_count(h: &Harness, name: &str) -> usize {
        h.upstream
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(n, _)| n == name)
            .count()
    }

    type Client = RunningService<RoleClient, ()>;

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

    async fn finish_unified(h: &Harness) {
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

    async fn assert_cross_page_references_are_rejected(
        h: &Harness,
        a: &Client,
        id: &str,
        other: &str,
    ) {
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
}
