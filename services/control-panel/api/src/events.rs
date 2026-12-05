//! Versioned realtime envelopes, bounded local fanout and optional Valkey fanout.
use briareus_service_discovery_rs::DiscoveryConfig;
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

pub const TOPICS: &[&str] = &[
    "browser.runtime",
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
    redis: Option<redis::Client>,
    namespace: Arc<str>,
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
            source: Uuid::new_v4().simple().to_string().into(),
            terminal_policy_lock: Arc::new(Mutex::new(())),
            policy_ttl_seconds: 30,
        }
    }
    pub fn new(config: &DiscoveryConfig) -> anyhow::Result<Self> {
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
        bus.redis = Some(
            redis::Client::open(info).map_err(|_| anyhow::anyhow!("invalid Valkey connection"))?,
        );
        bus.namespace = config.namespace.trim_end_matches(':').into();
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
            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                let mut conn = client.get_multiplexed_async_connection().await?;
                redis::cmd("SET")
                    .arg(format!("{}:system:runtime:terminal", self.namespace))
                    .arg(serde_json::to_string(&policy).expect("serializable terminal policy"))
                    .arg("EX")
                    .arg(self.policy_ttl_seconds)
                    .query_async::<()>(&mut conn)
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
            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                let mut conn = client.get_multiplexed_async_connection().await?;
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
                    .query_async(&mut conn)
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
        let data = tokio::time::timeout(Duration::from_secs(1), async {
            let mut conn = client.get_multiplexed_async_connection().await?;
            redis::cmd("GET")
                .arg(self.key(topic))
                .query_async::<Option<String>>(&mut conn)
                .await
        })
        .await
        .ok()?
        .ok()??;
        if data.len() > 8 * 1024 * 1024 {
            return None;
        }
        let e: Envelope = serde_json::from_str(&data).ok()?;
        (e.valid() && e.topic == topic).then_some(e)
    }
    pub async fn listen(self) {
        let Some(client) = self.redis.clone() else {
            return;
        };
        let mut delay = Duration::from_millis(500);
        loop {
            if let Ok(Ok(mut sub)) =
                tokio::time::timeout(Duration::from_secs(3), client.get_async_pubsub()).await
                && matches!(
                    tokio::time::timeout(Duration::from_secs(2), sub.subscribe(self.channel()))
                        .await,
                    Ok(Ok(()))
                )
            {
                delay = Duration::from_millis(500);
                let mut messages = sub.on_message();
                while let Some(m) = messages.next().await {
                    let bytes = m.get_payload_bytes();
                    if bytes.len() > 8 * 1024 * 1024 {
                        continue;
                    }
                    if let Ok(f) = serde_json::from_slice::<Fanout>(bytes)
                        && f.source != *self.source
                    {
                        self.local_publish(f.event).await;
                    }
                }
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let info = bus.redis.as_ref().unwrap().get_connection_info();
        assert_eq!(info.redis.username.as_deref(), Some("fixture"));
        assert_eq!(info.redis.password.as_deref(), Some(" exact secret= @ "));
        config.valkey_url = "redis://user:invalid@valkey:6379/0".into();
        assert!(Events::new(&config).is_err());
    }
}
