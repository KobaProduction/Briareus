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
    if let Ok(Some(Ok(message))) = tokio::time::timeout(Duration::from_secs(1), peer.next()).await {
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
