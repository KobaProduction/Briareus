//! One owner subscription per API node. These are transient invalidations, not
//! snapshots. Do not retain them or republish them to the API fanout channel.
use super::{Envelope, Events, SubscriptionKind};
use serde::Deserialize;
use serde_json::json;
use std::sync::atomic::Ordering;

const TOPIC: &str = "management.events";
const CHANGE: &str = "analysis.statistics.changed";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    project_id: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    full: bool,
}

fn valid_project(id: &str) -> bool {
    id.strip_prefix("ghp_")
        .is_some_and(|suffix| suffix.len() == 24 && suffix.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl Change {
    fn valid(&self) -> bool {
        if !self.project_id.as_deref().is_none_or(valid_project) {
            return false;
        }
        if self.full {
            return self.paths.is_empty();
        }
        self.project_id.is_some()
            && (1..=64).contains(&self.paths.len())
            && self
                .paths
                .iter()
                .all(|path| crate::admin_hands::valid_program_path(path))
    }

    fn envelope(self) -> Envelope {
        let mut data = json!({"full":self.full, "paths":self.paths, "available":true});
        if let Some(id) = self.project_id {
            data["project_id"] = json!(id);
        }
        Envelope::new(TOPIC, CHANGE, data)
    }
}

fn decode(bytes: &[u8]) -> Option<Envelope> {
    if bytes.len() > 64 * 1024 {
        return None;
    }
    let change: Change = serde_json::from_slice(bytes).ok()?;
    change.valid().then(|| change.envelope())
}

impl Events {
    pub(crate) async fn listen_statistics(self) {
        self.listen_subscriptions(SubscriptionKind::Statistics)
            .await;
    }

    pub(crate) fn statistics_online(&self) -> bool {
        self.statistics_online.load(Ordering::Acquire)
    }

    pub(super) fn statistics_status(&self, online: bool) {
        if self.statistics_online.swap(online, Ordering::AcqRel) == online {
            return;
        }
        let event = if online {
            // Pub/Sub has no replay. Every attach requires a fresh authoritative read.
            Envelope::new(
                TOPIC,
                CHANGE,
                json!({"full":true,"paths":[],"available":true}),
            )
        } else {
            Envelope::new(
                TOPIC,
                "analysis.statistics.unavailable",
                json!({"available":false}),
            )
        };
        let _ = self.sender.send(event);
    }

    pub(super) fn statistics_message(&self, message: &redis::Msg) {
        if message.get_channel_name() == &*self.statistics_channel
            && let Some(change) = decode(message.get_payload_bytes())
        {
            let _ = self.sender.send(change);
        }
    }

    #[cfg(any(test, feature = "local-ui-dev"))]
    fn statistics_subscriber(&self, config: &super::DiscoveryConfig) -> anyhow::Result<Self> {
        let mut subscriber = Self::new(config)?;
        subscriber.sender = self.sender.clone();
        subscriber.statistics_online = self.statistics_online.clone();
        Ok(subscriber)
    }

    #[cfg(feature = "local-ui-dev")]
    fn local_config(port: std::ffi::OsString) -> anyhow::Result<super::DiscoveryConfig> {
        anyhow::ensure!(
            std::env::var_os("BRIAREUS_LOCAL_GHIDRA_PORT").is_some(),
            "Local statistics require a local Ghidra Hand"
        );
        let port = port.to_string_lossy().parse::<std::num::NonZeroU16>()?;
        let config = super::DiscoveryConfig {
            enabled: false,
            valkey_url: format!("redis://127.0.0.1:{port}/0"),
            username: "default".into(),
            password: std::env::var("BRIAREUS_LOCAL_GHIDRA_VALKEY_PASSWORD")?,
            namespace: std::env::var("BRIAREUS_LOCAL_GHIDRA_VALKEY_NAMESPACE")?,
            environment: "local".into(),
        };
        anyhow::ensure!(!config.namespace.trim_end_matches(':').is_empty());
        Ok(config)
    }

    #[cfg(feature = "local-ui-dev")]
    pub(crate) fn start_local_statistics(&self) -> anyhow::Result<()> {
        let Some(port) = std::env::var_os("BRIAREUS_LOCAL_GHIDRA_VALKEY_PORT") else {
            return Ok(());
        };
        let config = Self::local_config(port)?;
        tokio::spawn(self.statistics_subscriber(&config)?.listen_statistics());
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn fixture_statistics_subscription(self, config: super::DiscoveryConfig) {
        self.statistics_subscriber(&config)
            .unwrap()
            .listen_statistics()
            .await;
    }
}

#[cfg(test)]
mod tests;
