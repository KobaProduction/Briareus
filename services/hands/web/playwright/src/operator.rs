//! Existing private Browser Operator and raw CDP WebSocket surface.
//! Authentication remains the Control Panel service-token boundary;
//! the public Gateway and panel retain end-user identity enforcement.
use crate::{
    browser::{Browser, BrowserError},
    cdp::Cdp,
    page::PageError,
    tabs::TabError,
};
use axum::{
    Router,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::HeaderMap,
    response::{IntoResponse, Response},
    routing::get,
};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message as CdpMessage, protocol::WebSocketConfig},
};
use tokio_util::sync::CancellationToken;

const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const MAX_COMMAND: usize = 1024 * 1024;
const SOCKET_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct SocketState {
    browser: Browser,
    token: Arc<str>,
}
pub fn router(browser: Browser, token: String) -> Router {
    Router::new()
        .route("/operator/ws", get(operator_upgrade))
        .route("/cdp/page/{target_id}", get(cdp_upgrade))
        .with_state(SocketState {
            browser,
            token: token.into(),
        })
}
fn authorized(headers: &HeaderMap, token: &str) -> bool {
    let Some(value) = headers.get("authorization").and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some((scheme, supplied)) = value.split_once(' ') else {
        return false;
    };
    !token.is_empty()
        && scheme.eq_ignore_ascii_case("bearer")
        && bool::from(supplied.trim().as_bytes().ct_eq(token.as_bytes()))
}
async fn close_with(mut socket: WebSocket, code: u16) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: "".into(),
        })))
        .await;
}
async fn operator_upgrade(
    State(state): State<SocketState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !authorized(&headers, &state.token) {
        return upgrade.on_upgrade(|s| close_with(s, 4401)).into_response();
    }
    upgrade
        .max_message_size(MAX_COMMAND)
        .max_frame_size(MAX_COMMAND)
        .on_upgrade(move |s| operator_session(s, state.browser))
        .into_response()
}
async fn cdp_upgrade(
    State(state): State<SocketState>,
    Path(target): Path<String>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !authorized(&headers, &state.token) {
        return upgrade.on_upgrade(|s| close_with(s, 4401)).into_response();
    }
    if state
        .browser
        .lifecycle()
        .endpoint()
        .page_ws(&target)
        .is_err()
    {
        return upgrade.on_upgrade(|s| close_with(s, 4400)).into_response();
    }
    upgrade
        .max_message_size(MAX_MESSAGE)
        .max_frame_size(MAX_MESSAGE)
        .on_upgrade(move |s| cdp_relay(s, state.browser, target))
        .into_response()
}
type RelaySocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_relay(browser: &Browser, target: &str) -> Result<RelaySocket, u16> {
    let url = browser
        .lifecycle()
        .endpoint()
        .page_ws(target)
        .map_err(|_| 4400_u16)?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
        .max_write_buffer_size(MAX_MESSAGE);
    let response = tokio::time::timeout(
        SOCKET_TIMEOUT,
        connect_async_with_config(url.as_str(), Some(config), true),
    )
    .await;
    response
        .map_err(|_| 1011_u16)?
        .map(|(socket, _)| socket)
        .map_err(|_| 1011_u16)
}

async fn forward_operator(socket: &mut RelaySocket, message: Message) -> bool {
    let message = match message {
        Message::Text(text) => CdpMessage::Text(text.to_string().into()),
        Message::Binary(data) => CdpMessage::Binary(data),
        Message::Ping(data) => CdpMessage::Ping(data),
        Message::Pong(data) => CdpMessage::Pong(data),
        Message::Close(_) => return false,
    };
    matches!(
        tokio::time::timeout(SOCKET_TIMEOUT, socket.send(message)).await,
        Ok(Ok(()))
    )
}

async fn forward_chromium(socket: &mut WebSocket, message: CdpMessage) -> bool {
    let message = match message {
        CdpMessage::Text(text) => Message::Text(text.to_string().into()),
        CdpMessage::Binary(data) => Message::Binary(data),
        CdpMessage::Ping(data) => Message::Ping(data),
        CdpMessage::Pong(data) => Message::Pong(data),
        CdpMessage::Close(_) => return false,
        _ => return true,
    };
    matches!(
        tokio::time::timeout(SOCKET_TIMEOUT, socket.send(message)).await,
        Ok(Ok(()))
    )
}

async fn relay_messages(mut browser_socket: WebSocket, mut upstream: RelaySocket) {
    loop {
        tokio::select! {
            from_operator = browser_socket.next() => {
                let Some(Ok(message)) = from_operator else { break; };
                if !forward_operator(&mut upstream, message).await { break; }
            }
            from_chromium = upstream.next() => {
                let Some(Ok(message)) = from_chromium else { break; };
                if !forward_chromium(&mut browser_socket, message).await { break; }
            }
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), upstream.close(None)).await;
}

async fn cdp_relay(socket: WebSocket, browser: Browser, target: String) {
    if browser.ensure().await.is_err() {
        close_with(socket, 4409).await;
        return;
    }
    let Ok(_lease) = browser.tabs().acquire(&target) else {
        close_with(socket, 4404).await;
        return;
    };
    let upstream = match connect_relay(&browser, &target).await {
        Ok(upstream) => upstream,
        Err(code) => {
            close_with(socket, code).await;
            return;
        }
    };
    relay_messages(socket, upstream).await;
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Command {
    RefreshState {
        #[serde(default)]
        request_id: String,
    },
    Back,
    Reload,
    CleanApp,
    CloseAllPages,
    CleanBrowser,
    ReopenClosedPage {
        #[serde(default)]
        request_id: String,
    },
    Release,
    SelectPage {
        #[serde(default)]
        page_id: String,
        #[serde(default)]
        request_id: String,
    },
    Navigate {
        #[serde(default)]
        page_id: String,
        #[serde(default)]
        url: String,
        #[serde(default)]
        request_id: String,
    },
    NewPage {
        #[serde(default)]
        url: String,
    },
    ClosePage {
        #[serde(default)]
        page_id: String,
    },
    SetLabel {
        #[serde(default)]
        page_id: String,
        #[serde(default)]
        label: String,
    },
    SetPageAgentAccess {
        #[serde(default)]
        page_id: String,
        allowed: bool,
    },
    SetAgentAccess {
        allowed: bool,
    },
    SetDeveloperAccess {
        allowed: bool,
    },
    Mouse(MouseInput),
    Key {
        #[serde(default)]
        page_id: String,
        #[serde(default)]
        key: String,
    },
    Text {
        #[serde(default)]
        page_id: String,
        #[serde(default)]
        text: String,
    },
    ConnectionInfo {
        page_id: String,
        request_id: String,
        url: String,
    },
    SiteCookies {
        request_id: String,
        #[serde(flatten)]
        site: crate::browser::SiteRequest,
    },
    ClipboardRead {
        #[serde(default)]
        page_id: String,
        request_id: String,
    },
    #[serde(other)]
    Unknown,
}
fn none() -> String {
    "none".into()
}
impl Command {
    fn request_id(&self) -> &str {
        match self {
            Self::RefreshState { request_id }
            | Self::Navigate { request_id, .. }
            | Self::SelectPage { request_id, .. }
            | Self::ReopenClosedPage { request_id }
            | Self::SiteCookies { request_id, .. }
            | Self::ClipboardRead { request_id, .. }
            | Self::ConnectionInfo { request_id, .. } => request_id,
            _ => "",
        }
    }
}
struct Owner {
    browser: Browser,
    token: String,
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.browser.operator_release(&self.token);
    }
}
struct Stream {
    id: String,
    page: String,
    viewport_revision: u64,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}
impl Stream {
    async fn stop(mut self) {
        self.stop.cancel();
        if tokio::time::timeout(Duration::from_secs(2), &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
            let _ = self.task.await;
        }
    }
}
type Outbox = mpsc::Sender<Value>;
const FIRST_FRAME_GRACE: Duration = Duration::from_millis(200);
const FRAME_DEADLINE: Duration = Duration::from_secs(3);

async fn send(outbox: &Outbox, value: Value) -> bool {
    matches!(
        tokio::time::timeout(SOCKET_TIMEOUT, outbox.send(value)).await,
        Ok(Ok(()))
    )
}

#[derive(Default)]
struct WriterSelection {
    page: String,
    revision: Option<u64>,
    stream_id: String,
}

impl WriterSelection {
    fn observe_control(&mut self, value: &Value) {
        if value["type"] == "state" {
            self.page = value["selected_page_id"].as_str().unwrap_or("").to_owned();
            self.revision = value["viewport_revision"].as_u64();
            self.stream_id = value["stream_id"].as_str().unwrap_or("").to_owned();
        }
        if value["type"] == "state_unavailable" {
            self.page.clear();
            self.stream_id.clear();
            self.revision = None;
        }
    }

    fn control_allowed(&mut self, value: &Value) -> bool {
        self.observe_control(value);
        if value["type"] == "stream_unavailable" {
            return value["stream_id"] == self.stream_id && value["page_id"] == self.page;
        }
        if value["type"] == "error" {
            return value["page_id"]
                .as_str()
                .is_none_or(|page| page == self.page);
        }
        true
    }

    fn accepts_frame(&self, value: &Value) -> bool {
        value["page_id"] == self.page
            && value["stream_id"] == self.stream_id
            && value["viewport_revision"].as_u64() == self.revision
    }

    async fn next(
        &mut self,
        controls: &mut mpsc::Receiver<Value>,
        frames: &mut watch::Receiver<Option<Value>>,
        cancel: &CancellationToken,
    ) -> Option<Value> {
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return None,
                control = controls.recv() => {
                    let value = control?;
                    if self.control_allowed(&value) { return Some(value); }
                }
                // Do not consume a frame until state selects its generation.
                changed = frames.changed(), if !self.stream_id.is_empty() => {
                    if changed.is_err() { return None; }
                    let value = frames.borrow_and_update().clone();
                    if let Some(value) = value && self.accepts_frame(&value) {
                        return Some(value);
                    }
                }
            }
        }
    }
}

/// Control replies remain ordered and reliable; frames are latest-only.
/// The writer is independent of command execution (including navigation).
async fn write_socket(
    mut socket: futures_util::stream::SplitSink<WebSocket, Message>,
    mut controls: mpsc::Receiver<Value>,
    mut frames: watch::Receiver<Option<Value>>,
    cancel: CancellationToken,
) {
    let mut selection = WriterSelection::default();
    while let Some(value) = selection.next(&mut controls, &mut frames, &cancel).await {
        let response = socket.send(Message::Text(value.to_string().into()));
        if !matches!(
            tokio::time::timeout(SOCKET_TIMEOUT, response).await,
            Ok(Ok(()))
        ) {
            break;
        }
    }
    cancel.cancel();
}

#[derive(Clone)]
struct ScreencastContext {
    browser: Browser,
    page_id: String,
    revision: u64,
    stream_id: String,
    cancel: CancellationToken,
    frames: watch::Sender<Option<Value>>,
    controls: Outbox,
}

fn frame_url(context: &ScreencastContext) -> std::result::Result<String, BrowserError> {
    Ok(context
        .browser
        .tabs()
        .summary(
            &context.page_id,
            &context.browser.policy().snapshot()?,
            true,
        )
        .ok()
        .and_then(|value| value["url"].as_str().map(str::to_owned))
        .unwrap_or_default())
}

fn frame_message(context: &ScreencastContext, data: &str, metadata: Value, url: &str) -> Value {
    json!({"type":"frame","page_id":context.page_id,
        "viewport_revision":context.revision,"stream_id":context.stream_id,
        "data":data,"metadata":metadata,"url":url})
}

fn publish_frame(
    context: &ScreencastContext,
    data: &str,
    metadata: Value,
) -> std::result::Result<(), BrowserError> {
    if data.is_empty() || data.len() > MAX_MESSAGE {
        return Err(PageError::Protocol.into());
    }
    let size = metadata["deviceWidth"]
        .as_f64()
        .zip(metadata["deviceHeight"].as_f64());
    if !context
        .browser
        .tabs()
        .observe_frame(&context.page_id, context.revision, size)
    {
        return Ok(());
    }
    let url = frame_url(context)?;
    context
        .frames
        .send_replace(Some(frame_message(context, data, metadata, &url)));
    Ok(())
}

fn viewport_dimension(viewport: &Value, name: &str) -> std::result::Result<f64, BrowserError> {
    viewport[name]
        .as_f64()
        .filter(|value| value.is_finite() && *value > 0. && *value <= 32768.)
        .ok_or_else(|| PageError::Protocol.into())
}

async fn initial_frame(client: &Cdp) -> std::result::Result<(String, Value), BrowserError> {
    let metrics = client
        .call("Page.getLayoutMetrics", json!({}), FRAME_DEADLINE)
        .await?;
    let viewport = &metrics["cssVisualViewport"];
    let width = viewport_dimension(viewport, "clientWidth")?;
    let height = viewport_dimension(viewport, "clientHeight")?;
    let shot = client
        .call(
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":72,
            "fromSurface":true,"captureBeyondViewport":false}),
            FRAME_DEADLINE,
        )
        .await?;
    Ok((
        shot["data"].as_str().ok_or(PageError::Protocol)?.to_owned(),
        json!({"deviceWidth":width,"deviceHeight":height}),
    ))
}

fn screencast_parameters() -> Value {
    json!({"format":"jpeg","quality":72,
        "maxWidth":crate::launch::VIEWPORT_WIDTH,
        "maxHeight":crate::launch::VIEWPORT_HEIGHT,"everyNthFrame":1})
}

async fn delayed_initial_frame(client: &Cdp) -> std::result::Result<(String, Value), BrowserError> {
    tokio::time::sleep(FIRST_FRAME_GRACE).await;
    initial_frame(client).await
}

async fn enable_frame_focus(client: &Cdp) -> std::result::Result<(), BrowserError> {
    client
        .call(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled":true}),
            FRAME_DEADLINE,
        )
        .await?;
    Ok(())
}

async fn drive_stream(
    client: &Cdp,
    context: &ScreencastContext,
) -> std::result::Result<(), BrowserError> {
    // CDP may publish the first frame before the start command completes.
    // Subscribe before issuing the command; a late subscriber loses that frame.
    let events = client.frame_events();
    start_screencast(client).await?;
    stream_events(client, context, events).await
}

async fn start_screencast(client: &Cdp) -> std::result::Result<(), BrowserError> {
    client
        .call("Page.enable", json!({}), FRAME_DEADLINE)
        .await?;
    // Focus emulation belongs to the dedicated page socket, never the global CDP session.
    enable_frame_focus(client).await?;
    client
        .call(
            "Page.startScreencast",
            screencast_parameters(),
            FRAME_DEADLINE,
        )
        .await?;
    Ok(())
}

async fn acknowledge_frame(
    client: &Cdp,
    context: &ScreencastContext,
    event: crate::cdp::Event,
) -> std::result::Result<bool, BrowserError> {
    if event.method != "Page.screencastFrame" {
        return Ok(false);
    }
    let params = &*event.params;
    let id = params["sessionId"].as_u64().ok_or(PageError::Protocol)?;
    client
        .call(
            "Page.screencastFrameAck",
            json!({"sessionId":id}),
            FRAME_DEADLINE,
        )
        .await?;
    publish_frame(
        context,
        params["data"].as_str().ok_or(PageError::Protocol)?,
        params["metadata"].clone(),
    )?;
    Ok(true)
}

// A live CDP frame outranks a bounded initial viewport capture.
async fn stream_events(
    client: &Cdp,
    context: &ScreencastContext,
    mut events: tokio::sync::broadcast::Receiver<crate::cdp::Event>,
) -> std::result::Result<(), BrowserError> {
    let mut first = Some(Box::pin(delayed_initial_frame(client)));
    loop {
        tokio::select! {
            biased;
            _ = client.closed() => return Err(crate::cdp::CdpError::Disconnected.into()),
            event = events.recv() => {
                let event = event.map_err(|_| PageError::EventLoss)?;
                if acknowledge_frame(client, context, event).await? { first = None; }
            }
            result = async { first.as_mut().expect("guarded fallback").await },
                if first.is_some() => {
                let (data, metadata) = result?;
                publish_frame(context, &data, metadata)?;
                first = None;
            }
        }
    }
}

async fn run_screencast(context: &ScreencastContext) -> std::result::Result<(), BrowserError> {
    let _activity = context.browser.tabs().acquire(&context.page_id)?;
    let client = tokio::select! {
        _ = context.cancel.cancelled() => return Ok(()),
        result = Cdp::connect_page(context.browser.lifecycle().endpoint(),
            &context.page_id, FRAME_DEADLINE) => result?,
    };
    let result = tokio::select! {
        _ = context.cancel.cancelled() => Ok(()),
        result = drive_stream(&client, context) => result,
    };
    let _ = tokio::time::timeout(
        Duration::from_millis(500),
        client.call("Page.stopScreencast", json!({}), FRAME_DEADLINE),
    )
    .await;
    client.close().await;
    result
}

async fn screencast(context: ScreencastContext) {
    let result = run_screencast(&context).await;
    if let Err(error) = result
        && !context.cancel.is_cancelled()
        && !context
            .browser
            .tabs()
            .is_closing_or_missing(&context.page_id)
    {
        eprintln!("selected tab screencast interrupted: {error}");
        let _ = send(
            &context.controls,
            json!({"type":"stream_unavailable",
            "page_id":context.page_id,"stream_id":context.stream_id}),
        )
        .await;
    }
}
struct StreamSelection {
    page: String,
    revision: u64,
    id: String,
}

impl OperatorSession {
    async fn inventory_unavailable(
        &mut self,
        error: BrowserError,
        request_id: &str,
    ) -> std::result::Result<bool, BrowserError> {
        eprintln!("operator inventory temporarily unavailable: {error}");
        if !send(
            &self.controls,
            json!({"type":"state_unavailable",
            "request_id":request_id}),
        )
        .await
        {
            return Ok(false);
        }
        self.stop_stream().await;
        // A later read-only refresh may recover without replaying the command.
        Ok(true)
    }

    fn stream_changed(&self, page: &str, revision: u64) -> bool {
        self.stream.as_ref().is_some_and(|stream| {
            stream.page != page || stream.viewport_revision != revision || stream.task.is_finished()
        })
    }

    fn screencast_context(
        &self,
        selection: &StreamSelection,
        cancel: CancellationToken,
    ) -> ScreencastContext {
        ScreencastContext {
            browser: self.owner.browser.clone(),
            page_id: selection.page.clone(),
            revision: selection.revision,
            stream_id: selection.id.clone(),
            cancel,
            frames: self.frames.clone(),
            controls: self.controls.clone(),
        }
    }

    fn next_stream_id(&self, selected: &str) -> String {
        if selected.is_empty() {
            return String::new();
        }
        self.stream.as_ref().map_or_else(
            || uuid::Uuid::new_v4().simple().to_string(),
            |current| current.id.clone(),
        )
    }

    async fn prepare_state(
        &mut self,
        state: &mut Value,
        request_id: &str,
    ) -> std::result::Result<StreamSelection, BrowserError> {
        let page = state["selected_page_id"]
            .as_str()
            .ok_or(BrowserError::Protocol)?
            .to_owned();
        let revision = state["viewport_revision"]
            .as_u64()
            .ok_or(BrowserError::Protocol)?;
        if self.stream_changed(&page, revision) {
            self.stop_stream().await;
        }
        let id = self.next_stream_id(&page);
        state["stream_id"] = json!(id);
        state["type"] = json!("state");
        if !request_id.is_empty() {
            state["request_id"] = json!(request_id);
        }
        Ok(StreamSelection { page, revision, id })
    }

    fn start_stream(&mut self, selection: StreamSelection) {
        if self.stream.is_some() || selection.page.is_empty() {
            return;
        }
        let stop = self.cancel.child_token();
        let context = self.screencast_context(&selection, stop.clone());
        let task = tokio::spawn(screencast(context));
        self.stream = Some(Stream {
            id: selection.id,
            page: selection.page,
            viewport_revision: selection.revision,
            stop,
            task,
        });
    }

    async fn refresh_state(&mut self, request_id: &str) -> std::result::Result<bool, BrowserError> {
        let mut state = match self.owner.browser.operator_state(&self.owner.token).await {
            Ok(state) => state,
            Err(error) => return self.inventory_unavailable(error, request_id).await,
        };
        let selection = self.prepare_state(&mut state, request_id).await?;
        if !send(&self.controls, state).await {
            return Ok(false);
        }
        // State is queued before the first frame from this selected target.
        self.start_stream(selection);
        Ok(true)
    }
}

fn input_target(owner: &Owner, requested: &str) -> std::result::Result<String, BrowserError> {
    let id = owner.browser.tabs().selected(&owner.token)?;
    if id.is_empty() || (!requested.is_empty() && requested != id) {
        return Err(TabError::Operator.into());
    }
    Ok(id)
}
#[derive(Debug, Deserialize)]
struct MouseInput {
    #[serde(default)]
    page_id: String,
    #[serde(default)]
    event: String,
    #[serde(default)]
    x: f64,
    #[serde(default)]
    y: f64,
    #[serde(default = "none")]
    button: String,
    #[serde(default)]
    click_count: i32,
    #[serde(default)]
    buttons: u32,
    #[serde(default)]
    delta_x: f64,
    #[serde(default)]
    delta_y: f64,
}

impl MouseInput {
    fn validate(&self) -> std::result::Result<(), BrowserError> {
        if !matches!(
            self.event.as_str(),
            "mouseMoved" | "mouseWheel" | "mousePressed" | "mouseReleased"
        ) || self.buttons > 31
            || ![self.x, self.y, self.delta_x, self.delta_y]
                .iter()
                .all(|n| n.is_finite())
        {
            return Err(PageError::Input.into());
        }
        Ok(())
    }

    fn selected_button(&self) -> &str {
        if !matches!(self.event.as_str(), "mousePressed" | "mouseReleased") {
            return "none";
        }
        match self.button.as_str() {
            "left" | "right" | "middle" => self.button.as_str(),
            _ => "left",
        }
    }

    fn button_mask(&self) -> u32 {
        if self.event != "mousePressed" || self.buttons != 0 {
            return self.buttons;
        }
        match self.selected_button() {
            "right" => 2,
            "middle" => 4,
            _ => 1,
        }
    }

    fn payload(&self) -> std::result::Result<Value, BrowserError> {
        self.validate()?;
        let pressed = matches!(self.event.as_str(), "mousePressed" | "mouseReleased");
        let mut payload = json!({"type":self.event,"x":self.x,"y":self.y,
            "button":self.selected_button(),"buttons":self.button_mask(),
            "clickCount":if pressed {self.click_count.max(1)} else {0}});
        if self.event == "mouseWheel" {
            payload["deltaX"] = json!(self.delta_x);
            payload["deltaY"] = json!(self.delta_y);
        }
        Ok(payload)
    }
}

async fn mouse_command(
    owner: &Owner,
    page_id: &str,
    event: &MouseInput,
) -> std::result::Result<(), BrowserError> {
    let id = input_target(owner, page_id)?;
    let payload = event.payload()?;
    let (_activity, page) = owner.browser.operator_input_session(&id).await?;
    page.call("Input.dispatchMouseEvent", payload).await?;
    Ok(())
}

async fn key_input(
    owner: &Owner,
    page_id: &str,
    key: &str,
) -> std::result::Result<(), BrowserError> {
    let id = input_target(owner, page_id)?;
    let (_activity, page) = owner.browser.operator_input_session(&id).await?;
    page.key(key).await?;
    Ok(())
}

async fn text_input(
    owner: &Owner,
    page_id: &str,
    text: &str,
) -> std::result::Result<(), BrowserError> {
    if text.chars().count() > 100_000 {
        return Err(PageError::Input.into());
    }
    let id = input_target(owner, page_id)?;
    let (_activity, page) = owner.browser.operator_input_session(&id).await?;
    page.call("Input.insertText", json!({"text":text})).await?;
    Ok(())
}

async fn input_command(owner: &Owner, command: &Command) -> std::result::Result<(), BrowserError> {
    match command {
        Command::Mouse(input) => {
            mouse_command(owner, &input.page_id, input).await?;
        }
        Command::Key { page_id, key } => key_input(owner, page_id, key).await?,
        Command::Text { page_id, text } => text_input(owner, page_id, text).await?,
        _ => unreachable!("input command selected by dispatcher"),
    }
    Ok(())
}

async fn navigate_selected(
    owner: &Owner,
    controls: &Outbox,
    page_id: &str,
    url: &str,
    request_id: &str,
) -> std::result::Result<(), BrowserError> {
    let id = input_target(owner, page_id)?;
    let result = owner
        .browser
        .operator_open(&owner.token, url, Some(&id))
        .await?;
    if !request_id.is_empty() {
        let _ = send(
            controls,
            json!({"type":"navigation_complete",
            "request_id":request_id,"page_id":id,"url":result["url"]}),
        )
        .await;
    }
    Ok(())
}

async fn close_operator_page(
    owner: &Owner,
    page_id: &str,
) -> std::result::Result<(), BrowserError> {
    let id = if page_id.is_empty() {
        input_target(owner, "")?
    } else {
        page_id.to_owned()
    };
    owner.browser.operator_close(&owner.token, &id).await?;
    Ok(())
}

async fn operator_navigation(
    owner: &Owner,
    command: &Command,
    controls: &Outbox,
) -> std::result::Result<(), BrowserError> {
    match command {
        Command::SelectPage { page_id, .. } => {
            owner.browser.operator_select(&owner.token, page_id).await?
        }
        Command::NewPage { url } => {
            owner.browser.operator_open(&owner.token, url, None).await?;
        }
        Command::Navigate {
            page_id,
            url,
            request_id,
        } => navigate_selected(owner, controls, page_id, url, request_id).await?,
        Command::ClosePage { page_id } => close_operator_page(owner, page_id).await?,
        _ => unreachable!("navigation command selected by dispatcher"),
    }
    Ok(())
}

async fn browser_history(
    owner: &Owner,
    command: &Command,
) -> std::result::Result<(), BrowserError> {
    let id = input_target(owner, "")?;
    let (_activity, mut page) = owner.browser.operator_input_session(&id).await?;
    if matches!(command, Command::Back) {
        page.back().await?;
    } else {
        page.reload().await?;
    }
    Ok(())
}

async fn page_management(
    owner: &Owner,
    command: &Command,
) -> std::result::Result<(), BrowserError> {
    match command {
        Command::Back | Command::Reload => browser_history(owner, command).await?,
        Command::CleanApp => {
            owner
                .browser
                .operator_clean_app(&owner.token, &input_target(owner, "")?)
                .await?
        }
        Command::CloseAllPages => {
            owner.browser.close_all(true).await?;
        }
        Command::ReopenClosedPage { .. } => {
            owner.browser.operator_reopen(&owner.token).await?;
        }
        _ => unreachable!("page management command selected by dispatcher"),
    }
    Ok(())
}

async fn change_agent_access(
    owner: &Owner,
    page_id: Option<&str>,
    allowed: bool,
) -> std::result::Result<(), BrowserError> {
    owner
        .browser
        .operator_access(&owner.token, page_id, allowed)
        .await
}

async fn access_settings(
    owner: &Owner,
    command: &Command,
) -> std::result::Result<(), BrowserError> {
    match command {
        Command::SetPageAgentAccess { page_id, allowed } => {
            change_agent_access(owner, Some(page_id), *allowed).await?
        }
        Command::SetAgentAccess { allowed } => change_agent_access(owner, None, *allowed).await?,
        Command::SetDeveloperAccess { allowed } => {
            owner
                .browser
                .operator_developer(&owner.token, *allowed)
                .await?
        }
        _ => unreachable!("access settings selected by dispatcher"),
    }
    Ok(())
}

async fn operator_settings(
    owner: &Owner,
    command: &Command,
) -> std::result::Result<(), BrowserError> {
    match command {
        Command::RefreshState { .. } => {}
        Command::SetLabel { page_id, label } => {
            owner.browser.set_label(page_id, label, true).await?;
        }
        Command::CleanBrowser => owner.browser.operator_clean_browser(&owner.token).await?,
        _ => access_settings(owner, command).await?,
    }
    Ok(())
}

async fn operator_read(
    owner: &Owner,
    command: &Command,
    controls: &Outbox,
) -> std::result::Result<(), BrowserError> {
    match command {
        Command::ConnectionInfo {
            page_id,
            request_id,
            url,
        } => connection_info(owner, controls, page_id, request_id, url).await?,
        Command::ClipboardRead {
            page_id,
            request_id,
        } => clipboard_read(owner, controls, page_id, request_id).await?,
        _ => unreachable!("read command selected by dispatcher"),
    }
    Ok(())
}

async fn connection_info(
    owner: &Owner,
    controls: &Outbox,
    page_id: &str,
    request_id: &str,
    url: &str,
) -> std::result::Result<(), BrowserError> {
    if page_id.is_empty() || request_id.is_empty() || url.len() > 8192 {
        return Err(PageError::Input.into());
    }
    let id = input_target(owner, page_id)?;
    let _activity = owner.browser.tabs().acquire(&id)?;
    let info = crate::security::inspect(owner.browser.lifecycle().endpoint(), &id, url).await;
    let _ = send(
        controls,
        json!({"type":"connection_info",
        "request_id":request_id,"page_id":id,"info":info}),
    )
    .await;
    Ok(())
}

async fn clipboard_read(
    owner: &Owner,
    controls: &Outbox,
    page_id: &str,
    request_id: &str,
) -> std::result::Result<(), BrowserError> {
    if request_id.is_empty() {
        return Err(PageError::Input.into());
    }
    let id = input_target(owner, page_id)?;
    let (_activity, page) = owner.browser.operator_input_session(&id).await?;
    let text = page.selection().await?;
    let _ = send(
        controls,
        json!({"type":"clipboard",
        "request_id":request_id,"page_id":id,"text":text}),
    )
    .await;
    Ok(())
}

#[derive(Clone, Copy)]
enum OperatorAction {
    Cookies,
    Input,
    Read,
    Navigation,
    Page,
    Settings,
    Ignore,
}

impl Command {
    fn action(&self) -> OperatorAction {
        match self {
            Self::Mouse(_) | Self::Key { .. } | Self::Text { .. } => OperatorAction::Input,
            Self::SiteCookies { .. } => OperatorAction::Cookies,
            Self::ConnectionInfo { .. } | Self::ClipboardRead { .. } => OperatorAction::Read,
            Self::SelectPage { .. }
            | Self::NewPage { .. }
            | Self::Navigate { .. }
            | Self::ClosePage { .. } => OperatorAction::Navigation,
            Self::Back
            | Self::Reload
            | Self::CleanApp
            | Self::CloseAllPages
            | Self::ReopenClosedPage { .. } => OperatorAction::Page,
            Self::Unknown | Self::Release => OperatorAction::Ignore,
            _ => OperatorAction::Settings,
        }
    }
}

async fn operator_cookies(
    owner: &Owner,
    command: &Command,
    controls: &Outbox,
) -> std::result::Result<(), BrowserError> {
    let Command::SiteCookies { request_id, site } = command else {
        unreachable!()
    };
    let rows = owner.browser.site_cookies(&owner.token, site).await?;
    let _ = send(
        controls,
        json!({"type":"site_cookies","request_id":request_id,"rows":rows}),
    )
    .await;
    Ok(())
}

async fn dispatch_operator_action(
    owner: &Owner,
    command: &Command,
    controls: &Outbox,
) -> std::result::Result<bool, BrowserError> {
    let action = command.action();
    match action {
        OperatorAction::Input => input_command(owner, command).await?,
        OperatorAction::Cookies => operator_cookies(owner, command, controls).await?,
        OperatorAction::Read => operator_read(owner, command, controls).await?,
        OperatorAction::Navigation => operator_navigation(owner, command, controls).await?,
        OperatorAction::Page => page_management(owner, command).await?,
        OperatorAction::Settings => operator_settings(owner, command).await?,
        OperatorAction::Ignore => {}
    }
    Ok(matches!(
        action,
        OperatorAction::Navigation | OperatorAction::Page | OperatorAction::Settings
    ))
}

async fn command(
    owner: &Owner,
    command: Command,
    controls: &Outbox,
) -> std::result::Result<(bool, String), BrowserError> {
    let request_id = command.request_id().to_owned();
    if request_id.len() > 128 {
        return Err(PageError::Input.into());
    }
    let changed = dispatch_operator_action(owner, &command, controls).await?;
    Ok((changed, request_id))
}

#[derive(Clone)]
struct CommandMeta {
    request_id: String,
    input: bool,
    selecting: bool,
    stops_stream: bool,
}

impl CommandMeta {
    fn new(command: &Command, stream: Option<&Stream>) -> Self {
        let stops_selected = matches!(command, Command::ClosePage { page_id }
            if stream.is_some_and(|active| page_id.is_empty() || page_id == &active.page));
        Self {
            request_id: command.request_id().to_owned(),
            input: matches!(
                command,
                Command::Mouse(_) | Command::Key { .. } | Command::Text { .. }
            ),
            selecting: matches!(command, Command::SelectPage { .. }),
            stops_stream: stops_selected
                || matches!(command, Command::CleanBrowser | Command::CloseAllPages),
        }
    }

    fn recoverable_selection(&self, error: &BrowserError) -> bool {
        self.selecting
            && matches!(
                error,
                BrowserError::Lifecycle(_) | BrowserError::Cdp(_) | BrowserError::Control(_)
            )
    }
}

fn command_error(meta: &CommandMeta, error: &BrowserError) -> Value {
    let mut reply = json!({"type":"error","message":error.to_string()});
    if !meta.request_id.is_empty() && meta.request_id.len() <= 128 {
        reply["request_id"] = json!(meta.request_id);
    }
    if meta.input && matches!(error, BrowserError::Page(PageError::Input)) {
        reply["code"] = json!("browser_input_rejected");
    }
    if let BrowserError::Tab(TabError::Limit(limit)) = error {
        reply["code"] = json!("browser_tab_limit");
        reply["max_tabs"] = json!(limit);
    }
    reply
}

struct OperatorSession {
    owner: Owner,
    controls: Outbox,
    frames: watch::Sender<Option<Value>>,
    cancel: CancellationToken,
    stream: Option<Stream>,
}

impl OperatorSession {
    fn new(
        owner: Owner,
        controls: Outbox,
        frames: watch::Sender<Option<Value>>,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            owner,
            controls,
            frames,
            cancel,
            stream: None,
        }
    }

    async fn refresh(&mut self, request_id: &str) -> bool {
        self.refresh_state(request_id).await.unwrap_or(false)
    }

    async fn stop_stream(&mut self) {
        if let Some(old) = self.stream.take() {
            old.stop().await;
        }
        self.frames.send_replace(None);
    }

    async fn command_error(&mut self, meta: CommandMeta, error: BrowserError) -> bool {
        if meta.recoverable_selection(&error) {
            eprintln!("tab selection awaiting browser recovery: {error}");
            if !send(
                &self.controls,
                json!({"type":"state_unavailable",
                "request_id":meta.request_id}),
            )
            .await
            {
                return false;
            }
            self.stop_stream().await;
            return true;
        }
        if !send(&self.controls, command_error(&meta, &error)).await {
            return false;
        }
        !meta.stops_stream || self.refresh("").await
    }

    async fn execute(&mut self, command_value: Command) -> bool {
        if matches!(command_value, Command::Release) {
            return false;
        }
        let meta = CommandMeta::new(&command_value, self.stream.as_ref());
        if meta.stops_stream {
            self.stop_stream().await;
        }
        // Keep mutations serialized; frame delivery uses its own writer.
        match command(&self.owner, command_value, &self.controls).await {
            Ok((true, request_id)) => self.refresh(&request_id).await,
            Ok((false, _)) => true,
            Err(error) => self.command_error(meta, error).await,
        }
    }

    async fn receive(&mut self, message: Message) -> bool {
        let Message::Text(text) = message else {
            return !matches!(message, Message::Close(_));
        };
        match serde_json::from_str::<Command>(&text) {
            Ok(command) => self.execute(command).await,
            Err(_) => {
                send(
                    &self.controls,
                    json!({"type":"error",
                "message":"invalid browser operator command"}),
                )
                .await
            }
        }
    }

    async fn run(&mut self, mut reader: futures_util::stream::SplitStream<WebSocket>) {
        if !self.refresh("").await {
            return;
        }
        loop {
            let incoming = tokio::select! {
                _ = self.cancel.cancelled() => break,
                result = reader.next() => result,
            };
            let Some(Ok(message)) = incoming else {
                break;
            };
            if !self.receive(message).await {
                break;
            }
        }
    }

    async fn shutdown(mut self) {
        self.cancel.cancel();
        if let Some(stream) = self.stream.take() {
            stream.stop().await;
        }
        drop(self.controls);
    }
}

async fn acquire_operator(
    mut socket: WebSocket,
    browser: Browser,
) -> Result<(WebSocket, Owner), ()> {
    match browser.operator_acquire().await {
        Ok(token) => Ok((socket, Owner { browser, token })),
        Err(error) => {
            eprintln!("operator acquisition temporarily unavailable: {error}");
            let _ = socket
                .send(Message::Text(
                    json!({"type":"state_unavailable"}).to_string().into(),
                ))
                .await;
            close_with(socket, 4409).await;
            Err(())
        }
    }
}

async fn operator_session(socket: WebSocket, browser: Browser) {
    let Ok((socket, owner)) = acquire_operator(socket, browser).await else {
        return;
    };
    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let (writer, reader) = socket.split();
    let (controls, control_rx) = mpsc::channel(32);
    let (frames, received) = watch::channel(None);
    let writer_task = tokio::spawn(write_socket(writer, control_rx, received, cancel.clone()));
    let mut session = OperatorSession::new(owner, controls, frames, cancel);
    session.run(reader).await;
    session.shutdown().await;
    let _ = writer_task.await;
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn token_and_commands() {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer fixture-token".parse().unwrap());
        assert!(authorized(&headers, "fixture-token"));
        assert!(!authorized(&headers, "different"));
        assert!(!authorized(&headers, ""));
        assert!(
            serde_json::from_value::<Command>(json!({"type":"set_agent_access","allowed":"true"}))
                .is_err()
        );
        assert!(matches!(
            serde_json::from_value::<Command>(json!({"type":"future_command"})).unwrap(),
            Command::Unknown
        ));
    }

    #[test]
    fn mouse_command_preserves_flat_wire_fields_and_chromium_payload() {
        let wire = json!({
            "type": "mouse", "page_id": "tab-7", "event": "mousePressed",
            "x": 17.5, "y": 42.0, "button": "right", "click_count": 2
        });
        let Command::Mouse(input) = serde_json::from_value::<Command>(wire).unwrap() else {
            panic!("mouse wire command changed");
        };
        assert_eq!(input.page_id, "tab-7");
        let payload = input.payload().unwrap();
        assert_eq!(payload["type"], "mousePressed");
        assert_eq!(payload["button"], "right");
        assert_eq!(payload["buttons"], 2);
        assert_eq!(payload["clickCount"], 2);
    }

    #[test]
    fn mouse_defaults_and_invalid_pointer_input_remain_rejected() {
        let Command::Mouse(defaults) =
            serde_json::from_value::<Command>(json!({"type":"mouse"})).unwrap()
        else {
            panic!("mouse command rejected defaults");
        };
        assert!(defaults.payload().is_err());
        let Command::Mouse(mut input) = serde_json::from_value::<Command>(
            json!({"type":"mouse", "event":"mouseMoved", "buttons":32}),
        )
        .unwrap() else {
            panic!("mouse command rejected input");
        };
        assert!(input.payload().is_err());
        input.buttons = 0;
        assert!(input.payload().is_ok());
    }

    async fn assert_frame_waits_for_state(
        writer: &mut WriterSelection,
        controls: &mut mpsc::Receiver<Value>,
        frames: &mut watch::Receiver<Option<Value>>,
        cancel: &CancellationToken,
    ) {
        assert!(
            tokio::time::timeout(
                Duration::from_millis(20),
                writer.next(controls, frames, cancel)
            )
            .await
            .is_err()
        );
    }

    async fn assert_state_then_frame(
        writer: &mut WriterSelection,
        controls: &mut mpsc::Receiver<Value>,
        frames: &mut watch::Receiver<Option<Value>>,
        cancel: &CancellationToken,
        frame: &Value,
    ) {
        let state = tokio::time::timeout(
            Duration::from_secs(1),
            writer.next(controls, frames, cancel),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(state["type"], "state");
        let received = tokio::time::timeout(
            Duration::from_secs(1),
            writer.next(controls, frames, cancel),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(&received, frame);
    }

    #[tokio::test]
    async fn early_live_frame_is_not_consumed_before_selected_state() {
        let (sender, mut frames) = watch::channel(None);
        let (controls_tx, mut controls) = mpsc::channel(2);
        let cancel = CancellationToken::new();
        let mut writer = WriterSelection::default();
        let frame = json!({"type":"frame","page_id":"p","stream_id":"generation",
            "viewport_revision":0,"data":"fixture-jpeg"});
        sender.send_replace(Some(frame.clone()));
        assert_frame_waits_for_state(&mut writer, &mut controls, &mut frames, &cancel).await;
        controls_tx
            .send(json!({"type":"state","selected_page_id":"p",
            "viewport_revision":0,"stream_id":"generation"}))
            .await
            .unwrap();
        assert_state_then_frame(&mut writer, &mut controls, &mut frames, &cancel, &frame).await;
    }
}
