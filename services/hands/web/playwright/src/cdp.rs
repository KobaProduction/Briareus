//! Bounded native Chromium DevTools transport. No browser process ownership,
//! JavaScript driver process, automatic retries or upstream authority discovery.
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::{broadcast, mpsc, oneshot},
    time::{Instant, timeout, timeout_at},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};
use tokio_util::sync::CancellationToken;
use url::Url;

const DISCOVERY_LIMIT: usize = 64 * 1024;
const MAX_MESSAGE: usize = 32 * 1024 * 1024;
const MAX_PENDING: usize = 64;
const MAX_EVENT: usize = 1024 * 1024;
const EVENT_QUEUE: usize = 128;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CdpError {
    #[error("invalid Chromium CDP endpoint")]
    Endpoint,
    #[error("Chromium CDP discovery failed")]
    Discovery,
    #[error("Chromium CDP connection failed")]
    Connect,
    #[error("Chromium CDP transport lost; operation outcome may be unknown")]
    Disconnected,
    #[error("Chromium CDP deadline exceeded; operation outcome may be unknown")]
    Deadline,
    #[error("Chromium CDP request limit exceeded")]
    Busy,
    #[error("invalid Chromium CDP response")]
    Protocol,
    #[error("Chromium rejected CDP command ({0})")]
    Rejected(i64),
}

type Result<T> = std::result::Result<T, CdpError>;
type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;
type SessionEventSenders = Arc<Mutex<HashMap<String, broadcast::Sender<Event>>>>;

#[derive(Clone, Debug)]
pub struct Event {
    pub method: String,
    pub session_id: Option<String>,
    pub params: Arc<Value>,
}

#[derive(Clone, Debug)]
pub struct Endpoint(Url);

fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn discovery_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(|_| CdpError::Discovery)
}

async fn bounded_discovery(response: reqwest::Response) -> Result<Vec<u8>> {
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|size| size > DISCOVERY_LIMIT as u64)
    {
        return Err(CdpError::Discovery);
    }
    let mut data = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| CdpError::Discovery)?;
        if chunk.len() > DISCOVERY_LIMIT.saturating_sub(data.len()) {
            return Err(CdpError::Discovery);
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

fn valid_call(session_id: Option<&str>, method: &str, params: &Value) -> bool {
    session_id.is_none_or(safe_id)
        && !method.is_empty()
        && method.len() <= 128
        && params.is_object()
}

impl Endpoint {
    pub fn parse(value: &str) -> Result<Self> {
        let url = Url::parse(value).map_err(|_| CdpError::Endpoint)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
        {
            return Err(CdpError::Endpoint);
        }
        Ok(Self(url))
    }

    pub fn version_url(&self) -> Url {
        self.0.join("json/version").expect("validated origin")
    }

    /// Chromium's discovery result can report a loopback or proxy authority.
    /// Use only the validated browser target path from discovery. Never let a
    /// response choose the WebSocket host, port, credentials or TLS mode.
    fn browser_ws(&self, discovered: &str) -> Result<Url> {
        let url = Url::parse(discovered).map_err(|_| CdpError::Discovery)?;
        if !matches!(url.scheme(), "ws" | "wss")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || !url
                .path()
                .strip_prefix("/devtools/browser/")
                .is_some_and(safe_id)
        {
            return Err(CdpError::Discovery);
        }
        self.websocket(url.path())
    }

    pub fn page_ws(&self, target_id: &str) -> Result<Url> {
        if !safe_id(target_id) {
            return Err(CdpError::Endpoint);
        }
        self.websocket(&format!("/devtools/page/{target_id}"))
    }

    fn websocket(&self, path: &str) -> Result<Url> {
        let mut ws = self.0.clone();
        let scheme = if ws.scheme() == "https" { "wss" } else { "ws" };
        ws.set_scheme(scheme).map_err(|_| CdpError::Endpoint)?;
        ws.set_path(path);
        Ok(ws)
    }

    pub async fn reachable(&self, deadline: Duration) -> bool {
        timeout(deadline, self.discover())
            .await
            .is_ok_and(|r| r.is_ok())
    }

    async fn discover(&self) -> Result<Url> {
        #[derive(Deserialize)]
        struct Version {
            #[serde(rename = "webSocketDebuggerUrl")]
            ws: String,
        }
        let response = discovery_client()?
            .get(self.version_url())
            .send()
            .await
            .map_err(|_| CdpError::Discovery)?;
        let bytes = bounded_discovery(response).await?;
        let version: Version = serde_json::from_slice(&bytes).map_err(|_| CdpError::Discovery)?;
        self.browser_ws(&version.ws)
    }
}

struct Request {
    method: String,
    params: Value,
    session_id: Option<String>,
    until: Instant,
    reply: oneshot::Sender<Result<Value>>,
}

struct Pending {
    attach_target: Option<String>,
    session_id: Option<String>,
    until: Instant,
    reply: oneshot::Sender<Result<Value>>,
}

struct Inner {
    requests: mpsc::Sender<Request>,
    events: broadcast::Sender<Event>,
    session_events: SessionEventSenders,
    download_events: broadcast::Sender<Event>,
    frame_events: broadcast::Sender<Event>,
    target_events: broadcast::Sender<Event>,
    response_count: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    shutdown: CancellationToken,
    stopped: CancellationToken,
}

impl Inner {
    fn new(
        requests: mpsc::Sender<Request>,
        streams: &EventStreams,
        alive: Arc<AtomicBool>,
        stopped: CancellationToken,
    ) -> Self {
        Self {
            requests,
            events: streams.events.clone(),
            session_events: streams.session_events.clone(),
            download_events: streams.download_events.clone(),
            frame_events: streams.frame_events.clone(),
            target_events: streams.target_events.clone(),
            response_count: streams.response_count.clone(),
            alive,
            shutdown: streams.shutdown.clone(),
            stopped,
        }
    }
}

impl Request {
    fn new(
        method: &str,
        params: Value,
        session_id: Option<&str>,
        until: Instant,
        reply: oneshot::Sender<Result<Value>>,
    ) -> Self {
        Self {
            method: method.into(),
            params,
            session_id: session_id.map(str::to_owned),
            until,
            reply,
        }
    }
}

async fn await_wire_reply(
    until: Instant,
    result: oneshot::Receiver<Result<Value>>,
) -> Result<Value> {
    timeout_at(until, result)
        .await
        .map_err(|_| CdpError::Deadline)?
        .map_err(|_| CdpError::Disconnected)?
}

fn orphan_after_abandon(
    attach_target: Option<&String>,
    abandoned: Option<Result<Value>>,
) -> Option<String> {
    attach_target?;
    abandoned?.ok().and_then(|value| orphan_session(&value))
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

/// A cloneable handle to a single browser-wide CDP socket. The owning task
/// correlates flattened session requests and never retries a transmitted edit.
#[derive(Clone)]
pub struct Cdp(Arc<Inner>);

impl Cdp {
    pub async fn connect(endpoint: &Endpoint, deadline: Duration) -> Result<Self> {
        timeout(deadline, async {
            let url = endpoint.discover().await?;
            Self::connect_url(&url).await
        })
        .await
        .map_err(|_| CdpError::Deadline)?
    }

    /// The operator has its own page socket and event queue. A screencast
    /// burst must not compete with navigation or download events.
    pub async fn connect_page(
        endpoint: &Endpoint,
        target_id: &str,
        deadline: Duration,
    ) -> Result<Self> {
        let url = endpoint.page_ws(target_id)?;
        timeout(deadline, Self::connect_url(&url))
            .await
            .map_err(|_| CdpError::Deadline)?
    }

    async fn connect_url(url: &Url) -> Result<Self> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE))
            .max_write_buffer_size(MAX_MESSAGE);
        let (socket, _) = connect_async_with_config(url.as_str(), Some(config), true)
            .await
            .map_err(|_| CdpError::Connect)?;
        Ok(Self::from_socket(socket))
    }

    fn from_socket(socket: Socket) -> Self {
        let (requests, rx) = mpsc::channel(MAX_PENDING);
        let streams = EventStreams::new();
        let alive = Arc::new(AtomicBool::new(true));
        let stopped = CancellationToken::new();
        let inner = Arc::new(Inner::new(
            requests,
            &streams,
            alive.clone(),
            stopped.clone(),
        ));
        tokio::spawn(async move {
            run(socket, rx, streams).await;
            alive.store(false, Ordering::Release);
            stopped.cancel();
        });
        Self(inner)
    }

    pub fn same_connection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn alive(&self) -> bool {
        self.0.alive.load(Ordering::Acquire) && !self.0.shutdown.is_cancelled()
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.0.events.subscribe()
    }

    pub fn page_events(&self, session_id: &str) -> broadcast::Receiver<Event> {
        session_receiver(&self.0.session_events, session_id)
    }

    pub fn response_count(&self) -> u64 {
        self.0.response_count.load(Ordering::Acquire)
    }

    pub fn target_events(&self) -> broadcast::Receiver<Event> {
        self.0.target_events.subscribe()
    }

    pub fn download_events(&self) -> broadcast::Receiver<Event> {
        self.0.download_events.subscribe()
    }
    pub fn frame_events(&self) -> broadcast::Receiver<Event> {
        self.0.frame_events.subscribe()
    }
    pub async fn closed(&self) {
        self.0.stopped.cancelled().await;
    }

    pub async fn close(&self) {
        self.0.shutdown.cancel();
        self.0.stopped.cancelled().await;
    }

    pub async fn call(&self, method: &str, params: Value, deadline: Duration) -> Result<Value> {
        self.call_session(None, method, params, deadline).await
    }

    fn enqueue(&self, request: Request) -> Result<()> {
        self.0
            .requests
            .try_send(request)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => CdpError::Busy,
                mpsc::error::TrySendError::Closed(_) => CdpError::Disconnected,
            })
    }

    pub async fn call_session(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        deadline: Duration,
    ) -> Result<Value> {
        if !self.alive() {
            return Err(CdpError::Disconnected);
        }
        if !valid_call(session_id, method, &params) {
            return Err(CdpError::Protocol);
        }
        let until = Instant::now() + deadline;
        let (reply, result) = oneshot::channel();
        self.enqueue(Request::new(method, params, session_id, until, reply))?;
        await_wire_reply(until, result).await
    }

    pub async fn attach(&self, target_id: &str, deadline: Duration) -> Result<String> {
        if !safe_id(target_id) {
            return Err(CdpError::Protocol);
        }
        let result = self
            .call(
                "Target.attachToTarget",
                json!({"targetId":target_id,"flatten":true}),
                deadline,
            )
            .await?;
        result["sessionId"]
            .as_str()
            .filter(|s| safe_id(s))
            .map(str::to_owned)
            .ok_or(CdpError::Protocol)
    }

    pub async fn detach(&self, session_id: &str, deadline: Duration) -> Result<()> {
        if !safe_id(session_id) {
            return Err(CdpError::Protocol);
        }
        self.call(
            "Target.detachFromTarget",
            json!({"sessionId":session_id}),
            deadline,
        )
        .await?;
        Ok(())
    }
}

// A single best-effort detach of a known orphan, not a replay of attach.
// A failed wire send is a transport failure; an absent detach reply is not.
async fn detach_orphan(
    socket: &mut Socket,
    id: u64,
    session: &str,
    shutdown: &CancellationToken,
) -> bool {
    let message =
        json!({"id":id,"method":"Target.detachFromTarget","params":{"sessionId":session}});
    tokio::select! {
        _ = shutdown.cancelled() => false,
        result = timeout(Duration::from_secs(2), socket.send(Message::Text(message.to_string().into()))) => matches!(result, Ok(Ok(()))),
    }
}

struct EventStreams {
    events: broadcast::Sender<Event>,
    session_events: SessionEventSenders,
    download_events: broadcast::Sender<Event>,
    frame_events: broadcast::Sender<Event>,
    target_events: broadcast::Sender<Event>,
    response_count: Arc<AtomicU64>,
    shutdown: CancellationToken,
}

#[derive(Default)]
struct WireState {
    pending: HashMap<u64, Pending>,
    // A transmitted attach can succeed after caller cancellation. Never
    // retry it or detach a session that belongs to a successful caller.
    late_attaches: HashMap<u64, String>,
    sequence: u64,
}

fn orphan_session(value: &Value) -> Option<String> {
    value["result"]["sessionId"]
        .as_str()
        .filter(|id| safe_id(id))
        .map(str::to_owned)
}

fn session_receiver(senders: &SessionEventSenders, id: &str) -> broadcast::Receiver<Event> {
    let mut sessions = senders.lock().expect("CDP session event map");
    sessions.retain(|_, stream| stream.receiver_count() > 0);
    sessions
        .entry(id.to_owned())
        .or_insert_with(|| broadcast::channel(EVENT_QUEUE).0)
        .subscribe()
}

impl EventStreams {
    fn new() -> Self {
        let (events, _) = broadcast::channel(EVENT_QUEUE);
        let (download_events, _) = broadcast::channel(256);
        let (frame_events, _) = broadcast::channel(8);
        let (target_events, _) = broadcast::channel(EVENT_QUEUE);
        Self {
            events,
            session_events: Arc::new(Mutex::new(HashMap::new())),
            download_events,
            frame_events,
            target_events,
            response_count: Arc::new(AtomicU64::new(0)),
            shutdown: CancellationToken::new(),
        }
    }

    fn lifecycle_event(&self, method: &str, event: &Event) {
        if matches!(
            method,
            "Target.detachedFromTarget"
                | "Target.targetDestroyed"
                | "Target.targetCrashed"
                | "Inspector.detached"
                | "Inspector.targetCrashed"
        ) {
            let _ = self.target_events.send(event.clone());
        }
    }

    fn queue(&self, method: &str) -> (&broadcast::Sender<Event>, usize) {
        if method == "Page.screencastFrame" {
            (&self.frame_events, 8 * 1024 * 1024)
        } else if matches!(
            method,
            "Browser.downloadWillBegin" | "Browser.downloadProgress"
        ) {
            (&self.download_events, MAX_EVENT)
        } else {
            (&self.events, MAX_EVENT)
        }
    }

    fn publish(&self, method: &str, value: &Value, bytes: usize) -> bool {
        let (destination, limit) = self.queue(method);
        if bytes > limit {
            return false;
        }
        let event = event_from_reply(method, value);
        self.lifecycle_event(method, &event);

        // A tab's navigation/lifecycle observer must not lose state because
        // unrelated tabs flooded the browser-wide CDP socket.
        if !matches!(
            method,
            "Page.screencastFrame" | "Browser.downloadWillBegin" | "Browser.downloadProgress"
        ) && let Some(id) = event.session_id.as_deref()
        {
            self.publish_session_event(id, &event);
        }
        let _ = destination.send(event);
        true
    }

    fn publish_session_event(&self, id: &str, event: &Event) {
        let mut sessions = self.session_events.lock().expect("CDP session event map");
        let Some(stream) = sessions.get(id) else {
            return;
        };
        if stream.receiver_count() > 0 {
            let _ = stream.send(event.clone());
        } else {
            sessions.remove(id);
        }
    }
}

fn event_from_reply(method: &str, value: &Value) -> Event {
    Event {
        method: method.into(),
        session_id: value
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        params: Arc::new(value.get("params").cloned().unwrap_or_else(|| json!({}))),
    }
}

fn abandon_attach(entry: Pending, result: Result<Value>) -> Option<String> {
    let expired = entry.until <= Instant::now();
    let cleanup = if entry.attach_target.is_some() && (entry.reply.is_closed() || expired) {
        result.as_ref().ok().and_then(orphan_session)
    } else {
        None
    };
    let abandoned = entry
        .reply
        .send(if expired {
            Err(CdpError::Deadline)
        } else {
            result
        })
        .err();
    // Never detach a valid session handed to a successful caller.
    cleanup.or_else(|| orphan_after_abandon(entry.attach_target.as_ref(), abandoned))
}

async fn send_wire(
    socket: &mut Socket,
    text: String,
    until: Instant,
    shutdown: &CancellationToken,
) -> bool {
    tokio::select! {
        _ = shutdown.cancelled() => false,
        outcome = timeout_at(until, socket.send(Message::Text(text.into()))) =>
            matches!(outcome, Ok(Ok(()))),
    }
}

type PreparedWireMessage = (u64, Option<String>, String);

impl WireState {
    fn next_id(&mut self) -> Option<u64> {
        let id = self.sequence.checked_add(1)?;
        self.sequence = id;
        Some(id)
    }

    fn expire_pending(&mut self) {
        let now = Instant::now();
        let expired: Vec<_> = self
            .pending
            .iter()
            .filter(|(_, entry)| entry.reply.is_closed() || entry.until <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(entry) = self.pending.remove(&id) {
                if let Some(target) = entry.attach_target {
                    self.late_attaches.insert(id, target);
                }
                let _ = entry.reply.send(Err(CdpError::Deadline));
            }
        }
    }

    fn attach_blocked(&self, target: &str) -> bool {
        let outstanding = self
            .pending
            .values()
            .filter(|entry| entry.attach_target.is_some())
            .count();
        self.late_attaches.len() + outstanding >= MAX_PENDING
            || self.late_attaches.values().any(|id| id == target)
            || self
                .pending
                .values()
                .any(|entry| entry.attach_target.as_deref() == Some(target))
    }

    fn remember_transmission(&mut self, id: u64, target: Option<String>, request: Request) {
        self.pending.insert(
            id,
            Pending {
                attach_target: target,
                session_id: request.session_id,
                until: request.until,
                reply: request.reply,
            },
        );
    }

    async fn transmit_received(
        &mut self,
        socket: &mut Socket,
        request: Option<Request>,
        shutdown: &CancellationToken,
    ) -> bool {
        let Some(request) = request else { return false };
        self.transmit_request(socket, request, shutdown).await
    }

    async fn receive_incoming(
        &mut self,
        socket: &mut Socket,
        incoming: Option<std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>,
        streams: &EventStreams,
    ) -> bool {
        let Some(Ok(message)) = incoming else {
            return false;
        };
        self.receive(socket, message, streams).await
    }

    fn attach_target(&self, request: &Request) -> Result<Option<String>> {
        if request.method != "Target.attachToTarget" || request.session_id.is_some() {
            return Ok(None);
        }
        let target = request.params["targetId"]
            .as_str()
            .filter(|id| safe_id(id))
            .map(str::to_owned);
        if target
            .as_deref()
            .is_some_and(|target| self.attach_blocked(target))
        {
            return Err(CdpError::Busy);
        }
        Ok(target)
    }

    fn correlated_result(value: &Value, session_id: Option<&str>) -> Result<Value> {
        if value.get("sessionId").and_then(Value::as_str) != session_id {
            return Err(CdpError::Protocol);
        }
        if let Some(error) = value.get("error") {
            return Err(CdpError::Rejected(
                error.get("code").and_then(Value::as_i64).unwrap_or(-1),
            ));
        }
        value.get("result").cloned().ok_or(CdpError::Protocol)
    }

    fn request_message(&mut self, request: &Request) -> Result<Option<PreparedWireMessage>> {
        if self.pending.len() >= MAX_PENDING {
            return Err(CdpError::Busy);
        }
        let target = self.attach_target(request)?;
        let Some(id) = self.next_id() else {
            return Ok(None);
        };
        let mut message = json!({"id":id,"method":request.method,"params":request.params});
        if let Some(session) = &request.session_id {
            message["sessionId"] = json!(session);
        }
        let text = message.to_string();
        if text.len() > MAX_MESSAGE {
            return Err(CdpError::Protocol);
        }
        Ok(Some((id, target, text)))
    }

    async fn transmit_request(
        &mut self,
        socket: &mut Socket,
        request: Request,
        shutdown: &CancellationToken,
    ) -> bool {
        if request.reply.is_closed() || request.until <= Instant::now() {
            return true;
        }
        let (id, target, text) = match self.request_message(&request) {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return false,
            Err(error) => {
                let _ = request.reply.send(Err(error));
                return true;
            }
        };
        if !send_wire(socket, text, request.until, shutdown).await {
            let _ = request.reply.send(Err(CdpError::Disconnected));
            return false;
        }
        self.remember_transmission(id, target, request);
        true
    }

    fn resolve_pending(
        &mut self,
        id: u64,
        value: &Value,
        response_count: &AtomicU64,
    ) -> Option<String> {
        let entry = self.pending.remove(&id)?;
        let result = Self::correlated_result(value, entry.session_id.as_deref());
        if !matches!(&result, Err(CdpError::Protocol)) {
            response_count.fetch_add(1, Ordering::Release);
        }
        abandon_attach(entry, result)
    }

    fn resolve_reply(
        &mut self,
        id: u64,
        value: &Value,
        response_count: &AtomicU64,
    ) -> Option<String> {
        if self.pending.contains_key(&id) {
            return self.resolve_pending(id, value, response_count);
        }
        if self.late_attaches.remove(&id).is_some() && value.get("sessionId").is_none() {
            return orphan_session(value);
        }
        None
    }

    async fn receive(
        &mut self,
        socket: &mut Socket,
        message: Message,
        streams: &EventStreams,
    ) -> bool {
        match message {
            Message::Text(text) => self.receive_text(socket, &text, streams).await,
            Message::Ping(_) | Message::Pong(_) => matches!(
                timeout(Duration::from_secs(2), socket.flush()).await,
                Ok(Ok(()))
            ),
            _ => false,
        }
    }

    async fn receive_text(
        &mut self,
        socket: &mut Socket,
        text: &str,
        streams: &EventStreams,
    ) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return false;
        };
        if let Some(id) = value.get("id").and_then(Value::as_u64) {
            if let Some(session) = self.resolve_reply(id, &value, &streams.response_count) {
                return self
                    .detach_abandoned(socket, &session, &streams.shutdown)
                    .await;
            }
            return true;
        }
        let Some(method) = value.get("method").and_then(Value::as_str) else {
            return false;
        };
        streams.publish(method, &value, text.len())
    }

    async fn cleanup(self, mut socket: Socket, mut requests: mpsc::Receiver<Request>) {
        for (_, pending) in self.pending {
            let _ = pending.reply.send(Err(CdpError::Disconnected));
        }
        while let Ok(request) = requests.try_recv() {
            let _ = request.reply.send(Err(CdpError::Disconnected));
        }
        // Never issue Browser.close; the browser is owned by Dependencies.
        let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
    }

    async fn detach_abandoned(
        &mut self,
        socket: &mut Socket,
        session_id: &str,
        shutdown: &CancellationToken,
    ) -> bool {
        let Some(next) = self.next_id() else {
            return false;
        };
        detach_orphan(socket, next, session_id, shutdown).await
    }
}

async fn run(mut socket: Socket, mut requests: mpsc::Receiver<Request>, streams: EventStreams) {
    let mut wire = WireState::default();
    let mut sweep = tokio::time::interval(Duration::from_millis(100));
    loop {
        let keep_running = tokio::select! {
            _ = streams.shutdown.cancelled() => false,
            _ = sweep.tick() => { wire.expire_pending(); true },
            request = requests.recv() =>
                wire.transmit_received(&mut socket, request, &streams.shutdown).await,
            incoming = socket.next() =>
                wire.receive_incoming(&mut socket, incoming, &streams).await,
        };
        if !keep_running {
            break;
        }
    }
    wire.cleanup(socket, requests).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_cannot_select_another_authority() {
        let endpoint = Endpoint::parse("https://chromium.example:9222").unwrap();
        let websocket = endpoint
            .browser_ws("ws://127.0.0.1:9224/devtools/browser/abc-123")
            .unwrap();
        assert_eq!(
            websocket.as_str(),
            "wss://chromium.example:9222/devtools/browser/abc-123"
        );
        for bad in [
            "ws://evil/devtools/page/abc",
            "ws://evil/devtools/browser/../abc",
            "ws://u:p@evil/devtools/browser/abc",
            "ws://evil/devtools/browser/abc?secret=x",
            "ws://evil/devtools/browser/a%2Fb",
        ] {
            assert!(endpoint.browser_ws(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn endpoint_rejects_noncanonical_authority_and_path() {
        for bad in [
            "file:///tmp/x",
            "http://u:p@chromium",
            "http://chromium/path",
            "http://chromium?x=1",
        ] {
            assert!(Endpoint::parse(bad).is_err(), "{bad}");
        }
        let endpoint = Endpoint::parse("https://chromium.example:9222").unwrap();
        assert!(endpoint.page_ws("../browser/abc").is_err());
    }

    #[test]
    fn unrelated_tab_bursts_never_overflow_a_page_event_stream() {
        let streams = EventStreams::new();
        let mut selected = session_receiver(&streams.session_events, "selected");
        let mut unrelated = session_receiver(&streams.session_events, "unrelated");
        for _ in 0..EVENT_QUEUE + 32 {
            publish_idle_event(&streams, "unrelated");
        }
        assert!(matches!(
            selected.try_recv(),
            Err(broadcast::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            unrelated.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(_))
        ));
        publish_idle_event(&streams, "selected");
        let delivered = selected.try_recv().expect("selected page event");
        assert_eq!(delivered.session_id.as_deref(), Some("selected"));
        assert_eq!(delivered.params["name"], "networkIdle");
    }

    fn publish_idle_event(streams: &EventStreams, id: &str) {
        assert!(streams.publish(
            "Page.lifecycleEvent",
            &json!({"sessionId":id,"params":{"name":"networkIdle"}}),
            100,
        ));
    }

    #[test]
    fn genuine_selected_tab_event_loss_is_not_downgraded() {
        let streams = EventStreams::new();
        let mut selected = session_receiver(&streams.session_events, "selected");
        for _ in 0..EVENT_QUEUE + 1 {
            assert!(streams.publish(
                "Page.lifecycleEvent",
                &json!({"sessionId":"selected","params":{"name":"networkIdle"}}),
                100,
            ));
        }
        assert!(matches!(
            selected.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(_))
        ));
    }
}
