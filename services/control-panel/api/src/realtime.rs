//! Authenticated WebSocket topics and the browser's fixed private relay.
use crate::{
    admin::{AdminState, identity_error},
    admin_hands::browser_value,
    events::{Envelope, TOPICS},
    identity::Principal,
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
use std::{collections::BTreeSet, time::Duration};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{self, client::IntoClientRequest},
};
pub fn routes(s: AdminState) -> Router {
    Router::new()
        .route("/admin/api/realtime", get(realtime))
        .route("/admin/api/browser/cdp/page/{target_id}", get(cdp))
        .route("/admin/api/browser/operator/ws", get(operator))
        .with_state(s)
}

async fn realtime(
    State(s): State<AdminState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let principal = match s.identity.websocket_principal(&headers).await {
        Ok(p) => p,
        Err(e) => return identity_error(e),
    };
    ws.protocols(["briareus.v1"])
        .max_message_size(65536)
        .max_frame_size(65536)
        .on_upgrade(move |socket| connection(socket, s, principal))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    #[serde(rename = "type")]
    kind: CommandKind,
    topics: Option<Topics>,
    #[serde(default)]
    topic: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum CommandKind {
    Subscribe,
    Unsubscribe,
    Ping,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Topics {
    One(String),
    Many(Vec<String>),
}
impl Command {
    fn requested(self) -> Vec<String> {
        match self.topics {
            Some(Topics::One(s)) => vec![s],
            Some(Topics::Many(v)) => v,
            None if !self.topic.is_empty() => vec![self.topic],
            None => vec![],
        }
    }
}
async fn send(socket: &mut WebSocket, p: &Principal, v: Value) -> bool {
    if !p.is_active() {
        return false;
    }
    tokio::time::timeout(
        Duration::from_secs(5),
        socket.send(Message::Text(v.to_string().into())),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}
async fn close(socket: &mut WebSocket, code: u16) {
    let _ = tokio::time::timeout(
        Duration::from_secs(2),
        socket.send(Message::Close(Some(CloseFrame {
            code,
            reason: "".into(),
        }))),
    )
    .await;
}
async fn snapshot(s: &AdminState, topic: &str) -> Option<Envelope> {
    // Fan out the API's one node-wide Gateway read. A new browser must never
    // issue its own Gateway audit request on subscription/reconnect.
    if matches!(topic, "gateway.calls" | "system.metrics" | "appium.health") {
        return s.core.events.snapshot(topic).await;
    }
    let value = match topic {
        "browser.sessions" => match crate::playwright_admin::read(&s.core.token).await {
            Ok(configuration) => json!({"revision":configuration.revision}),
            Err(_) => json!({"available":false}),
        },
        "browser.runtime" => browser_value(s)
            .await
            .unwrap_or_else(|_| json!({"available":false,"error":"browser unavailable"})),
        _ => s.core.events.snapshot(topic).await?.data,
    };
    (!value.is_null()).then(|| Envelope::new(topic, "snapshot", value))
}
struct RealtimeSession<'a> {
    state: &'a AdminState,
    principal: &'a Principal,
    topics: BTreeSet<String>,
}

fn remaining_seconds(p: &Principal) -> u64 {
    (p.expires_at - chrono::Utc::now().timestamp()).max(0) as u64
}

impl RealtimeSession<'_> {
    async fn ready(&self, socket: &mut WebSocket) -> bool {
        send(
            socket,
            self.principal,
            json!({"version":1,"type":"ready","topics":TOPICS}),
        )
        .await
    }

    async fn message(
        &mut self,
        socket: &mut WebSocket,
        message: Option<Result<Message, axum::Error>>,
    ) -> bool {
        match message {
            Some(Ok(Message::Text(raw))) => match serde_json::from_str::<Command>(&raw) {
                Ok(cmd) => self.command(socket, cmd).await,
                Err(_) => true,
            },
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => false,
            _ => true,
        }
    }

    async fn command(&mut self, socket: &mut WebSocket, cmd: Command) -> bool {
        if matches!(cmd.kind, CommandKind::Ping) {
            return send(socket, self.principal, json!({"version":1,"type":"pong"})).await;
        }
        let subscribe = matches!(cmd.kind, CommandKind::Subscribe);
        let requested = cmd
            .requested()
            .into_iter()
            .map(|s| s.trim().to_owned())
            .collect::<Vec<_>>();
        if !Self::valid_topics(&requested) {
            return self.invalid_topic(socket).await;
        }
        self.update_topics(&requested, subscribe);
        if !self.acknowledge_topics(socket, subscribe).await {
            return false;
        }
        !subscribe || self.send_snapshots(socket, &requested).await
    }

    fn valid_topics(requested: &[String]) -> bool {
        requested.len() <= 32 && requested.iter().all(|t| TOPICS.contains(&t.as_str()))
    }

    async fn invalid_topic(&self, socket: &mut WebSocket) -> bool {
        send(socket, self.principal, json!({"version":1,"type":"error","code":"invalid_topic","message":"unsupported realtime topic"})).await
    }

    fn update_topics(&mut self, requested: &[String], subscribe: bool) {
        for topic in requested {
            if subscribe {
                self.topics.insert(topic.clone());
            } else {
                self.topics.remove(topic);
            }
        }
    }

    async fn acknowledge_topics(&self, socket: &mut WebSocket, subscribe: bool) -> bool {
        let kind = if subscribe {
            "subscribed"
        } else {
            "unsubscribed"
        };
        send(
            socket,
            self.principal,
            json!({"version":1,"type":kind,"topics":self.topics}),
        )
        .await
    }

    async fn send_snapshots(&self, socket: &mut WebSocket, requested: &[String]) -> bool {
        for topic in requested {
            if !self.send_snapshot(socket, topic).await {
                return false;
            }
        }
        true
    }

    async fn send_snapshot(&self, socket: &mut WebSocket, topic: &str) -> bool {
        // Snapshot retrieval cannot outlive an authenticated session.
        let remaining = remaining_seconds(self.principal);
        if remaining > 0
            && self.deliver_snapshot(socket, topic, remaining).await
            && self.principal.is_active()
        {
            return true;
        }
        close(socket, 4401).await;
        false
    }

    async fn deliver_snapshot(&self, socket: &mut WebSocket, topic: &str, remaining: u64) -> bool {
        let result = tokio::time::timeout(
            Duration::from_secs(remaining.min(30)),
            snapshot(self.state, topic),
        )
        .await;
        match result {
            Ok(Some(value)) => send(socket, self.principal, json!(value)).await,
            _ => true,
        }
    }

    async fn run(
        &mut self,
        socket: &mut WebSocket,
        rx: &mut tokio::sync::broadcast::Receiver<Envelope>,
    ) {
        let mut expiry = tokio::time::interval(Duration::from_secs(1));
        loop {
            if !self.principal.is_active() {
                close(socket, 4401).await;
                return;
            }
            let keep_open = tokio::select! {
                _ = expiry.tick() => true,
                msg = socket.recv() => self.message(socket, msg).await,
                event = rx.recv() => self.event(socket, event).await,
            };
            if !keep_open {
                break;
            }
        }
    }

    async fn event(
        &self,
        socket: &mut WebSocket,
        event: Result<Envelope, tokio::sync::broadcast::error::RecvError>,
    ) -> bool {
        match event {
            Ok(v) if self.topics.contains(&v.topic) => send(socket, self.principal, json!(v)).await,
            Ok(_) => true,
            // A lagged receiver cannot claim a complete journal.
            // Reconnect forces authoritative topic snapshots.
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                close(socket, 1013).await;
                false
            }
            Err(_) => false,
        }
    }
}

async fn connection(mut socket: WebSocket, s: AdminState, p: Principal) {
    let mut rx = s.core.events.subscribe();
    let mut session = RealtimeSession {
        state: &s,
        principal: &p,
        topics: BTreeSet::new(),
    };
    if session.ready(&mut socket).await {
        session.run(&mut socket, &mut rx).await;
    }
}
async fn cdp(
    State(s): State<AdminState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if id.is_empty()
        || id.len() > 255
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return axum::http::StatusCode::BAD_REQUEST.into_response();
    }
    relay(s, headers, ws, format!("/cdp/page/{id}")).await
}
async fn operator(
    State(s): State<AdminState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    relay(s, headers, ws, "/operator/ws".into()).await
}
fn relay_request(
    s: &AdminState,
    path: &str,
) -> Result<tungstenite::handshake::client::Request, axum::http::StatusCode> {
    use axum::http::StatusCode;
    let mut request = format!("ws://playwright-mcp-hand:8000{path}")
        .into_client_request()
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let header = s
        .core
        .token
        .header()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    request.headers_mut().insert("authorization", header);
    Ok(request)
}

async fn connect_relay(
    s: &AdminState,
    p: &Principal,
    path: &str,
) -> Result<Upstream, axum::http::StatusCode> {
    use axum::http::StatusCode;
    if !s.hands.connected("playwright").await {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let request = relay_request(s, path)?;
    let remaining = remaining_seconds(p);
    match tokio::time::timeout(
        Duration::from_secs(remaining.min(10)),
        connect_async(request),
    )
    .await
    {
        Ok(Ok((socket, _))) => Ok(socket),
        _ => Err(StatusCode::BAD_GATEWAY),
    }
}

async fn relay(s: AdminState, headers: HeaderMap, ws: WebSocketUpgrade, path: String) -> Response {
    let p = match s.identity.websocket_principal(&headers).await {
        Ok(p) => p,
        Err(e) => return identity_error(e),
    };
    let upstream = match connect_relay(&s, &p, &path).await {
        Ok(socket) => socket,
        Err(status) => return status.into_response(),
    };
    if !p.is_active() {
        return axum::http::StatusCode::UNAUTHORIZED.into_response();
    }
    ws.protocols(["briareus.v1"])
        .max_message_size(16 * 1024 * 1024)
        .max_frame_size(16 * 1024 * 1024)
        .on_upgrade(move |socket| relay_pair(socket, upstream, p))
}

type Upstream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

type UpstreamSend = futures_util::stream::SplitSink<Upstream, tungstenite::Message>;
type DownstreamSend = futures_util::stream::SplitSink<WebSocket, Message>;

async fn relay_send<S, M>(sink: &mut S, p: &Principal, message: M) -> bool
where
    S: futures_util::Sink<M> + Unpin,
{
    p.is_active()
        && tokio::time::timeout(Duration::from_secs(5), sink.send(message))
            .await
            .is_ok_and(|r| r.is_ok())
}

async fn forward_upstream(
    sink: &mut UpstreamSend,
    p: &Principal,
    message: Option<Result<Message, axum::Error>>,
) -> bool {
    let msg = match message {
        Some(Ok(Message::Text(v))) => tungstenite::Message::Text(v.to_string().into()),
        Some(Ok(Message::Binary(v))) => tungstenite::Message::Binary(v),
        Some(Ok(Message::Ping(v))) => tungstenite::Message::Ping(v),
        Some(Ok(Message::Pong(v))) => tungstenite::Message::Pong(v),
        _ => return false,
    };
    relay_send(sink, p, msg).await
}

async fn forward_downstream(
    sink: &mut DownstreamSend,
    p: &Principal,
    message: Option<Result<tungstenite::Message, tungstenite::Error>>,
) -> bool {
    let msg = match message {
        Some(Ok(tungstenite::Message::Text(v))) => Message::Text(v.to_string().into()),
        Some(Ok(tungstenite::Message::Binary(v))) => Message::Binary(v),
        Some(Ok(tungstenite::Message::Ping(v))) => Message::Ping(v),
        Some(Ok(tungstenite::Message::Pong(v))) => Message::Pong(v),
        Some(Ok(tungstenite::Message::Frame(_))) => return true,
        _ => return false,
    };
    relay_send(sink, p, msg).await
}

async fn finish_relay(
    downstream_send: &mut DownstreamSend,
    upstream_send: &mut UpstreamSend,
    p: &Principal,
) {
    if !p.is_active() {
        let _ = tokio::time::timeout(
            Duration::from_secs(2),
            downstream_send.send(Message::Close(Some(CloseFrame {
                code: 4401,
                reason: "".into(),
            }))),
        )
        .await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), upstream_send.close()).await;
}

async fn relay_pair(socket: WebSocket, upstream: Upstream, p: Principal) {
    let (mut downstream_send, mut downstream_recv) = socket.split();
    let (mut upstream_send, mut upstream_recv) = upstream.split();
    let mut expiry = tokio::time::interval(Duration::from_millis(250));
    while p.is_active() {
        let keep_open = tokio::select! {
            _ = expiry.tick() => true,
            message = downstream_recv.next() => forward_upstream(&mut upstream_send, &p, message).await,
            message = upstream_recv.next() => forward_downstream(&mut downstream_send, &p, message).await,
        };
        if !keep_open {
            break;
        }
    }
    finish_relay(&mut downstream_send, &mut upstream_send, &p).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    type FixturePeer = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    async fn upstream_fixture(listener: tokio::net::TcpListener) -> FixturePeer {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
        let first = socket.next().await.unwrap().unwrap();
        assert_eq!(first.to_text().unwrap(), "fixture-command");
        socket
            .send(tungstenite::Message::Text("fixture-response".into()))
            .await
            .unwrap();
        socket
    }

    fn fixture_principal() -> Principal {
        serde_json::from_value(json!({"version":1,"node_id":"fixture","subject":"fixture","username":"fixture","display_name":"fixture","roles":["fixture"],"expires_at":chrono::Utc::now().timestamp()+3,"client_id":"fixture","scopes":[]})).unwrap()
    }

    fn relay_fixture_router(upstream: Upstream, p: Principal) -> Router {
        let state = std::sync::Arc::new(tokio::sync::Mutex::new(Some(upstream)));
        Router::new().route(
            "/",
            get(move |ws: WebSocketUpgrade| {
                let state = state.clone();
                let p = p.clone();
                async move {
                    let upstream = state.lock().await.take().unwrap();
                    ws.on_upgrade(move |socket| relay_pair(socket, upstream, p))
                }
            }),
        )
    }

    async fn assert_active_relay(client: &mut Upstream) {
        client
            .send(tungstenite::Message::Text("fixture-command".into()))
            .await
            .unwrap();
        assert_eq!(
            client.next().await.unwrap().unwrap().to_text().unwrap(),
            "fixture-response"
        );
    }

    async fn assert_expired_relay(client: &mut Upstream, peer: &mut FixturePeer) {
        let close = tokio::time::timeout(Duration::from_secs(6), client.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(close,tungstenite::Message::Close(Some(f)) if u16::from(f.code)==4401));
        let _ = client
            .send(tungstenite::Message::Text("late-command".into()))
            .await;
        let _ = peer
            .send(tungstenite::Message::Text("late-event".into()))
            .await;
        if let Ok(Some(Ok(message))) =
            tokio::time::timeout(Duration::from_secs(1), peer.next()).await
        {
            assert!(matches!(message, tungstenite::Message::Close(_)));
        }
    }

    #[tokio::test]
    async fn relay_blocks_both_directions_after_expiry() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let upstream = tokio::spawn(upstream_fixture(listener));
        let (upstream_client, _) = connect_async(format!("ws://{address}")).await.unwrap();
        let router = relay_fixture_router(upstream_client, fixture_principal());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (mut client, _) = connect_async(format!("ws://{address}")).await.unwrap();
        assert_active_relay(&mut client).await;
        let mut peer = upstream.await.unwrap();
        assert_expired_relay(&mut client, &mut peer).await;
        server.abort();
    }
}
