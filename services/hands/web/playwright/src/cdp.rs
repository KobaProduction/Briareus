//! Bounded native Chromium DevTools transport. No browser process ownership,
//! JavaScript driver process, automatic retries or upstream authority discovery.
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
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
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|_| CdpError::Discovery)?;
        let response = http
            .get(self.version_url())
            .send()
            .await
            .map_err(|_| CdpError::Discovery)?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|n| n > DISCOVERY_LIMIT as u64)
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
        let version: Version = serde_json::from_slice(&data).map_err(|_| CdpError::Discovery)?;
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
    download_events: broadcast::Sender<Event>,
    frame_events: broadcast::Sender<Event>,
    target_events: broadcast::Sender<Event>,
    response_count: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    shutdown: CancellationToken,
    stopped: CancellationToken,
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
        let (events, _) = broadcast::channel(EVENT_QUEUE);
        let (download_events, _) = broadcast::channel(256);
        let (frame_events, _) = broadcast::channel(8);
        let (target_events, _) = broadcast::channel(EVENT_QUEUE);
        let response_count = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let shutdown = CancellationToken::new();
        let stopped = CancellationToken::new();
        let inner = Arc::new(Inner {
            requests,
            events: events.clone(),
            download_events: download_events.clone(),
            frame_events: frame_events.clone(),
            target_events: target_events.clone(),
            response_count: response_count.clone(),
            alive: alive.clone(),
            shutdown: shutdown.clone(),
            stopped: stopped.clone(),
        });
        tokio::spawn(async move {
            run(
                socket,
                rx,
                events,
                download_events,
                frame_events,
                (target_events, response_count),
                shutdown,
            )
            .await;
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
        if session_id.is_some_and(|s| !safe_id(s))
            || method.is_empty()
            || method.len() > 128
            || !params.is_object()
        {
            return Err(CdpError::Protocol);
        }
        let until = Instant::now() + deadline;
        let (reply, result) = oneshot::channel();
        let request = Request {
            method: method.into(),
            params,
            session_id: session_id.map(str::to_owned),
            until,
            reply,
        };
        // Full queue is a bounded rejection before sending, not a replay.
        self.0
            .requests
            .try_send(request)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => CdpError::Busy,
                mpsc::error::TrySendError::Closed(_) => CdpError::Disconnected,
            })?;
        timeout_at(until, result)
            .await
            .map_err(|_| CdpError::Deadline)?
            .map_err(|_| CdpError::Disconnected)?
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

async fn run(
    mut socket: Socket,
    mut requests: mpsc::Receiver<Request>,
    events: broadcast::Sender<Event>,
    download_events: broadcast::Sender<Event>,
    frame_events: broadcast::Sender<Event>,
    (target_events, response_count): (broadcast::Sender<Event>, Arc<AtomicU64>),
    shutdown: CancellationToken,
) {
    let mut pending = HashMap::<u64, Pending>::new();
    // A transmitted attach may succeed after its caller times out. Keep a
    // separate bounded ledger, never retry it or close unrelated sessions.
    let mut late_attaches = HashMap::<u64, String>::new();
    let mut sequence = 0u64;
    let mut sweep = tokio::time::interval(Duration::from_millis(100));
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = sweep.tick() => {
                let now = Instant::now();
                let expired: Vec<_> = pending.iter()
                    .filter(|(_, entry)| entry.reply.is_closed() || entry.until <= now)
                    .map(|(id, _)| *id).collect();
                for id in expired {
                    if let Some(entry) = pending.remove(&id) {
                        if let Some(target) = entry.attach_target {
                            late_attaches.insert(id, target);
                        }
                        let _ = entry.reply.send(Err(CdpError::Deadline));
                    }
                }
            }
            request = requests.recv() => {
                let Some(request) = request else { break; };
                if request.reply.is_closed() || request.until <= Instant::now() {
                    continue;
                }
                if pending.len() >= MAX_PENDING {
                    let _ = request.reply.send(Err(CdpError::Busy));
                    continue;
                }
                let attach_target = if request.method == "Target.attachToTarget" && request.session_id.is_none() {
                    request.params["targetId"].as_str().filter(|id| safe_id(id)).map(str::to_owned)
                } else { None };
                if let Some(target) = &attach_target {
                    let outstanding = pending.values().filter(|p| p.attach_target.is_some()).count();
                    if late_attaches.len() + outstanding >= MAX_PENDING
                        || late_attaches.values().any(|id| id == target)
                        || pending.values().any(|p| p.attach_target.as_ref() == Some(target)) {
                        let _ = request.reply.send(Err(CdpError::Busy));
                        continue;
                    }
                }
                let Some(id) = sequence.checked_add(1) else { break; };
                sequence = id;
                let mut message = json!({"id":id,"method":request.method,"params":request.params});
                if let Some(session_id) = &request.session_id {
                    message["sessionId"] = json!(session_id);
                }
                let text = message.to_string();
                if text.len() > MAX_MESSAGE {
                    let _ = request.reply.send(Err(CdpError::Protocol));
                    continue;
                }
                let sent = tokio::select! {
                    _ = shutdown.cancelled() => false,
                    result = timeout_at(request.until, socket.send(Message::Text(text.into()))) => matches!(result, Ok(Ok(()))),
                };
                if !sent {
                    let _ = request.reply.send(Err(CdpError::Disconnected));
                    break;
                }
                pending.insert(id,Pending {attach_target,session_id:request.session_id,until:request.until,reply:request.reply});
            }
            incoming = socket.next() => {
                let Some(Ok(message)) = incoming else { break; };
                match message {
                    Message::Text(text) => {
                        let Ok(value) = serde_json::from_str::<Value>(&text) else { break; };
                        if let Some(id) = value.get("id").and_then(Value::as_u64) {
                            if let Some(entry) = pending.remove(&id) {
                                let session = value.get("sessionId").and_then(Value::as_str);
                                let result = if session != entry.session_id.as_deref() {
                                    Err(CdpError::Protocol)
                                } else if let Some(error) = value.get("error") {
                                    Err(CdpError::Rejected(error.get("code").and_then(Value::as_i64).unwrap_or(-1)))
                                } else if let Some(result) = value.get("result") {
                                    Ok(result.clone())
                                } else {
                                    Err(CdpError::Protocol)
                                };
                                // Any correctly correlated reply proves the
                                // shared transport is responding, including
                                // an ordinary renderer-local rejection.
                                if !matches!(&result, Err(CdpError::Protocol)) {
                                    response_count.fetch_add(1, Ordering::Release);
                                }
                                let expired = entry.until <= Instant::now();
                                let cleanup = if entry.attach_target.is_some() && (entry.reply.is_closed() || expired) {
                                    result.as_ref().ok().and_then(|v| v["sessionId"].as_str()).filter(|s| safe_id(s)).map(str::to_owned)
                                } else { None };
                                // Never hand out a session after its deadline
                                // and subsequently detach it from its new owner.
                                let abandoned = entry.reply.send(if expired { Err(CdpError::Deadline) } else { result }).err();
                                let cleanup = cleanup.or_else(|| {
                                    entry.attach_target.as_ref()?;
                                    abandoned?.ok().and_then(|v| v["sessionId"].as_str().filter(|s| safe_id(s)).map(str::to_owned))
                                });
                                if let Some(session_id) = cleanup {
                                    let Some(next) = sequence.checked_add(1) else { break; };
                                    sequence = next;
                                    if !detach_orphan(&mut socket, next, &session_id, &shutdown).await { break; }
                                }
                            } else if late_attaches.remove(&id).is_some()
                                && value.get("sessionId").is_none()
                                && let Some(session_id) = value["result"]["sessionId"].as_str().filter(|s| safe_id(s)) {
                                let Some(next) = sequence.checked_add(1) else { break; };
                                sequence = next;
                                if !detach_orphan(&mut socket, next, session_id, &shutdown).await { break; }
                            }
                        } else if let Some(method) = value.get("method").and_then(Value::as_str) {
                            // Frames have their own bounded queue; a slow
                            // operator must not evict page navigation events.
                            let (destination,limit) = if method=="Page.screencastFrame" {
                                (&frame_events,8*1024*1024)
                            } else if matches!(method, "Browser.downloadWillBegin" | "Browser.downloadProgress") {
                                (&download_events,MAX_EVENT)
                            } else {
                                (&events,MAX_EVENT)
                            };
                            if text.len()>limit { break; }
                            let event = Event {
                                method: method.into(),
                                session_id:value.get("sessionId").and_then(Value::as_str).map(str::to_owned),
                                params:Arc::new(value.get("params").cloned().unwrap_or_else(||json!({}))),
                            };
                            // Isolate low-volume target lifecycle signals from
                            // noisy Network/Runtime event queues.
                            if matches!(method, "Target.detachedFromTarget" | "Target.targetDestroyed" | "Target.targetCrashed" | "Inspector.detached" | "Inspector.targetCrashed") {
                                let _ = target_events.send(event.clone());
                            }
                            let _ = destination.send(event);
                        } else {
                            break;
                        }
                    }
                    Message::Ping(_) | Message::Pong(_) => {
                        // Tungstenite queues the automatic pong. Bound the flush.
                        if !matches!(timeout(Duration::from_secs(2),socket.flush()).await,Ok(Ok(()))) { break; }
                    }
                    Message::Close(_) => break,
                    _ => break,
                }
            }
        }
    }
    for (_, entry) in pending {
        let _ = entry.reply.send(Err(CdpError::Disconnected));
    }
    while let Ok(request) = requests.try_recv() {
        let _ = request.reply.send(Err(CdpError::Disconnected));
    }
    // Dropping the socket is enough to detach our CDP client. Never issue
    // Browser.close: Chromium and its profile belong to Dependencies.
    let _ = timeout(Duration::from_secs(1), socket.close(None)).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discovery_cannot_select_another_authority() {
        let endpoint = Endpoint::parse("https://chromium.example:9222").unwrap();
        assert_eq!(
            endpoint
                .browser_ws("ws://127.0.0.1:9224/devtools/browser/abc-123")
                .unwrap()
                .as_str(),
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
        for bad in [
            "file:///tmp/x",
            "http://u:p@chromium",
            "http://chromium/path",
            "http://chromium?x=1",
        ] {
            assert!(Endpoint::parse(bad).is_err(), "{bad}");
        }
        assert!(endpoint.page_ws("../browser/abc").is_err());
    }
}
