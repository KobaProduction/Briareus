//! Versioned realtime envelopes, bounded local fanout and optional Valkey fanout.
mod valkey;
use briareus_service_discovery_rs::DiscoveryConfig;
use briareus_telemetry::TelemetryProviders;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, broadcast};
use uuid::Uuid;
use valkey::{Operation, Outage, Valkey};

pub const TOPICS: &[&str] = &[
    "appium.health",
    "browser.runtime",
    "browser.sessions",
    "gateway.calls",
    "management.events",
    "system.metrics",
    "system.notifications",
];
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    version: u8,
    pub topic: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub event_id: String,
    pub occurred_at: DateTime<Utc>,
    pub data: Value,
}
impl Envelope {
    pub fn new(topic: &str, kind: &str, data: Value) -> Self {
        Self {
            version: 1,
            topic: topic.into(),
            kind: kind.into(),
            event_id: Uuid::new_v4().simple().to_string(),
            occurred_at: Utc::now(),
            data,
        }
    }
    fn valid(&self) -> bool {
        self.version == 1
            && TOPICS.contains(&self.topic.as_str())
            && self.kind.len() <= 128
            && self
                .kind
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_lowercase)
            && self
                .kind
                .bytes()
                .all(|v| v.is_ascii_lowercase() || v.is_ascii_digit() || matches!(v, b'.' | b'_'))
            && !self.event_id.is_empty()
            && self.event_id.len() <= 128
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fanout {
    source: String,
    event: Envelope,
}
#[derive(Clone)]
pub struct Events {
    sender: broadcast::Sender<Envelope>,
    snapshots: Arc<Mutex<BTreeMap<String, (Instant, Envelope)>>>,
    redis: Option<Arc<Valkey>>,
    namespace: Arc<str>,
    playwright_channel: Arc<str>,
    source: Arc<str>,
    terminal_policy_lock: Arc<Mutex<()>>,
    policy_ttl_seconds: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaywrightChange {
    version: u8,
    kind: String,
    revision: i32,
    session_id: Option<String>,
}

impl PlaywrightChange {
    fn valid(&self) -> bool {
        self.version == 1
            && self.revision >= 1
            && matches!(
                self.kind.as_str(),
                "created" | "updated" | "deleted" | "policy" | "admission" | "connection"
            )
            && self
                .session_id
                .as_ref()
                .is_none_or(|id| Self::valid_session_id(id))
    }

    fn valid_session_id(id: &str) -> bool {
        id.len() <= 64
            && id.starts_with("bs_")
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    }
}

#[derive(Clone, Copy)]
enum SubscriptionKind {
    Fanout(Duration),
    Playwright,
}

impl SubscriptionKind {
    fn channel(self, bus: &Events) -> String {
        match self {
            Self::Fanout(_) => bus.channel(),
            Self::Playwright => bus.playwright_channel.to_string(),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Fanout(_) => "subscriber",
            Self::Playwright => "playwright_subscriber",
        }
    }

    fn heartbeat(self) -> Duration {
        match self {
            Self::Fanout(heartbeat) => heartbeat,
            Self::Playwright => Duration::from_secs(10),
        }
    }
}

struct Subscription {
    kind: SubscriptionKind,
    sink: redis::aio::PubSubSink,
    messages: redis::aio::PubSubStream,
    ticks: tokio::time::Interval,
}

impl Subscription {
    fn new(sub: redis::aio::PubSub, kind: SubscriptionKind) -> Self {
        let (sink, messages) = sub.split();
        let heartbeat = kind.heartbeat();
        let mut ticks =
            tokio::time::interval_at(tokio::time::Instant::now() + heartbeat, heartbeat);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self {
            kind,
            sink,
            messages,
            ticks,
        }
    }

    async fn next(&mut self) -> Result<Option<redis::Msg>, &'static str> {
        tokio::select! {
            // A quiet pubsub connection must prove it is still alive.
            // No replay of an ambiguously delivered publication.
            _ = self.ticks.tick() => {
                match tokio::time::timeout(Duration::from_secs(2), self.sink.ping::<redis::Value>()).await {
                    Ok(Ok(_)) => Ok(None),
                    Ok(Err(_)) => Err("heartbeat"),
                    Err(_) => Err("heartbeat_timeout"),
                }
            }
            message = self.messages.next() => message.map(Some).ok_or("stream_closed"),
        }
    }
}

impl Default for Events {
    fn default() -> Self {
        Self::local()
    }
}
impl Events {
    pub fn local() -> Self {
        let (sender, _) = broadcast::channel(256);
        Self {
            sender,
            snapshots: Arc::new(Mutex::new(BTreeMap::new())),
            redis: None,
            namespace: "briareus:v1".into(),
            playwright_channel: "briareus:v1:playwright:test:sessions:events".into(),
            source: Uuid::new_v4().simple().to_string().into(),
            terminal_policy_lock: Arc::new(Mutex::new(())),
            policy_ttl_seconds: 30,
        }
    }
    pub fn new(config: &DiscoveryConfig) -> anyhow::Result<Self> {
        Self::with_telemetry(config, None)
    }
    pub(crate) fn with_telemetry(
        config: &DiscoveryConfig,
        telemetry: Option<Arc<TelemetryProviders>>,
    ) -> anyhow::Result<Self> {
        let mut bus = Self::local();
        let client = Self::valkey_client(config)?;
        bus.redis = Some(Arc::new(Valkey::new(client, telemetry)));
        bus.namespace = config.namespace.trim_end_matches(':').into();
        bus.playwright_channel = format!(
            "{}:playwright:{}:sessions:events",
            bus.namespace, config.environment
        )
        .into();
        bus.policy_ttl_seconds = Self::policy_ttl()?;
        Ok(bus)
    }

    fn valkey_client(config: &DiscoveryConfig) -> anyhow::Result<redis::Client> {
        let mut info: redis::ConnectionInfo = config
            .valkey_url
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid Valkey URL"))?;
        anyhow::ensure!(
            info.redis.db == 0 && info.redis.username.is_none() && info.redis.password.is_none(),
            "invalid Valkey connection"
        );
        anyhow::ensure!(
            !config.password.is_empty() && !config.username.is_empty(),
            "Valkey credentials required"
        );
        info.redis.username = Some(config.username.clone());
        info.redis.password = Some(config.password.clone());
        redis::Client::open(info).map_err(|_| anyhow::anyhow!("invalid Valkey connection"))
    }

    fn policy_ttl() -> anyhow::Result<u64> {
        let ttl = std::env::var("VALKEY_POLICY_TTL_SECONDS")
            .unwrap_or_else(|_| "30".into())
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid policy cache TTL"))?;
        anyhow::ensure!((1..=600).contains(&ttl), "invalid policy cache TTL");
        Ok(ttl)
    }

    /// The panel is the sole writer of the Server runtime-policy cache.
    /// Serialize reads/fills and updates in this API process to avoid publishing
    /// an older policy after a newer database commit.
    pub async fn terminal_policy(
        &self,
        policies: &crate::policies::Policies,
        update: Option<crate::policies::TerminalPolicy>,
    ) -> Result<crate::policies::TerminalPolicy, crate::policies::PolicyError> {
        let _lock = self.terminal_policy_lock.lock().await;
        let policy = match update {
            Some(p) => policies.set_terminal(p).await?,
            None => policies.terminal().await?,
        };
        self.cache_terminal_policy(&policy).await;
        Ok(policy)
    }

    async fn cache_terminal_policy(&self, policy: &crate::policies::TerminalPolicy) {
        if let Some(client) = &self.redis {
            let _ = client
                .query(Operation::Policy, async |conn| {
                    redis::cmd("SET")
                        .arg(format!("{}:system:runtime:terminal", self.namespace))
                        .arg(serde_json::to_string(policy).expect("serializable terminal policy"))
                        .arg("EX")
                        .arg(self.policy_ttl_seconds)
                        .query_async::<()>(conn)
                        .await
                })
                .await;
        }
    }

    fn channel(&self) -> String {
        format!("{}:realtime:fanout", self.namespace)
    }
    fn key(&self, topic: &str) -> String {
        format!("{}:realtime:snapshot:{topic}", self.namespace)
    }
    #[cfg(test)]
    pub(crate) fn fixture_burst(&self) {
        for _ in 0..300 {
            let _ = self.sender.send(Envelope::new(
                "gateway.calls",
                "batch",
                serde_json::json!({"events": [], "count": 0}),
            ));
        }
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Envelope> {
        self.sender.subscribe()
    }
    async fn local_publish(&self, e: Envelope) {
        if !e.valid() {
            return;
        }
        self.snapshots
            .lock()
            .await
            .insert(e.topic.clone(), (Instant::now(), e.clone()));
        let _ = self.sender.send(e);
    }
    pub async fn publish(&self, topic: &str, kind: &str, data: Value) {
        let e = Envelope::new(topic, kind, data);
        if !e.valid() {
            return;
        }
        self.local_publish(e.clone()).await;
        if let Some(client) = &self.redis {
            let _ = client
                .query(Operation::Publish, async |conn| {
                    self.publish_fanout(conn, topic, e).await
                })
                .await;
        }
    }

    fn fanout_message(&self, event: Envelope) -> String {
        serde_json::to_string(&Fanout {
            source: self.source.to_string(),
            event,
        })
        .unwrap_or_default()
    }

    async fn publish_fanout(
        &self,
        conn: &mut redis::aio::MultiplexedConnection,
        topic: &str,
        event: Envelope,
    ) -> redis::RedisResult<()> {
        let envelope = serde_json::to_string(&event).unwrap_or_default();
        let fanout = self.fanout_message(event);
        redis::pipe()
            .cmd("SET")
            .arg(self.key(topic))
            .arg(envelope)
            .arg("EX")
            .arg(60)
            .ignore()
            .cmd("PUBLISH")
            .arg(self.channel())
            .arg(fanout)
            .ignore()
            .query_async(conn)
            .await
    }

    /// An unchanged authoritative Gateway read refreshes the node-wide cache
    /// without broadcasting a duplicate snapshot to every browser.
    pub(crate) async fn refresh_gateway_snapshot(&self) {
        let mut snapshots = self.snapshots.lock().await;
        if let Some((at, event)) = snapshots.get_mut("gateway.calls")
            && event.kind == "snapshot"
        {
            *at = Instant::now();
        }
    }

    pub async fn snapshot(&self, topic: &str) -> Option<Envelope> {
        if let Some((at, e)) = self.snapshots.lock().await.get(topic)
            && at.elapsed() < Duration::from_secs(60)
        {
            return Some(e.clone());
        }
        self.remote_snapshot(topic).await
    }

    async fn remote_snapshot(&self, topic: &str) -> Option<Envelope> {
        let client = self.redis.as_ref()?;
        let data = client
            .query(Operation::Snapshot, async |conn| {
                redis::cmd("GET")
                    .arg(self.key(topic))
                    .query_async::<Option<String>>(conn)
                    .await
            })
            .await??;
        if data.len() > 8 * 1024 * 1024 {
            return None;
        }
        let e: Envelope = serde_json::from_str(&data).ok()?;
        (e.valid() && e.topic == topic).then_some(e)
    }

    /// Independently consume the Playwright Hand's owner-published changes.
    /// Gateway remains the authenticated websocket ingress; Panel does not
    /// become part of the Hand's MCP data or policy path.
    pub async fn listen_playwright(self) {
        self.listen_subscriptions(SubscriptionKind::Playwright)
            .await;
    }

    fn playwright_change(payload: &[u8]) -> Option<Envelope> {
        if payload.len() > 1024 {
            return None;
        }
        let value: PlaywrightChange = serde_json::from_slice(payload).ok()?;
        if !value.valid() {
            return None;
        }
        Some(Envelope::new(
            "browser.sessions",
            "changed",
            serde_json::json!({
                "revision":value.revision,"kind":value.kind,"session_id":value.session_id,
            }),
        ))
    }

    pub async fn listen(self) {
        self.listen_subscriptions(SubscriptionKind::Fanout(Duration::from_secs(10)))
            .await;
    }

    async fn listen_subscriptions(self, kind: SubscriptionKind) {
        let Some(client) = self.redis.clone() else {
            return;
        };
        let mut delay = Duration::from_millis(500);
        let mut episode = Outage::default();
        loop {
            let reason = self
                .listen_subscription(&client, &mut episode, &mut delay, kind)
                .await;
            client.failed(&mut episode, kind.label(), reason);
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    }

    async fn listen_subscription(
        &self,
        client: &Valkey,
        episode: &mut Outage,
        delay: &mut Duration,
        kind: SubscriptionKind,
    ) -> &'static str {
        let sub = match client.subscribe(&kind.channel(self)).await {
            Ok(sub) => sub,
            Err(reason) => return reason,
        };
        if matches!(kind, SubscriptionKind::Playwright) {
            self.local_publish(Envelope::new(
                "browser.sessions",
                "reconcile",
                serde_json::json!({}),
            ))
            .await;
        }
        self.consume_subscription(Subscription::new(sub, kind), client, episode, delay)
            .await
    }

    async fn consume_subscription(
        &self,
        mut sub: Subscription,
        client: &Valkey,
        episode: &mut Outage,
        delay: &mut Duration,
    ) -> &'static str {
        loop {
            let message = match sub.next().await {
                Ok(message) => message,
                Err(reason) => return reason,
            };
            client.recovered(episode, sub.kind.label());
            *delay = Duration::from_millis(500);
            if let Some(message) = message {
                self.receive_subscription(sub.kind, &message).await;
            }
        }
    }

    async fn receive_subscription(&self, kind: SubscriptionKind, message: &redis::Msg) {
        let event = match kind {
            SubscriptionKind::Playwright
                if message.get_channel_name() == &*self.playwright_channel =>
            {
                Self::playwright_change(message.get_payload_bytes())
            }
            SubscriptionKind::Playwright => None,
            SubscriptionKind::Fanout(_) => self.remote_fanout(message.get_payload_bytes()),
        };
        if let Some(event) = event {
            self.local_publish(event).await;
        }
    }

    fn remote_fanout(&self, bytes: &[u8]) -> Option<Envelope> {
        if bytes.len() > 8 * 1024 * 1024 {
            return None;
        }
        let fanout: Fanout = serde_json::from_slice(bytes).ok()?;
        (fanout.source != *self.source).then_some(fanout.event)
    }
}

#[cfg(test)]
mod tests {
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

    async fn read_redis_command(
        socket: &mut tokio::io::BufReader<tokio::net::TcpStream>,
    ) -> Option<Vec<String>> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt};
        let mut line = String::new();
        socket.read_line(&mut line).await.ok()?;
        let count = line.strip_prefix('*')?.trim().parse::<usize>().ok()?;
        let mut args = Vec::new();
        for _ in 0..count {
            line.clear();
            socket.read_line(&mut line).await.ok()?;
            let len = line.strip_prefix('$')?.trim().parse::<usize>().ok()?;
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
        let payload = serde_json::json!({"version":1,"kind":"created","revision":4,"session_id":"bs_fixture"}).to_string();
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
}
