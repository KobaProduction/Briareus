#[tokio::test]
async fn scheduler_subscription_reports_loss_and_recovery() {
    let events = super::Events::local();
    let mut rx = events.subscribe();
    assert!(!events.scheduler_online());
    for online in [true, false, true] {
        events.scheduler_status(online).await;
        let event = rx.try_recv().unwrap();
        assert_eq!(event.topic, "scheduler.jobs");
        assert_eq!(event.data["available"], online);
        assert_eq!(events.scheduler_online(), online);
        events.scheduler_status(online).await;
        assert!(rx.try_recv().is_err());
    }
}
use super::*;

async fn expire_gateway_snapshot(bus: &Events) {
    bus.snapshots
        .lock()
        .await
        .get_mut("gateway.calls")
        .unwrap()
        .0 = Instant::now() - Duration::from_secs(61);
}

#[tokio::test]
async fn unchanged_gateway_read_renews_cached_snapshot_without_broadcast() {
    let bus = Events::local();
    bus.publish(
        "gateway.calls",
        "snapshot",
        serde_json::json!({"version":1}),
    )
    .await;
    let mut subscriber = bus.subscribe();
    expire_gateway_snapshot(&bus).await;
    assert!(bus.snapshot("gateway.calls").await.is_none());
    bus.refresh_gateway_snapshot().await;
    assert_eq!(
        bus.snapshot("gateway.calls").await.unwrap().data["version"],
        1
    );
    assert!(subscriber.try_recv().is_err());
}

#[tokio::test]
async fn unavailable_gateway_snapshot_is_not_renewed() {
    let bus = Events::local();
    bus.publish(
        "gateway.calls",
        "unavailable",
        serde_json::json!({"code":"gateway_audit_unavailable"}),
    )
    .await;
    let mut subscriber = bus.subscribe();
    let _ = subscriber.try_recv();
    expire_gateway_snapshot(&bus).await;
    bus.refresh_gateway_snapshot().await;
    assert!(bus.snapshot("gateway.calls").await.is_none());
    assert!(subscriber.try_recv().is_err());
}
#[test]
fn hand_change_contract_rejects_untrusted_messages() {
    let good =
        serde_json::json!({"version":1,"kind":"created","revision":7,"session_id":"bs_test"})
            .to_string();
    let event = Events::playwright_change(good.as_bytes()).unwrap();
    assert_eq!(event.topic, "browser.sessions");
    assert_eq!(event.kind, "changed");
    assert_eq!(event.data["revision"], 7);
    for bad in [
        serde_json::json!({"version":9,"kind":"created","revision":7,"session_id":"bs_test"}),
        serde_json::json!({"version":1,"kind":"x","revision":7,"session_id":"bs_test"}),
        serde_json::json!({"version":1,"kind":"created","revision":7,"session_id":"../../private"}),
        serde_json::json!({"version":1,"kind":"created","revision":0,"session_id":null}),
        serde_json::json!({"version":1,"kind":"created","revision":7,"session_id":null,"secret":"x"}),
    ] {
        assert!(Events::playwright_change(bad.to_string().as_bytes()).is_none());
    }
}
async fn assert_gateway_snapshot(bus: &Events, rx: &mut broadcast::Receiver<Envelope>) {
    let recent = serde_json::json!({"version":1,"records":[],"total_calls":143,"limit":100});
    bus.publish("gateway.calls", "snapshot", recent.clone())
        .await;
    let emitted = rx.recv().await.unwrap();
    assert_eq!(emitted.topic, "gateway.calls");
    assert_eq!(emitted.kind, "snapshot");
    assert_eq!(emitted.data, recent);
    assert_eq!(bus.snapshot("gateway.calls").await.unwrap().data, recent);
}

async fn assert_gateway_unavailable(bus: &Events, rx: &mut broadcast::Receiver<Envelope>) {
    bus.publish(
        "gateway.calls",
        "unavailable",
        serde_json::json!({"code":"gateway_audit_unavailable"}),
    )
    .await;
    let unavailable = rx.recv().await.unwrap();
    assert_eq!(unavailable.kind, "unavailable");
    assert_eq!(unavailable.data["code"], "gateway_audit_unavailable");
    assert_eq!(
        bus.snapshot("gateway.calls").await.unwrap().kind,
        "unavailable"
    );
}

#[tokio::test]
async fn gateway_activity_snapshot_is_versioned_and_separate_from_legacy_audit() {
    let bus = Events::local();
    let mut rx = bus.subscribe();
    assert_gateway_snapshot(&bus, &mut rx).await;
    assert_gateway_unavailable(&bus, &mut rx).await;
}

async fn assert_fanout_wire(bus: &Events, rx: &mut broadcast::Receiver<Envelope>) {
    let payload = serde_json::json!({"events":[],"count":0});
    bus.publish("gateway.calls", "batch", payload.clone()).await;
    let e = rx.recv().await.unwrap();
    assert_eq!(e.data, payload);
    assert_eq!(
        serde_json::to_value(&e).unwrap().as_object().unwrap().len(),
        6
    );
    assert_eq!(
        bus.snapshot("gateway.calls").await.unwrap().event_id,
        e.event_id
    );
}

#[tokio::test]
async fn fanout_rejects_invalid_envelopes_and_preserves_wire() {
    let bus = Events::local();
    let mut rx = bus.subscribe();
    bus.publish("invalid", "batch", serde_json::json!({})).await;
    bus.publish("gateway.calls", "BAD", serde_json::json!({}))
        .await;
    assert!(rx.try_recv().is_err());
    assert_fanout_wire(&bus, &mut rx).await;
    let invalid = serde_json::json!({"version":2,"topic":"gateway.calls","type":"batch","event_id":"test","occurred_at":"2026-01-01T00:00:00Z","data":{}});
    assert!(!serde_json::from_value::<Envelope>(invalid).unwrap().valid());
}

fn redis_length(line: &str, marker: char) -> Option<usize> {
    line.strip_prefix(marker)?.trim().parse().ok()
}

async fn read_redis_command(
    socket: &mut tokio::io::BufReader<tokio::net::TcpStream>,
) -> Option<Vec<String>> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};
    let mut line = String::new();
    socket.read_line(&mut line).await.ok()?;
    let count = redis_length(&line, '*')?;
    let mut args = Vec::new();
    for _ in 0..count {
        line.clear();
        socket.read_line(&mut line).await.ok()?;
        let len = redis_length(&line, '$')?;
        let mut value = vec![0; len + 2];
        socket.read_exact(&mut value).await.ok()?;
        if !value.ends_with(b"\r\n") {
            return None;
        }
        value.truncate(len);
        args.push(String::from_utf8(value).ok()?);
    }
    Some(args)
}

async fn fixture_listener() -> (tokio::net::TcpListener, u16) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

fn subscribe_reply(channel: &str) -> String {
    format!(
        "*3\r\n$9\r\nsubscribe\r\n${}\r\n{}\r\n:1\r\n",
        channel.len(),
        channel
    )
}

fn playwright_notification(channel: &str) -> String {
    let payload =
        serde_json::json!({"version":1,"kind":"created","revision":4,"session_id":"bs_fixture"})
            .to_string();
    format!(
        "*3\r\n$7\r\nmessage\r\n${}\r\n{}\r\n${}\r\n{}\r\n",
        channel.len(),
        channel,
        payload.len(),
        payload
    )
}

async fn send_playwright_notification(socket: &mut RedisFixtureSocket, channel: &str) {
    use tokio::io::AsyncWriteExt;
    assert_eq!(channel, "fixture:playwright:fixture:sessions:events");
    socket
        .get_mut()
        .write_all(subscribe_reply(channel).as_bytes())
        .await
        .unwrap();
    socket
        .get_mut()
        .write_all(playwright_notification(channel).as_bytes())
        .await
        .unwrap();
    std::future::pending::<()>().await;
}

type RedisFixtureSocket = tokio::io::BufReader<tokio::net::TcpStream>;

async fn playwright_subscriber_fixture(listener: tokio::net::TcpListener) {
    use tokio::io::AsyncWriteExt;
    let (socket, _) = listener.accept().await.unwrap();
    let mut socket = RedisFixtureSocket::new(socket);
    while let Some(args) = read_redis_command(&mut socket).await {
        match args[0].to_ascii_uppercase().as_str() {
            "AUTH" | "CLIENT" => socket.get_mut().write_all(b"+OK\r\n").await.unwrap(),
            "SUBSCRIBE" => send_playwright_notification(&mut socket, &args[1]).await,
            other => panic!("unexpected handshake command: {other}"),
        }
    }
}

async fn run_playwright_subscription(bus: Events) -> &'static str {
    let client = bus.redis.clone().unwrap();
    let mut episode = Outage::default();
    let mut delay = Duration::from_secs(5);
    bus.listen_subscription(
        &client,
        &mut episode,
        &mut delay,
        SubscriptionKind::Playwright,
    )
    .await
}

async fn receive_fixture_event(rx: &mut broadcast::Receiver<Envelope>) -> Envelope {
    tokio::time::timeout(Duration::from_secs(4), rx.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn playwright_valkey_subscription_forwards_hand_changes_and_reconciles_on_attach() {
    let (listener, port) = fixture_listener().await;
    let server = tokio::spawn(playwright_subscriber_fixture(listener));
    let bus = valkey_fixture(port);
    let mut rx = bus.subscribe();
    let task = tokio::spawn(run_playwright_subscription(bus));
    let first = receive_fixture_event(&mut rx).await;
    assert_eq!(first.topic, "browser.sessions");
    assert_eq!(first.kind, "reconcile");
    let second = receive_fixture_event(&mut rx).await;
    assert_eq!(second.kind, "changed");
    assert_eq!(second.data["session_id"], "bs_fixture");
    assert_eq!(second.data["revision"], 4);
    task.abort();
    server.abort();
}

#[derive(Clone, Copy)]
enum PublishBehavior {
    Acknowledge,
    LoseFirstResponse,
}

#[derive(Default)]
struct PublishCounters {
    accepts: std::sync::atomic::AtomicUsize,
    publishes: std::sync::atomic::AtomicUsize,
}

impl PublishCounters {
    fn response(&self, command: &str, behavior: PublishBehavior) -> Option<&'static [u8]> {
        use std::sync::atomic::Ordering;
        match command {
            "AUTH" | "CLIENT" | "SET" => Some(b"+OK\r\n"),
            "PUBLISH" => {
                let seen = self.publishes.fetch_add(1, Ordering::SeqCst);
                // The provider accepted the publication, but its response was lost.
                if matches!(behavior, PublishBehavior::LoseFirstResponse) && seen == 0 {
                    None
                } else {
                    Some(b":1\r\n")
                }
            }
            _ => Some(b"-ERR unexpected command\r\n"),
        }
    }
}

async fn serve_publish_socket(
    socket: tokio::net::TcpStream,
    counters: Arc<PublishCounters>,
    behavior: PublishBehavior,
) {
    use tokio::io::AsyncWriteExt;
    let mut socket = RedisFixtureSocket::new(socket);
    while let Some(args) = read_redis_command(&mut socket).await {
        let Some(answer) = counters.response(&args[0].to_ascii_uppercase(), behavior) else {
            break;
        };
        if socket.get_mut().write_all(answer).await.is_err() {
            break;
        }
    }
}

async fn serve_publish_fixture(
    listener: tokio::net::TcpListener,
    counters: Arc<PublishCounters>,
    behavior: PublishBehavior,
) {
    use std::sync::atomic::Ordering;
    while let Ok((socket, _)) = listener.accept().await {
        counters.accepts.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(serve_publish_socket(socket, counters.clone(), behavior));
    }
}

struct PublishFixture {
    bus: Events,
    counters: Arc<PublishCounters>,
    server: tokio::task::JoinHandle<()>,
}

impl PublishFixture {
    async fn start(behavior: PublishBehavior) -> Self {
        let (listener, port) = fixture_listener().await;
        let counters = Arc::new(PublishCounters::default());
        let server = tokio::spawn(serve_publish_fixture(listener, counters.clone(), behavior));
        Self {
            bus: valkey_fixture(port),
            counters,
            server,
        }
    }

    fn accepted(&self) -> usize {
        self.counters
            .accepts
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn published(&self) -> usize {
        self.counters
            .publishes
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[tokio::test]
async fn realtime_publish_reuses_valkey_connection() {
    let fixture = PublishFixture::start(PublishBehavior::Acknowledge).await;
    let bus = &fixture.bus;
    let mut receiver = bus.subscribe();
    for _ in 0..3 {
        bus.publish("gateway.calls", "batch", serde_json::json!({"events":[]}))
            .await;
        assert_eq!(receiver.recv().await.unwrap().topic, "gateway.calls");
    }
    assert_eq!(fixture.published(), 3);
    assert_eq!(
        fixture.accepted(),
        1,
        "repeated publication must not reconnect"
    );
    fixture.server.abort();
}

fn valkey_fixture(port: u16) -> Events {
    Events::new(&DiscoveryConfig {
        enabled: true,
        valkey_url: format!("redis://127.0.0.1:{port}/0"),
        username: "default".into(),
        password: "fixture".into(),
        namespace: "fixture".into(),
        environment: "fixture".into(),
    })
    .unwrap()
}

async fn publish_numbered(bus: &Events, rx: &mut broadcast::Receiver<Envelope>, n: u32) {
    bus.publish("gateway.calls", "batch", serde_json::json!({"n":n}))
        .await;
    assert_eq!(rx.recv().await.unwrap().data["n"], n);
}

#[tokio::test]
async fn publish_disconnect_preserves_local_delivery_and_does_not_replay() {
    let fixture = PublishFixture::start(PublishBehavior::LoseFirstResponse).await;
    let mut rx = fixture.bus.subscribe();
    publish_numbered(&fixture.bus, &mut rx, 1).await;
    assert_eq!(fixture.published(), 1);
    publish_numbered(&fixture.bus, &mut rx, 2).await;
    assert_eq!(fixture.accepted(), 1, "bounded reconnect cooldown");
    tokio::time::sleep(Duration::from_millis(600)).await;
    publish_numbered(&fixture.bus, &mut rx, 3).await;
    assert_eq!(
        fixture.published(),
        2,
        "lost response must not trigger replay"
    );
    assert_eq!(fixture.accepted(), 2);
    fixture.server.abort();
}

async fn silent_subscriber_response(args: &[String]) -> String {
    match args[0].to_ascii_uppercase().as_str() {
        "AUTH" | "CLIENT" => "+OK\r\n".to_owned(),
        "SUBSCRIBE" => subscribe_reply(&args[1]),
        "PING" => {
            // The socket stays open but never responds to a heartbeat.
            std::future::pending::<()>().await;
            unreachable!()
        }
        _ => panic!("unexpected fixture command"),
    }
}

async fn silent_subscriber_fixture(listener: tokio::net::TcpListener) {
    use tokio::io::AsyncWriteExt;
    let (socket, _) = listener.accept().await.unwrap();
    let mut socket = RedisFixtureSocket::new(socket);
    while let Some(args) = read_redis_command(&mut socket).await {
        let response = silent_subscriber_response(&args).await;
        socket
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    }
}

async fn expect_heartbeat_timeout(bus: &Events) {
    let mut episode = Outage::default();
    let mut delay = Duration::from_secs(5);
    let subscription = bus.listen_subscription(
        bus.redis.as_ref().unwrap(),
        &mut episode,
        &mut delay,
        SubscriptionKind::Fanout(Duration::from_millis(20)),
    );
    let reason = tokio::time::timeout(Duration::from_secs(4), subscription)
        .await
        .unwrap();
    assert_eq!(reason, "heartbeat_timeout");
    assert_eq!(
        delay,
        Duration::from_secs(5),
        "unhealthy subscription must not reset backoff"
    );
}

#[tokio::test]
async fn silent_subscriber_is_detected_by_heartbeat() {
    let (listener, port) = fixture_listener().await;
    let server = tokio::spawn(silent_subscriber_fixture(listener));
    let bus = valkey_fixture(port);
    expect_heartbeat_timeout(&bus).await;
    server.abort();
}

#[test]
fn valkey_keeps_separate_credentials() {
    let mut config = DiscoveryConfig {
        enabled: true,
        valkey_url: "redis://valkey:6379/0".into(),
        username: "fixture".into(),
        password: " exact secret= @ ".into(),
        namespace: "fixture".into(),
        environment: "fixture".into(),
    };
    let bus = Events::new(&config).unwrap();
    let info = bus.redis.as_ref().unwrap().client.get_connection_info();
    assert_eq!(info.redis.username.as_deref(), Some("fixture"));
    assert_eq!(info.redis.password.as_deref(), Some(" exact secret= @ "));
    config.valkey_url = "redis://user:invalid@valkey:6379/0".into();
    assert!(Events::new(&config).is_err());
}
