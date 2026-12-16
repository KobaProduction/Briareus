//! Exercise independent authenticated sockets against disposable native API state.
use super::*;
use futures_util::stream;
use std::time::Instant;

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn subscribe_calls(f: &Fixture) -> Socket {
    let mut ws = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut ws).await["type"], "ready");
    ws.send(Message::Text(
        json!({"type":"subscribe","topics":["gateway.calls"]})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let ack = read_ws(&mut ws).await;
    assert_eq!(ack["type"], "subscribed");
    assert_eq!(ack["topics"], json!(["gateway.calls"]));
    let snapshot = read_ws(&mut ws).await;
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(snapshot["topic"], "gateway.calls");
    assert!(snapshot["data"]["records"].is_array());
    ws
}

async fn publish_call(f: &Fixture, tool: &str) {
    f.publish_gateway_call(tool).await;
}

async fn expect_call(ws: &mut Socket, tool: &str) -> String {
    let event = read_ws(ws).await;
    assert_eq!(event["topic"], "gateway.calls");
    assert_eq!(event["type"], "snapshot");
    let records = event["data"]["records"].as_array().unwrap();
    assert!(records.iter().any(|r| r["tool"] == tool));
    event["event_id"].as_str().unwrap().to_owned()
}

async fn ping(ws: &mut Socket) {
    ws.send(Message::Text(r#"{"type":"ping"}"#.into()))
        .await
        .unwrap();
    assert_eq!(read_ws(ws).await["type"], "pong");
}

async fn open_subscribers(fixture: &Fixture, count: usize) -> Vec<Socket> {
    // Bound the admission burst and retain every socket concurrently.
    let sockets = stream::iter(0..count)
        .map(|_| subscribe_calls(fixture))
        .buffer_unordered(10)
        .collect::<Vec<_>>()
        .await;
    assert_eq!(sockets.len(), count);
    sockets
}

async fn assert_one_fanout_id(sockets: &mut [Socket], tool: &str, count: usize) {
    let ids = stream::iter(sockets.iter_mut())
        .map(|socket| expect_call(socket, tool))
        .buffer_unordered(count)
        .collect::<Vec<_>>()
        .await;
    assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), 1);
}

async fn publish_unrelated_fanout(fixture: &Fixture) {
    fixture
        .admin
        .core
        .events
        .publish(
            "system.notifications",
            "fixture",
            json!({"message":"not subscribed"}),
        )
        .await;
}

async fn publish_first_fanout(
    fixture: &Fixture,
    sockets: &mut [Socket],
    count: usize,
) -> std::time::Duration {
    let started = Instant::now();
    publish_unrelated_fanout(fixture).await;
    publish_call(fixture, "fanout_first").await;
    assert_one_fanout_id(sockets, "fanout_first", count).await;
    let elapsed = started.elapsed();
    // A pong after the event also detects duplicate deliveries.
    stream::iter(sockets.iter_mut())
        .for_each_concurrent(count, ping)
        .await;
    elapsed
}

async fn unsubscribe_one(sockets: &mut Vec<Socket>) -> Socket {
    let mut removed = sockets.pop().unwrap();
    removed
        .send(Message::Text(
            r#"{"type":"unsubscribe","topics":["gateway.calls"]}"#.into(),
        ))
        .await
        .unwrap();
    let ack = read_ws(&mut removed).await;
    assert_eq!(ack["type"], "unsubscribed");
    assert_eq!(ack["topics"], json!([]));
    removed
}

async fn verify_unsubscribe_isolation(
    fixture: &Fixture,
    sockets: &mut [Socket],
    removed: &mut Socket,
    count: usize,
) {
    publish_call(fixture, "fanout_second").await;
    assert_one_fanout_id(sockets, "fanout_second", count).await;
    ping(removed).await;
    removed.close(None).await.unwrap();
}

async fn assert_authoritative_fanout_reconnect(fixture: &Fixture) {
    let mut recovered = fixture.ws(TOKEN).await;
    assert_eq!(read_ws(&mut recovered).await["type"], "ready");
    recovered
        .send(Message::Text(
            r#"{"type":"subscribe","topics":["gateway.calls"]}"#.into(),
        ))
        .await
        .unwrap();
    assert_eq!(read_ws(&mut recovered).await["type"], "subscribed");
    let snapshot = read_ws(&mut recovered).await;
    assert_eq!(snapshot["type"], "snapshot");
    let records = snapshot["data"]["records"].as_array().unwrap();
    for tool in ["fanout_first", "fanout_second"] {
        assert_eq!(
            records.iter().filter(|event| event["tool"] == tool).count(),
            1
        );
    }
}

async fn exercise_fanout(count: usize) {
    let fixture = Fixture::start_with_gateway().await;
    let admitted_at = Instant::now();
    let mut sockets = open_subscribers(&fixture, count).await;
    let admission = admitted_at.elapsed();
    let fanout = publish_first_fanout(&fixture, &mut sockets, count).await;
    let mut removed = unsubscribe_one(&mut sockets).await;
    verify_unsubscribe_isolation(&fixture, &mut sockets, &mut removed, count).await;
    assert_authoritative_fanout_reconnect(&fixture).await;
    drop(sockets);
    fixture.db.close().await;
    eprintln!(
        "fanout {count}: all admitted in {}ms; first event to {count}/{count} in {}ms; unsubscribe and reconnect verified",
        admission.as_millis(),
        fanout.as_millis()
    );
}

#[tokio::test]
async fn twenty_and_one_hundred_authenticated_subscribers() {
    exercise_fanout(20).await;
    exercise_fanout(100).await;
}
