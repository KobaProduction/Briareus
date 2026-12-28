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
    drop_delete_reply: AtomicBool,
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

#[path = "fixtures/scheduler.rs"]
mod scheduler;

#[path = "fixtures/cdp_lifecycle.rs"]
mod cdp_lifecycle;
use cdp_lifecycle::{assert_supervisor_read_only, fixture_request_count, open_fixture_page};

#[path = "fixtures/page_actions.rs"]
mod page_actions;

#[path = "fixtures/policy_errors.rs"]
mod policy_errors;
use policy_errors::assert_malformed_policy_error;

#[path = "fixtures/operator_http.rs"]
mod operator_http;
use operator_http::release_operator_socket;

#[path = "fixtures/operator_security.rs"]
mod operator_security;
use operator_security::{assert_no_supervisor_restarts, operator_until};

#[path = "fixtures/operator_selection.rs"]
mod operator_selection;
use operator_selection::{assert_restored_locked_page, open_two_fixture_pages};

#[path = "fixtures/tab_closure.rs"]
mod tab_closure;

#[path = "fixtures/attachments.rs"]
mod attachments;
use attachments::{
    check_deleted_cookie, check_site_command, live_operator_socket, require_stale_navigation_error,
};

#[path = "fixtures/renderer.rs"]
mod renderer;
use renderer::assert_managed_policy_denied;

#[path = "fixtures/unified.rs"]
mod unified;

#[path = "fixtures/target_peer.rs"]
mod target_peer;

#[path = "fixtures/page_peer.rs"]
mod page_peer;

#[path = "fixtures/peer_dispatch.rs"]
mod peer_dispatch;
