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
        json!({"type":"subscribe","topics":["mcp.calls"]})
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let ack = read_ws(&mut ws).await;
    assert_eq!(ack["type"], "subscribed");
    assert_eq!(ack["topics"], json!(["mcp.calls"]));
    let snapshot = read_ws(&mut ws).await;
    assert_eq!(snapshot["type"], "snapshot");
    assert_eq!(snapshot["topic"], "mcp.calls");
    assert!(snapshot["data"]["events"].is_array());
    ws
}

async fn publish_call(f: &Fixture, tool: &str) {
    let response = f
        .http
        .post(format!("{}/internal/events", f.base))
        .bearer_auth(SERVICE)
        .json(&json!({"module":"fixture","tool":tool,"status":"success","duration_ms":0.1}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

async fn expect_call(ws: &mut Socket, tool: &str) -> String {
    let event = read_ws(ws).await;
    assert_eq!(event["topic"], "mcp.calls");
    assert_eq!(event["type"], "batch");
    let records = event["data"]["events"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["tool"], tool);
    event["event_id"].as_str().unwrap().to_owned()
}

async fn ping(ws: &mut Socket) {
    ws.send(Message::Text(r#"{"type":"ping"}"#.into()))
        .await
        .unwrap();
    assert_eq!(read_ws(ws).await["type"], "pong");
}

async fn exercise_fanout(count: usize) {
    let f = Fixture::start().await;
    let started = Instant::now();
    // Bound the admission burst, then retain every connection concurrently.
    let mut sockets = stream::iter(0..count)
        .map(|_| subscribe_calls(&f))
        .buffer_unordered(10)
        .collect::<Vec<_>>()
        .await;
    assert_eq!(sockets.len(), count);
    let admitted = started.elapsed();
    let delivered = Instant::now();
    f.admin
        .core
        .events
        .publish(
            "system.notifications",
            "fixture",
            json!({"message":"not subscribed"}),
        )
        .await;
    publish_call(&f, "fanout_first").await;
    let ids = stream::iter(sockets.iter_mut())
        .map(|ws| expect_call(ws, "fanout_first"))
        .buffer_unordered(count)
        .collect::<Vec<_>>()
        .await;
    assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), 1);
    let fanout = delivered.elapsed();
    // A pong after the event also detects duplicate deliveries.
    stream::iter(sockets.iter_mut())
        .for_each_concurrent(count, ping)
        .await;

    let mut removed = sockets.pop().unwrap();
    removed
        .send(Message::Text(
            r#"{"type":"unsubscribe","topics":["mcp.calls"]}"#.into(),
        ))
        .await
        .unwrap();
    let ack = read_ws(&mut removed).await;
    assert_eq!(ack["type"], "unsubscribed");
    assert_eq!(ack["topics"], json!([]));
    publish_call(&f, "fanout_second").await;
    let ids = stream::iter(sockets.iter_mut())
        .map(|ws| expect_call(ws, "fanout_second"))
        .buffer_unordered(count)
        .collect::<Vec<_>>()
        .await;
    assert_eq!(ids.len(), count - 1);
    assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), 1);
    ping(&mut removed).await;
    removed.close(None).await.unwrap();

    let mut recovered = f.ws(TOKEN).await;
    assert_eq!(read_ws(&mut recovered).await["type"], "ready");
    recovered
        .send(Message::Text(
            r#"{"type":"subscribe","topics":["mcp.calls"]}"#.into(),
        ))
        .await
        .unwrap();
    assert_eq!(read_ws(&mut recovered).await["type"], "subscribed");
    let snapshot = read_ws(&mut recovered).await;
    assert_eq!(snapshot["type"], "snapshot");
    let records = snapshot["data"]["events"].as_array().unwrap();
    for tool in ["fanout_first", "fanout_second"] {
        assert_eq!(
            records.iter().filter(|event| event["tool"] == tool).count(),
            1
        );
    }
    drop(recovered);
    drop(sockets);
    f.db.close().await;
    eprintln!(
        "fanout {count}: all admitted in {}ms; first event to {count}/{count} in {}ms; unsubscribe and reconnect verified",
        admitted.as_millis(),
        fanout.as_millis()
    );
}

#[tokio::test]
async fn twenty_and_one_hundred_authenticated_subscribers() {
    exercise_fanout(20).await;
    exercise_fanout(100).await;
}
