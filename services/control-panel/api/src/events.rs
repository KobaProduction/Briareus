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
    "mcp.calls",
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
        let client =
            redis::Client::open(info).map_err(|_| anyhow::anyhow!("invalid Valkey connection"))?;
        bus.redis = Some(Arc::new(Valkey::new(client, telemetry)));
        bus.namespace = config.namespace.trim_end_matches(':').into();
        bus.playwright_channel = format!(
            "{}:playwright:{}:sessions:events",
            bus.namespace, config.environment
        )
        .into();
        bus.policy_ttl_seconds = std::env::var("VALKEY_POLICY_TTL_SECONDS")
            .unwrap_or_else(|_| "30".into())
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid policy cache TTL"))?;
        anyhow::ensure!(
            (1..=600).contains(&bus.policy_ttl_seconds),
            "invalid policy cache TTL"
        );

        Ok(bus)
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
        if let Some(client) = &self.redis {
            let _ = client
                .query(Operation::Policy, async |conn| {
                    redis::cmd("SET")
                        .arg(format!("{}:system:runtime:terminal", self.namespace))
                        .arg(serde_json::to_string(&policy).expect("serializable terminal policy"))
                        .arg("EX")
                        .arg(self.policy_ttl_seconds)
                        .query_async::<()>(conn)
                        .await
                })
                .await;
        }
        Ok(policy)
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
                "mcp.calls",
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
                    let envelope = serde_json::to_string(&e).unwrap_or_default();
                    let fanout = serde_json::to_string(&Fanout {
                        source: self.source.to_string(),
                        event: e,
                    })
                    .unwrap_or_default();
                    let _: () = redis::pipe()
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
                        .await?;
                    Ok::<_, redis::RedisError>(())
                })
                .await;
        }
    }
    pub async fn snapshot(&self, topic: &str) -> Option<Envelope> {
        if let Some((at, e)) = self.snapshots.lock().await.get(topic)
            && at.elapsed() < Duration::from_secs(60)
        {
            return Some(e.clone());
        }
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
        let Some(client) = self.redis.clone() else {
            return;
        };
        let mut delay = Duration::from_millis(500);
        let mut episode = Outage::default();
        loop {
            let reason = self
                .listen_playwright_once(&client, &mut episode, &mut delay)
                .await;
            client.failed(&mut episode, "playwright_subscriber", reason);
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    }

    fn playwright_change(payload: &[u8]) -> Option<Envelope> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Change {
            version: u8,
            kind: String,
            revision: i32,
            session_id: Option<String>,
        }
        if payload.len() > 1024 {
            return None;
        }
        let value: Change = serde_json::from_slice(payload).ok()?;
        if value.version != 1
            || value.revision < 1
            || !matches!(
                value.kind.as_str(),
                "created" | "updated" | "deleted" | "policy" | "admission" | "connection"
            )
            || value.session_id.as_ref().is_some_and(|id| {
                id.len() > 64
                    || !id.starts_with("bs_")
                    || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        {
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

    async fn listen_playwright_once(
        &self,
        client: &Valkey,
        episode: &mut Outage,
        delay: &mut Duration,
    ) -> &'static str {
        let mut sub =
            match tokio::time::timeout(Duration::from_secs(3), client.client.get_async_pubsub())
                .await
            {
                Ok(Ok(sub)) => sub,
                Ok(Err(_)) => return "connect",
                Err(_) => return "connect_timeout",
            };
        match tokio::time::timeout(
            Duration::from_secs(2),
            sub.subscribe(&*self.playwright_channel),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return "subscribe",
            Err(_) => return "subscribe_timeout",
        }
        self.local_publish(Envelope::new(
            "browser.sessions",
            "reconcile",
            serde_json::json!({}),
        ))
        .await;
        let (mut sink, mut messages) = sub.split();
        let heartbeat = Duration::from_secs(10);
        let mut ticks =
            tokio::time::interval_at(tokio::time::Instant::now() + heartbeat, heartbeat);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _=ticks.tick()=>{
                    match tokio::time::timeout(Duration::from_secs(2), sink.ping::<redis::Value>()).await {
                        Ok(Ok(_)) => { client.recovered(episode, "playwright_subscriber"); *delay = Duration::from_millis(500); },
                        Ok(Err(_)) => return "heartbeat", Err(_) => return "heartbeat_timeout",
                    }
                }
                message=messages.next()=>{
                    let Some(message)=message else {return "stream_closed"};
                    client.recovered(episode, "playwright_subscriber");
                    *delay = Duration::from_millis(500);
                    if message.get_channel_name() == &*self.playwright_channel
                        && let Some(event) = Self::playwright_change(message.get_payload_bytes()) {
                        self.local_publish(event).await;
                    }
                }
            }
        }
    }

    pub async fn listen(self) {
        let Some(client) = self.redis.clone() else {
            return;
        };
        let mut delay = Duration::from_millis(500);
        let mut episode = Outage::default();
        loop {
            let reason = self
                .listen_once(&client, &mut episode, &mut delay, Duration::from_secs(10))
                .await;
            client.failed(&mut episode, "subscriber", reason);
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    }

    async fn listen_once(
        &self,
        client: &Valkey,
        episode: &mut Outage,
        delay: &mut Duration,
        heartbeat: Duration,
    ) -> &'static str {
        let mut sub =
            match tokio::time::timeout(Duration::from_secs(3), client.client.get_async_pubsub())
                .await
            {
                Ok(Ok(sub)) => sub,
                Ok(Err(_)) => return "connect",
                Err(_) => return "connect_timeout",
            };
        match tokio::time::timeout(Duration::from_secs(2), sub.subscribe(self.channel())).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return "subscribe",
            Err(_) => return "subscribe_timeout",
        }
        let (mut sink, mut messages) = sub.split();
        let mut ticks =
            tokio::time::interval_at(tokio::time::Instant::now() + heartbeat, heartbeat);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                // A quiet pubsub connection must prove it is still alive.
                // No replay of an ambiguously delivered publication.
                _ = ticks.tick() => {
                    match tokio::time::timeout(Duration::from_secs(2), sink.ping::<redis::Value>()).await {
                        Ok(Ok(_)) => {
                            client.recovered(episode, "subscriber");
                            *delay = Duration::from_millis(500);
                        },
                        Ok(Err(_)) => return "heartbeat",
                        Err(_) => return "heartbeat_timeout",
                    }
                }
                message = messages.next() => {
                    let Some(message) = message else { return "stream_closed"; };
                    client.recovered(episode, "subscriber");
                    *delay = Duration::from_millis(500);
                    let bytes = message.get_payload_bytes();
                    if bytes.len() <= 8 * 1024 * 1024
                        && let Ok(f) = serde_json::from_slice::<Fanout>(bytes)
                        && f.source != *self.source
                    {
                        self.local_publish(f.event).await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    #[tokio::test]
    async fn gateway_activity_snapshot_is_versioned_and_separate_from_legacy_audit() {
        let bus = Events::local();
        let mut rx = bus.subscribe();
        let recent = serde_json::json!({"version":1,"records":[],"total_calls":143,"limit":100});
        bus.publish("gateway.calls", "snapshot", recent.clone())
            .await;
        let emitted = rx.recv().await.unwrap();
        assert_eq!(emitted.topic, "gateway.calls");
        assert_eq!(emitted.kind, "snapshot");
        assert_eq!(emitted.data, recent);
        assert_eq!(bus.snapshot("gateway.calls").await.unwrap().data, recent);
        assert!(bus.snapshot("mcp.calls").await.is_none());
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
    async fn fanout_rejects_invalid_envelopes_and_preserves_wire() {
        let bus = Events::local();
        let mut rx = bus.subscribe();
        bus.publish("invalid", "batch", serde_json::json!({})).await;
        bus.publish("mcp.calls", "BAD", serde_json::json!({})).await;
        assert!(rx.try_recv().is_err());
        let payload = serde_json::json!({"events":[],"count":0});
        bus.publish("mcp.calls", "batch", payload.clone()).await;
        let e = rx.recv().await.unwrap();
        assert_eq!(e.data, payload);
        assert_eq!(
            serde_json::to_value(&e).unwrap().as_object().unwrap().len(),
            6
        );
        assert_eq!(
            bus.snapshot("mcp.calls").await.unwrap().event_id,
            e.event_id
        );
        let invalid = serde_json::json!({"version":2,"topic":"mcp.calls","type":"batch","event_id":"test","occurred_at":"2026-01-01T00:00:00Z","data":{}});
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

    #[tokio::test]
    async fn playwright_valkey_subscription_forwards_hand_changes_and_reconciles_on_attach() {
        use tokio::io::{AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            while let Some(args) = read_redis_command(&mut socket).await {
                match args[0].to_ascii_uppercase().as_str() {
                    "AUTH" | "CLIENT" => socket.get_mut().write_all(b"+OK\r\n").await.unwrap(),
                    "SUBSCRIBE" => {
                        let channel = &args[1];
                        assert_eq!(channel, "fixture:playwright:fixture:sessions:events");
                        let reply = format!(
                            "*3\r\n$9\r\nsubscribe\r\n${}\r\n{}\r\n:1\r\n",
                            channel.len(),
                            channel
                        );
                        socket.get_mut().write_all(reply.as_bytes()).await.unwrap();
                        let payload = serde_json::json!({"version":1,"kind":"created","revision":4,"session_id":"bs_fixture"}).to_string();
                        let notification = format!(
                            "*3\r\n$7\r\nmessage\r\n${}\r\n{}\r\n${}\r\n{}\r\n",
                            channel.len(),
                            channel,
                            payload.len(),
                            payload
                        );
                        socket
                            .get_mut()
                            .write_all(notification.as_bytes())
                            .await
                            .unwrap();
                        std::future::pending::<()>().await;
                    }
                    other => panic!("unexpected handshake command: {other}"),
                }
            }
        });
        let bus = valkey_fixture(port);
        let mut rx = bus.subscribe();
        let client = bus.redis.clone().unwrap();
        let task = tokio::spawn(async move {
            let mut episode = Outage::default();
            let mut delay = Duration::from_secs(5);
            bus.listen_playwright_once(&client, &mut episode, &mut delay)
                .await
        });
        let first = tokio::time::timeout(Duration::from_secs(4), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.topic, "browser.sessions");
        assert_eq!(first.kind, "reconcile");
        let second = tokio::time::timeout(Duration::from_secs(4), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.kind, "changed");
        assert_eq!(second.data["session_id"], "bs_fixture");
        assert_eq!(second.data["revision"], 4);
        task.abort();
        server.abort();
    }

    #[tokio::test]
    async fn realtime_publish_reuses_valkey_connection() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let publishes = Arc::new(AtomicUsize::new(0));
        let server = tokio::spawn({
            let accepts = accepts.clone();
            let publishes = publishes.clone();
            async move {
                while let Ok((socket, _)) = listener.accept().await {
                    accepts.fetch_add(1, Ordering::SeqCst);
                    let publishes = publishes.clone();
                    tokio::spawn(async move {
                        let mut socket = BufReader::new(socket);
                        while let Some(args) = read_redis_command(&mut socket).await {
                            let answer = match args[0].to_ascii_uppercase().as_str() {
                                "AUTH" | "CLIENT" | "SET" => b"+OK\r\n".as_slice(),
                                "PUBLISH" => {
                                    publishes.fetch_add(1, Ordering::SeqCst);
                                    b":1\r\n"
                                }
                                _ => b"-ERR unexpected command\r\n",
                            };
                            if socket.get_mut().write_all(answer).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            }
        });
        let bus = Events::new(&DiscoveryConfig {
            enabled: true,
            valkey_url: format!("redis://127.0.0.1:{port}/0"),
            username: "default".into(),
            password: "fixture".into(),
            namespace: "fixture".into(),
            environment: "fixture".into(),
        })
        .unwrap();
        let mut receiver = bus.subscribe();
        for _ in 0..3 {
            bus.publish("mcp.calls", "batch", serde_json::json!({"events":[]}))
                .await;
            assert_eq!(receiver.recv().await.unwrap().topic, "mcp.calls");
        }
        assert_eq!(publishes.load(Ordering::SeqCst), 3);
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            1,
            "repeated publication must not reconnect"
        );
        server.abort();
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

    #[tokio::test]
    async fn publish_disconnect_preserves_local_delivery_and_does_not_replay() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepts = Arc::new(AtomicUsize::new(0));
        let publishes = Arc::new(AtomicUsize::new(0));
        let server = tokio::spawn({
            let accepts = accepts.clone();
            let publishes = publishes.clone();
            async move {
                while let Ok((socket, _)) = listener.accept().await {
                    accepts.fetch_add(1, Ordering::SeqCst);
                    let publishes = publishes.clone();
                    tokio::spawn(async move {
                        let mut socket = BufReader::new(socket);
                        while let Some(args) = read_redis_command(&mut socket).await {
                            let answer = match args[0].to_ascii_uppercase().as_str() {
                                "AUTH" | "CLIENT" | "SET" => b"+OK\r\n".as_slice(),
                                "PUBLISH" => {
                                    let seen = publishes.fetch_add(1, Ordering::SeqCst);
                                    if seen == 0 {
                                        break;
                                    } // accepted, response lost
                                    b":1\r\n"
                                }
                                _ => b"-ERR unexpected command\r\n",
                            };
                            if socket.get_mut().write_all(answer).await.is_err() {
                                break;
                            }
                        }
                    });
                }
            }
        });
        let bus = valkey_fixture(port);
        let mut rx = bus.subscribe();
        bus.publish("mcp.calls", "batch", serde_json::json!({"n":1}))
            .await;
        assert_eq!(rx.recv().await.unwrap().data["n"], 1);
        assert_eq!(publishes.load(Ordering::SeqCst), 1);
        bus.publish("mcp.calls", "batch", serde_json::json!({"n":2}))
            .await;
        assert_eq!(rx.recv().await.unwrap().data["n"], 2);
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            1,
            "bounded reconnect cooldown"
        );
        tokio::time::sleep(Duration::from_millis(600)).await;
        bus.publish("mcp.calls", "batch", serde_json::json!({"n":3}))
            .await;
        assert_eq!(rx.recv().await.unwrap().data["n"], 3);
        assert_eq!(
            publishes.load(Ordering::SeqCst),
            2,
            "lost response must not trigger replay"
        );
        assert_eq!(accepts.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn silent_subscriber_is_detected_by_heartbeat() {
        use tokio::io::{AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            while let Some(args) = read_redis_command(&mut socket).await {
                let response = match args[0].to_ascii_uppercase().as_str() {
                    "AUTH" | "CLIENT" => "+OK\r\n".to_owned(),
                    "SUBSCRIBE" => format!(
                        "*3\r\n$9\r\nsubscribe\r\n${}\r\n{}\r\n:1\r\n",
                        args[1].len(),
                        args[1]
                    ),
                    "PING" => {
                        // The socket stays open but never responds to a heartbeat.
                        std::future::pending::<()>().await;
                        unreachable!()
                    }
                    _ => panic!("unexpected fixture command"),
                };
                socket
                    .get_mut()
                    .write_all(response.as_bytes())
                    .await
                    .unwrap();
            }
        });
        let bus = valkey_fixture(port);
        let mut episode = Outage::default();
        let mut delay = Duration::from_secs(5);
        let reason = tokio::time::timeout(
            Duration::from_secs(4),
            bus.listen_once(
                bus.redis.as_ref().unwrap(),
                &mut episode,
                &mut delay,
                Duration::from_millis(20),
            ),
        )
        .await
        .unwrap();
        assert_eq!(reason, "heartbeat_timeout");
        assert_eq!(
            delay,
            Duration::from_secs(5),
            "unhealthy subscription must not reset backoff"
        );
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
