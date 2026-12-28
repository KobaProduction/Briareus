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
    "scheduler.jobs",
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
type Snapshots = BTreeMap<String, (Instant, Envelope)>;

#[derive(Clone)]
pub struct Events {
    sender: broadcast::Sender<Envelope>,
    snapshots: Arc<Mutex<Snapshots>>,
    redis: Option<Arc<Valkey>>,
    namespace: Arc<str>,
    scheduler_channel: Arc<str>,
    scheduler_online: Arc<std::sync::atomic::AtomicBool>,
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

mod subscription;
use subscription::{Subscription, SubscriptionKind};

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
            scheduler_channel: "briareus:v1:test:scheduler:events".into(),
            scheduler_online: Default::default(),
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
        bus.scheduler_channel =
            format!("{}:{}:scheduler:events", bus.namespace, config.environment).into();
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
        // Every API node follows its own Gateway. Cross-replica delivery can
        // otherwise regress a terminal snapshot to a stale processing state.
        if topic == "gateway.calls" && matches!(kind, "snapshot" | "unavailable") {
            return;
        }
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
        if topic == "gateway.calls" {
            return None;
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

    pub fn scheduler_online(&self) -> bool {
        self.scheduler_online
            .load(std::sync::atomic::Ordering::Acquire)
    }

    async fn scheduler_status(&self, online: bool) {
        if self
            .scheduler_online
            .swap(online, std::sync::atomic::Ordering::AcqRel)
            != online
        {
            self.local_publish(Envelope::new(
                "scheduler.jobs",
                if online { "reconcile" } else { "unavailable" },
                serde_json::json!({"available":online}),
            ))
            .await;
        }
    }

    pub async fn listen_scheduler(self) {
        self.listen_subscriptions(SubscriptionKind::Scheduler).await;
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
            if matches!(kind, SubscriptionKind::Scheduler) {
                self.scheduler_status(false).await;
            }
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
        if matches!(kind, SubscriptionKind::Scheduler) {
            self.scheduler_status(true).await;
        }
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
            SubscriptionKind::Scheduler => (message.get_channel_name() == &*self.scheduler_channel
                && message.get_payload_bytes() == b"changed")
                .then(|| Envelope::new("scheduler.jobs", "changed", serde_json::json!({}))),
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
        if fanout.event.topic == "gateway.calls"
            && matches!(fanout.event.kind.as_str(), "snapshot" | "unavailable")
        {
            return None;
        }
        (fanout.source != *self.source).then_some(fanout.event)
    }
}

#[cfg(test)]
mod tests;
