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
async fn cdp_relay(mut socket: WebSocket, browser: Browser, target: String) {
    if browser.ensure().await.is_err() {
        close_with(socket, 4409).await;
        return;
    }
    let Ok(_lease) = browser.tabs().acquire(&target) else {
        close_with(socket, 4404).await;
        return;
    };
    let Ok(url) = browser.lifecycle().endpoint().page_ws(&target) else {
        close_with(socket, 4400).await;
        return;
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
        .max_write_buffer_size(MAX_MESSAGE);
    let Ok(Ok((mut upstream, _))) = tokio::time::timeout(
        SOCKET_TIMEOUT,
        connect_async_with_config(url.as_str(), Some(config), true),
    )
    .await
    else {
        close_with(socket, 1011).await;
        return;
    };
    loop {
        tokio::select! {
            from_browser=socket.next()=>{
                let Some(Ok(message))=from_browser else{break;};
                let message=match message{
                    Message::Text(t)=>CdpMessage::Text(t.to_string().into()),
                    Message::Binary(b)=>CdpMessage::Binary(b),
                    Message::Ping(p)=>CdpMessage::Ping(p),
                    Message::Pong(p)=>CdpMessage::Pong(p),
                    Message::Close(_)=>break,
                };
                if !matches!(tokio::time::timeout(SOCKET_TIMEOUT,upstream.send(message)).await,Ok(Ok(()))){break;}
            }
            from_cdp=upstream.next()=>{
                let Some(Ok(message))=from_cdp else{break;};
                let message=match message{
                    CdpMessage::Text(t)=>Message::Text(t.to_string().into()),
                    CdpMessage::Binary(b)=>Message::Binary(b),
                    CdpMessage::Ping(p)=>Message::Ping(p),
                    CdpMessage::Pong(p)=>Message::Pong(p),
                    CdpMessage::Close(_)=>break,
                    _=>continue,
                };
                if !matches!(tokio::time::timeout(SOCKET_TIMEOUT,socket.send(message)).await,Ok(Ok(()))){break;}
            }
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(1), upstream.close(None)).await;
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
    Mouse {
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
    },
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

/// Control replies remain ordered and reliable; frames are latest-only.
/// The writer is independent of command execution (including navigation).
async fn write_socket(
    mut socket: futures_util::stream::SplitSink<WebSocket, Message>,
    mut controls: mpsc::Receiver<Value>,
    mut frames: watch::Receiver<Option<Value>>,
    cancel: CancellationToken,
) {
    let mut selected = String::new();
    let mut viewport_revision = None;
    let mut stream_id = String::new();
    loop {
        let value = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            control = controls.recv() => {
                let Some(value) = control else { break; };
                if value["type"]=="state" {
                    selected = value["selected_page_id"].as_str().unwrap_or("").to_owned();
                    viewport_revision = value["viewport_revision"].as_u64();
                    stream_id = value["stream_id"].as_str().unwrap_or("").to_owned();
                }
                if value["type"]=="state_unavailable" {
                    selected.clear(); stream_id.clear(); viewport_revision = None;
                }
                if value["type"]=="stream_unavailable" && (value["stream_id"]!=stream_id || value["page_id"]!=selected) {continue;}
                if value["type"]=="error" && value["page_id"].as_str().is_some_and(|p|p!=selected) {continue;}
                value
            }
            change = frames.changed() => {
                if change.is_err() { break; }
                let Some(value) = frames.borrow_and_update().clone() else { continue; };
                if value["page_id"] != selected || value["stream_id"] != stream_id || value["viewport_revision"].as_u64() != viewport_revision { continue; }
                value
            }
        };
        if !matches!(
            tokio::time::timeout(
                SOCKET_TIMEOUT,
                socket.send(Message::Text(value.to_string().into()))
            )
            .await,
            Ok(Ok(()))
        ) {
            break;
        }
    }
    cancel.cancel();
}

fn publish_frame(
    browser: &Browser,
    page_id: &str,
    viewport_revision: u64,
    stream_id: &str,
    data: &str,
    metadata: Value,
    frames: &watch::Sender<Option<Value>>,
) -> std::result::Result<(), BrowserError> {
    if data.is_empty() || data.len() > MAX_MESSAGE {
        return Err(PageError::Protocol.into());
    }
    let size = metadata["deviceWidth"]
        .as_f64()
        .zip(metadata["deviceHeight"].as_f64());
    if !browser
        .tabs()
        .observe_frame(page_id, viewport_revision, size)
    {
        return Ok(());
    }
    let url = browser
        .tabs()
        .summary(page_id, &browser.policy().snapshot()?, true)
        .ok()
        .and_then(|v| v["url"].as_str().map(str::to_owned))
        .unwrap_or_default();
    frames.send_replace(Some(
        json!({"type":"frame","page_id":page_id,"viewport_revision":viewport_revision,"stream_id":stream_id,"data":data,"metadata":metadata,"url":url}),
    ));
    Ok(())
}

async fn initial_frame(client: &Cdp) -> std::result::Result<(String, Value), BrowserError> {
    let metrics = client
        .call("Page.getLayoutMetrics", json!({}), FRAME_DEADLINE)
        .await?;
    let viewport = &metrics["cssVisualViewport"];
    let width = viewport["clientWidth"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0. && *v <= 32768.)
        .ok_or(PageError::Protocol)?;
    let height = viewport["clientHeight"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0. && *v <= 32768.)
        .ok_or(PageError::Protocol)?;
    let shot = client
        .call(
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":72,"fromSurface":true,"captureBeyondViewport":false}),
            FRAME_DEADLINE,
        )
        .await?;
    Ok((
        shot["data"].as_str().ok_or(PageError::Protocol)?.to_owned(),
        json!({"deviceWidth":width,"deviceHeight":height}),
    ))
}

async fn screencast(
    browser: Browser,
    page_id: String,
    viewport_revision: u64,
    stream_id: String,
    cancel: CancellationToken,
    frames: watch::Sender<Option<Value>>,
    controls: Outbox,
) {
    let result=async {
        let _activity=browser.tabs().acquire(&page_id)?;
        let client=tokio::select! {
            _=cancel.cancelled()=>return Ok(()),
            result=Cdp::connect_page(browser.lifecycle().endpoint(),&page_id,FRAME_DEADLINE)=>result?,
        };
        let mut events=client.frame_events();
        let outcome=async {
            client.call("Page.enable",json!({}),FRAME_DEADLINE).await?;
            // A hidden Chromium renderer can stop acknowledging mouse input
            // and producing frames even though the initial screenshot succeeds.
            // Scope focus/visibility emulation to this dedicated stream session:
            // closing its CDP connection releases it without activating a
            // physical tab or disrupting another operator's stream.
            client.call("Emulation.setFocusEmulationEnabled",json!({"enabled":true}),FRAME_DEADLINE).await?;
            client.call("Page.startScreencast",json!({"format":"jpeg","quality":72,"maxWidth":crate::launch::VIEWPORT_WIDTH,"maxHeight":crate::launch::VIEWPORT_HEIGHT,"everyNthFrame":1}),FRAME_DEADLINE).await?;
            // The screenshot fallback may stall on a background renderer.
            // Poll it alongside the live frame channel, never ahead of it.
            // A live event wins and cancels the outstanding fallback future.
            let mut first=Some(Box::pin(async {
                tokio::time::sleep(FIRST_FRAME_GRACE).await;
                initial_frame(&client).await
            }));
            loop {
                tokio::select! {
                    biased;
                    _=client.closed()=>return Err(crate::cdp::CdpError::Disconnected.into()),
                    event=events.recv()=>{
                        let event=event.map_err(|_|PageError::EventLoss)?;
                        if event.method!="Page.screencastFrame"{continue;}
                        let p=&*event.params;
                        let id=p["sessionId"].as_u64().ok_or(PageError::Protocol)?;
                        client.call("Page.screencastFrameAck",json!({"sessionId":id}),FRAME_DEADLINE).await?;
                        publish_frame(&browser,&page_id,viewport_revision,&stream_id,p["data"].as_str().ok_or(PageError::Protocol)?,p["metadata"].clone(),&frames)?;
                        first=None;
                    }
                    result=async { first.as_mut().expect("guarded fallback").await }, if first.is_some()=>{
                        let (data,metadata)=result?;
                        publish_frame(&browser,&page_id,viewport_revision,&stream_id,&data,metadata,&frames)?;
                        first=None;
                    }
                }
            }
        };
        // Cancelling a selection stops its own socket only. Never detach or
        // close the shared browser-wide CDP connection on a stream failure.
        let result: std::result::Result<(), BrowserError> = tokio::select! {
            _=cancel.cancelled()=>Ok(()),
            result=outcome=>result,
        };
        let _=tokio::time::timeout(Duration::from_millis(500),client.call("Page.stopScreencast",json!({}),FRAME_DEADLINE)).await;
        client.close().await;
        result
    }.await;
    if let Err(error) = result
        && !cancel.is_cancelled()
        && !browser.tabs().is_closing_or_missing(&page_id)
    {
        eprintln!("selected tab screencast interrupted: {error}");
        let _ = send(
            &controls,
            json!({"type":"stream_unavailable","page_id":page_id,"stream_id":stream_id}),
        )
        .await;
    }
}
async fn update_state(
    controls: &Outbox,
    owner: &Owner,
    stream: &mut Option<Stream>,
    frames: &watch::Sender<Option<Value>>,
    connection_cancel: &CancellationToken,
    request_id: &str,
) -> std::result::Result<bool, BrowserError> {
    let mut state = match owner.browser.operator_state(&owner.token).await {
        Ok(state) => state,
        Err(error) => {
            eprintln!("operator inventory temporarily unavailable: {error}");
            if !send(
                controls,
                json!({"type":"state_unavailable","request_id":request_id}),
            )
            .await
            {
                return Ok(false);
            }
            if let Some(old) = stream.take() {
                old.stop().await;
            }
            frames.send_replace(None);
            // Retain the authenticated operator socket. A later read-only
            // refresh can recover without replaying the previous command.
            return Ok(true);
        }
    };
    let selected = state["selected_page_id"]
        .as_str()
        .ok_or(BrowserError::Protocol)?
        .to_owned();
    let viewport_revision = state["viewport_revision"]
        .as_u64()
        .ok_or(BrowserError::Protocol)?;
    if stream.as_ref().is_some_and(|s| {
        s.page != selected || s.viewport_revision != viewport_revision || s.task.is_finished()
    }) {
        if let Some(old) = stream.take() {
            old.stop().await;
        }
        frames.send_replace(None);
    }
    let next_stream = if selected.is_empty() {
        String::new()
    } else if let Some(current) = stream.as_ref() {
        current.id.clone()
    } else {
        uuid::Uuid::new_v4().simple().to_string()
    };
    state["stream_id"] = json!(next_stream);
    state["type"] = json!("state");
    if !request_id.is_empty() {
        state["request_id"] = json!(request_id);
    }
    if !send(controls, state).await {
        return Ok(false);
    }
    // The writer processes the state before any new selected-target frame.
    if stream.is_none() && !selected.is_empty() {
        let stop = connection_cancel.child_token();
        let task = tokio::spawn(screencast(
            owner.browser.clone(),
            selected.clone(),
            viewport_revision,
            next_stream.clone(),
            stop.clone(),
            frames.clone(),
            controls.clone(),
        ));
        *stream = Some(Stream {
            id: next_stream,
            page: selected,
            viewport_revision,
            stop,
            task,
        });
    }
    Ok(true)
}
fn input_target(owner: &Owner, requested: &str) -> std::result::Result<String, BrowserError> {
    let id = owner.browser.tabs().selected(&owner.token)?;
    if id.is_empty() || (!requested.is_empty() && requested != id) {
        return Err(TabError::Operator.into());
    }
    Ok(id)
}
async fn command(
    owner: &Owner,
    command: Command,
    controls: &Outbox,
) -> std::result::Result<(bool, String), BrowserError> {
    let browser = &owner.browser;
    let token = &owner.token;
    let request_id = command.request_id().to_owned();
    if request_id.len() > 128 {
        return Err(PageError::Input.into());
    }
    match command {
        Command::RefreshState { .. } => {}
        Command::SelectPage { page_id, .. } => browser.operator_select(token, &page_id).await?,
        Command::NewPage { url } => {
            browser.operator_open(token, &url, None).await?;
        }
        Command::Navigate {
            page_id,
            url,
            request_id,
        } => {
            let id = input_target(owner, &page_id)?;
            let result = browser.operator_open(token, &url, Some(&id)).await?;
            if !request_id.is_empty() {
                send(controls,json!({"type":"navigation_complete","request_id":request_id,"page_id":id,"url":result["url"]})).await;
            }
        }
        Command::ClosePage { page_id } => {
            let id = if page_id.is_empty() {
                input_target(owner, "")?
            } else {
                page_id
            };
            browser.operator_close(token, &id).await?;
        }
        Command::SetLabel { page_id, label } => {
            browser.set_label(&page_id, &label, true).await?;
        }
        Command::SetPageAgentAccess { page_id, allowed } => {
            browser
                .operator_access(token, Some(&page_id), allowed)
                .await?
        }
        Command::SetAgentAccess { allowed } => {
            browser.operator_access(token, None, allowed).await?
        }
        Command::SetDeveloperAccess { allowed } => {
            browser.operator_developer(token, allowed).await?
        }
        Command::Back | Command::Reload => {
            let id = input_target(owner, "")?;
            let (_activity, mut page) = browser.operator_input_session(&id).await?;
            if matches!(command, Command::Back) {
                page.back().await?;
            } else {
                page.reload().await?;
            }
        }
        Command::CleanApp => {
            browser
                .operator_clean_app(token, &input_target(owner, "")?)
                .await?
        }
        Command::CleanBrowser => browser.operator_clean_browser(token).await?,
        Command::CloseAllPages => {
            browser.close_all(true).await?;
        }
        Command::ReopenClosedPage { .. } => {
            browser.operator_reopen(token).await?;
        }
        Command::Mouse {
            page_id,
            event,
            x,
            y,
            button,
            click_count,
            buttons,
            delta_x,
            delta_y,
        } => {
            let id = input_target(owner, &page_id)?;
            if !matches!(
                event.as_str(),
                "mouseMoved" | "mouseWheel" | "mousePressed" | "mouseReleased"
            ) || buttons > 31
                || ![x, y, delta_x, delta_y].iter().all(|v| v.is_finite())
            {
                return Err(PageError::Input.into());
            }
            let (_activity, page) = browser.operator_input_session(&id).await?;
            let button_event = matches!(event.as_str(), "mousePressed" | "mouseReleased");
            let button = if button_event {
                if matches!(button.as_str(), "left" | "right" | "middle") {
                    button.as_str()
                } else {
                    "left"
                }
            } else {
                "none"
            };
            let buttons = if event == "mousePressed" && buttons == 0 {
                match button {
                    "right" => 2,
                    "middle" => 4,
                    _ => 1,
                }
            } else {
                buttons
            };
            let mut params = json!({"type":event,"x":x,"y":y,"button":button,"buttons":buttons,"clickCount":if button_event{click_count.max(1)}else{0}});
            if event == "mouseWheel" {
                params["deltaX"] = json!(delta_x);
                params["deltaY"] = json!(delta_y);
            }
            page.call("Input.dispatchMouseEvent", params).await?;
            return Ok((false, String::new()));
        }
        Command::Key { page_id, key } => {
            let (_activity, page) = browser
                .operator_input_session(&input_target(owner, &page_id)?)
                .await?;
            page.key(&key).await?;
            return Ok((false, String::new()));
        }
        Command::Text { page_id, text } => {
            if text.chars().count() > 100_000 {
                return Err(PageError::Input.into());
            }
            let (_activity, page) = browser
                .operator_input_session(&input_target(owner, &page_id)?)
                .await?;
            page.call("Input.insertText", json!({"text":text})).await?;
            return Ok((false, String::new()));
        }
        Command::ConnectionInfo {
            page_id,
            request_id,
            url,
        } => {
            if page_id.is_empty() || request_id.is_empty() || url.len() > 8192 {
                return Err(PageError::Input.into());
            }
            let id = input_target(owner, &page_id)?;
            let _activity = browser.tabs().acquire(&id)?;
            let info = crate::security::inspect(browser.lifecycle().endpoint(), &id, &url).await;
            send(
                controls,
                json!({"type":"connection_info","request_id":request_id,"page_id":id,"info":info}),
            )
            .await;
            return Ok((false, String::new()));
        }
        Command::ClipboardRead {
            page_id,
            request_id,
        } => {
            if request_id.is_empty() {
                return Err(PageError::Input.into());
            }
            let id = input_target(owner, &page_id)?;
            let (_activity, page) = browser.operator_input_session(&id).await?;
            let text = page.selection().await?;
            send(
                controls,
                json!({"type":"clipboard","request_id":request_id,"page_id":id,"text":text}),
            )
            .await;
            return Ok((false, String::new()));
        }
        Command::Unknown => return Ok((false, String::new())),
        Command::Release => return Ok((false, String::new())),
    }
    Ok((true, request_id))
}

async fn operator_session(mut socket: WebSocket, browser: Browser) {
    let owner = match browser.operator_acquire().await {
        Ok(token) => Owner { browser, token },
        Err(e) => {
            eprintln!("operator acquisition temporarily unavailable: {e}");
            let _ = socket
                .send(Message::Text(
                    json!({"type":"state_unavailable"}).to_string().into(),
                ))
                .await;
            close_with(socket, 4409).await;
            return;
        }
    };
    let connection_cancel = CancellationToken::new();
    let _cancel_on_drop = connection_cancel.clone().drop_guard();
    let (writer, mut reader) = socket.split();
    let (controls, control_rx) = mpsc::channel(32);
    let (frames, received) = watch::channel(None);
    let writer_task = tokio::spawn(write_socket(
        writer,
        control_rx,
        received,
        connection_cancel.clone(),
    ));
    let mut stream = None;
    if update_state(
        &controls,
        &owner,
        &mut stream,
        &frames,
        &connection_cancel,
        "",
    )
    .await
    .unwrap_or(false)
    {
        loop {
            let incoming = tokio::select! {
                _=connection_cancel.cancelled()=>break,
                result=reader.next()=>result,
            };
            let Some(Ok(message)) = incoming else {
                break;
            };
            let Message::Text(text) = message else {
                if matches!(message, Message::Close(_)) {
                    break;
                }
                continue;
            };
            let cmd = match serde_json::from_str::<Command>(&text) {
                Ok(cmd) => cmd,
                Err(_) => {
                    if !send(
                        &controls,
                        json!({"type":"error","message":"invalid browser operator command"}),
                    )
                    .await
                    {
                        break;
                    }
                    continue;
                }
            };
            if matches!(cmd, Command::Release) {
                break;
            }
            let request_id = cmd.request_id().to_owned();
            let input = matches!(
                &cmd,
                Command::Mouse { .. } | Command::Key { .. } | Command::Text { .. }
            );
            let selecting = matches!(&cmd, Command::SelectPage { .. });
            let stop_selected = matches!(&cmd,Command::ClosePage{page_id} if stream.as_ref().is_some_and(|s|page_id.is_empty()||page_id==&s.page));
            let stopped_stream =
                stop_selected || matches!(cmd, Command::CleanBrowser | Command::CloseAllPages);
            if stopped_stream {
                if let Some(old) = stream.take() {
                    old.stop().await;
                }
                frames.send_replace(None);
            }
            // Keep command execution serialized (no replay, reordered clicks,
            // or concurrent mutations), but never block frame delivery.
            match command(&owner, cmd, &controls).await {
                Ok((true, id)) => {
                    if !update_state(
                        &controls,
                        &owner,
                        &mut stream,
                        &frames,
                        &connection_cancel,
                        &id,
                    )
                    .await
                    .unwrap_or(false)
                    {
                        break;
                    }
                }
                Ok((false, _)) => {}
                Err(error) => {
                    if selecting
                        && matches!(
                            &error,
                            BrowserError::Lifecycle(_)
                                | BrowserError::Cdp(_)
                                | BrowserError::Control(_)
                        )
                    {
                        eprintln!("tab selection awaiting browser recovery: {error}");
                        if !send(
                            &controls,
                            json!({"type":"state_unavailable","request_id":request_id}),
                        )
                        .await
                        {
                            break;
                        }
                        if let Some(old) = stream.take() {
                            old.stop().await;
                        }
                        frames.send_replace(None);
                        continue;
                    }
                    let mut reply = json!({"type":"error","message":error.to_string()});
                    if request_id.len() <= 128 && !request_id.is_empty() {
                        reply["request_id"] = json!(request_id);
                    }
                    if input && matches!(&error, BrowserError::Page(PageError::Input)) {
                        reply["code"] = json!("browser_input_rejected");
                    }
                    if let BrowserError::Tab(TabError::Limit(limit)) = error {
                        reply["code"] = json!("browser_tab_limit");
                        reply["max_tabs"] = json!(limit);
                    }
                    if !send(&controls, reply).await {
                        break;
                    }
                    if stopped_stream
                        && !update_state(
                            &controls,
                            &owner,
                            &mut stream,
                            &frames,
                            &connection_cancel,
                            "",
                        )
                        .await
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            }
        }
    }
    connection_cancel.cancel();
    if let Some(stream) = stream {
        stream.stop().await;
    }
    drop(controls);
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
}
