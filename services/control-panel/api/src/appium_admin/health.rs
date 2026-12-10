//! One node-wide Appium readiness reconciliation for all connected operator tabs.
//! No browser polling, remote session creation, or public service details.
use super::{ManagementClient, Profile};
use crate::admin::{AdminState, ApiError};
use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream};
use serde::Serialize;
use serde_json::json;
use std::{collections::BTreeMap, time::Duration};

const INTERVAL: Duration = Duration::from_secs(60);
const MAX_IN_FLIGHT: usize = 32;

#[derive(Debug, Serialize, PartialEq, Eq)]
struct ServerStatus {
    profile_id: String,
    ready: Option<bool>,
}

#[derive(Debug, Serialize)]
struct HealthSnapshot {
    revision: i64,
    checked_at: DateTime<Utc>,
    servers: Vec<ServerStatus>,
}

fn approved_servers(profiles: Vec<Profile>) -> BTreeMap<String, Vec<String>> {
    let mut servers = BTreeMap::<String, Vec<String>>::new();
    for profile in profiles {
        servers
            .entry(profile.server_url)
            .or_default()
            .push(profile.id);
    }
    servers
}

async fn check_server(client: &ManagementClient, ids: Vec<String>) -> Vec<ServerStatus> {
    let ready = match client.check(&ids[0]).await {
        Ok(result) => Some(result.ready),
        Err(_) => None,
    };
    ids.into_iter()
        .map(|profile_id| ServerStatus { profile_id, ready })
        .collect()
}

async fn collect_health(client: &ManagementClient) -> Result<HealthSnapshot, ApiError> {
    let registry = client.read().await?;
    let checks = stream::iter(
        approved_servers(registry.profiles)
            .into_values()
            .map(|ids| check_server(client, ids)),
    )
    .buffer_unordered(MAX_IN_FLIGHT)
    .collect::<Vec<_>>()
    .await;
    let mut servers: Vec<_> = checks.into_iter().flatten().collect();
    servers.sort_by(|a, b| a.profile_id.cmp(&b.profile_id));
    Ok(HealthSnapshot {
        revision: registry.revision,
        checked_at: Utc::now(),
        servers,
    })
}

async fn publish_health(state: &AdminState) {
    let health = match ManagementClient::new(&state.core.token) {
        Ok(client) => collect_health(&client).await,
        Err(error) => Err(error),
    };
    match health {
        Ok(snapshot) => {
            state
                .publish("appium.health", "snapshot", json!(snapshot))
                .await
        }
        Err(_) => {
            state
                .publish(
                    "appium.health",
                    "unavailable",
                    json!({"code":"appium_status_unavailable"}),
                )
                .await
        }
    }
}

pub(crate) async fn run_health_projection(state: AdminState) {
    let mut cadence = tokio::time::interval(INTERVAL);
    cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        cadence.tick().await;
        publish_health(&state).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approved_server_is_checked_once_without_exposing_other_device_fields() {
        let profiles = ["first", "second"].map(|id| Profile {
            id: id.into(),
            platform: "android".into(),
            server_url: "http://127.0.0.1:4723".into(),
            device_id: format!("emulator-{id}"),
            device_name: id.into(),
            app_id: "com.android.settings".into(),
            activity: Some(".Settings".into()),
        });
        let grouped = approved_servers(profiles.to_vec());
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped.values().next().unwrap(), &vec!["first", "second"]);
        let encoded = json!(HealthSnapshot {
            revision: 1,
            checked_at: Utc::now(),
            servers: vec![ServerStatus {
                profile_id: "first".into(),
                ready: Some(true)
            }],
        })
        .to_string();
        assert!(!encoded.contains("server_url") && !encoded.contains("emulator-"));
    }
}
