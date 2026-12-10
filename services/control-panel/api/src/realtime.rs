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
        "mcp.calls" => serde_json::to_value(s.core.audit.recent(100).await.ok()?).ok()?,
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
async fn connection(mut socket: WebSocket, s: AdminState, p: Principal) {
    let mut rx = s.core.events.subscribe();
    let mut topics = BTreeSet::<String>::new();
    if !send(
        &mut socket,
        &p,
        json!({"version":1,"type":"ready","topics":TOPICS}),
    )
    .await
    {
        return;
    }
    let mut expiry = tokio::time::interval(Duration::from_secs(1));
    loop {
        if !p.is_active() {
            close(&mut socket, 4401).await;
            return;
        }
        tokio::select! {
            _=expiry.tick()=>{},
            msg=socket.recv()=>{
                match msg{
                    Some(Ok(Message::Text(raw)))=>{
                        let Ok(cmd)=serde_json::from_str::<Command>(&raw)else{continue;};
                        if matches!(cmd.kind,CommandKind::Ping){
                            if !send(&mut socket,&p,json!({"version":1,"type":"pong"})).await{break;}
                            continue;
                        }
                        let subscribe=matches!(cmd.kind,CommandKind::Subscribe);
                        let requested=cmd.requested().into_iter().map(|s|s.trim().to_owned()).collect::<Vec<_>>();
                        if requested.len()>32||requested.iter().any(|t|!TOPICS.contains(&t.as_str())){
                            if !send(&mut socket,&p,json!({"version":1,"type":"error","code":"invalid_topic","message":"unsupported realtime topic"})).await{break;}
                            continue;
                        }
                        for topic in &requested{if subscribe{topics.insert(topic.clone());}else{topics.remove(topic);}}
                        if !send(&mut socket,&p,json!({"version":1,"type":if subscribe{"subscribed"}else{"unsubscribed"},"topics":topics})).await{break;}
                        if subscribe{
                            for topic in requested{
                                // Snapshot retrieval cannot outlive an authenticated session.
                                let remaining=(p.expires_at-chrono::Utc::now().timestamp()).max(0) as u64;
                                if remaining==0{close(&mut socket,4401).await;return;}
                                if let Ok(Some(v))=tokio::time::timeout(Duration::from_secs(remaining.min(30)),snapshot(&s,&topic)).await
                                    && !send(&mut socket,&p,json!(v)).await{close(&mut socket,4401).await;return;}
                                if !p.is_active(){close(&mut socket,4401).await;return;}
                            }
                        }
                    }
                    Some(Ok(Message::Close(_)))|Some(Err(_))|None=>break,
                    _=>{},
                }
            },
            event=rx.recv()=>{
                match event{
                    Ok(v) if topics.contains(&v.topic)=>if !send(&mut socket,&p,json!(v)).await{break;},
                    Ok(_)=>{},
                    // A receiver that fell behind cannot claim a complete
                    // journal. Reconnect forces authoritative topic snapshots.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>{
                        close(&mut socket,1013).await;
                        break;
                    },
                    Err(_)=>break,
                }
            }
        }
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
async fn relay(s: AdminState, headers: HeaderMap, ws: WebSocketUpgrade, path: String) -> Response {
    let p = match s.identity.websocket_principal(&headers).await {
        Ok(p) => p,
        Err(e) => return identity_error(e),
    };
    if !s.hands.connected("playwright").await {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let mut request = match format!("ws://playwright-mcp-hand:8000{path}").into_client_request() {
        Ok(r) => r,
        Err(_) => return axum::http::StatusCode::BAD_GATEWAY.into_response(),
    };
    let Ok(header) = s.core.token.header() else {
        return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    request.headers_mut().insert("authorization", header);
    let remaining = (p.expires_at - chrono::Utc::now().timestamp()).max(0) as u64;
    let upstream = match tokio::time::timeout(
        Duration::from_secs(remaining.min(10)),
        connect_async(request),
    )
    .await
    {
        Ok(Ok((socket, _))) => socket,
        _ => return axum::http::StatusCode::BAD_GATEWAY.into_response(),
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

async fn relay_pair(socket: WebSocket, upstream: Upstream, p: Principal) {
    let (mut downstream_send, mut downstream_recv) = socket.split();
    let (mut upstream_send, mut upstream_recv) = upstream.split();
    let mut expiry = tokio::time::interval(Duration::from_millis(250));
    loop {
        if !p.is_active() {
            break;
        }
        tokio::select! {
            _=expiry.tick()=>{},
            message=downstream_recv.next()=>{
                let msg=match message{
                    Some(Ok(Message::Text(v)))=>tungstenite::Message::Text(v.to_string().into()),
                    Some(Ok(Message::Binary(v)))=>tungstenite::Message::Binary(v),
                    Some(Ok(Message::Ping(v)))=>tungstenite::Message::Ping(v),
                    Some(Ok(Message::Pong(v)))=>tungstenite::Message::Pong(v),
                    _=>break,
                };
                if !p.is_active()||!tokio::time::timeout(Duration::from_secs(5),upstream_send.send(msg)).await.is_ok_and(|r|r.is_ok()){break;}
            },
            message=upstream_recv.next()=>{
                let msg=match message{
                    Some(Ok(tungstenite::Message::Text(v)))=>Message::Text(v.to_string().into()),
                    Some(Ok(tungstenite::Message::Binary(v)))=>Message::Binary(v),
                    Some(Ok(tungstenite::Message::Ping(v)))=>Message::Ping(v),
                    Some(Ok(tungstenite::Message::Pong(v)))=>Message::Pong(v),
                    Some(Ok(tungstenite::Message::Frame(_)))=>continue,
                    _=>break,
                };
                if !p.is_active()||!tokio::time::timeout(Duration::from_secs(5),downstream_send.send(msg)).await.is_ok_and(|r|r.is_ok()){break;}
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn relay_blocks_both_directions_after_expiry() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
            let first = socket.next().await.unwrap().unwrap();
            assert_eq!(first.to_text().unwrap(), "fixture-command");
            socket
                .send(tungstenite::Message::Text("fixture-response".into()))
                .await
                .unwrap();
            socket
        });
        let (upstream_client, _) = connect_async(format!("ws://{address}")).await.unwrap();
        let state = std::sync::Arc::new(tokio::sync::Mutex::new(Some(upstream_client)));
        let p:Principal=serde_json::from_value(json!({"version":1,"node_id":"fixture","subject":"fixture","username":"fixture","display_name":"fixture","roles":["fixture"],"expires_at":chrono::Utc::now().timestamp()+3,"client_id":"fixture","scopes":[]})).unwrap();
        let router = Router::new().route(
            "/",
            get(move |ws: WebSocketUpgrade| {
                let state = state.clone();
                let p = p.clone();
                async move {
                    let upstream = state.lock().await.take().unwrap();
                    ws.on_upgrade(move |socket| relay_pair(socket, upstream, p))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (mut client, _) = connect_async(format!("ws://{address}")).await.unwrap();
        client
            .send(tungstenite::Message::Text("fixture-command".into()))
            .await
            .unwrap();
        assert_eq!(
            client.next().await.unwrap().unwrap().to_text().unwrap(),
            "fixture-response"
        );
        let mut peer = upstream.await.unwrap();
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
        server.abort();
    }
}
