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

// Supply an Appium mock only in the native loopback API fixture. A rejected
// candidate must not fall through to the production Hand.
fn fixture_origin() -> Result<Option<String>, ApiError> {
    fixture_origin_from(|name| std::env::var(name))
}

fn fixture_origin_from(
    lookup: impl Fn(&str) -> Result<String, std::env::VarError>,
) -> Result<Option<String>, ApiError> {
    let origin = match lookup("CONTROL_PANEL_TEST_APPIUM_ORIGIN") {
        Ok(origin) => origin,
        Err(std::env::VarError::NotPresent) => return Ok(None),
        Err(_) => return Err(ApiError::unavailable()),
    };
    if !origin.starts_with("http://127.0.0.1:") {
        return Err(ApiError::unavailable());
    }
    let gateway =
        lookup("CONTROL_PANEL_TEST_GATEWAY_ORIGIN").map_err(|_| ApiError::unavailable())?;
    let check = |url: &str| {
        crate::runtime::require_isolated_test_origin(url, |name| lookup(name).unwrap_or_default())
            .map_err(|_| ApiError::unavailable())
    };
    check(&gateway)?;
    check(&origin)?;
    Ok(Some(origin))
}

async fn current_health(
    state: &AdminState,
    fixture: &Result<Option<String>, ApiError>,
) -> Result<HealthSnapshot, ApiError> {
    let origin = fixture.as_ref().map_err(|_| ApiError::unavailable())?;
    let token = &state.core.token;
    let client = match origin {
        Some(origin) => ManagementClient::new_at(token, origin),
        None => ManagementClient::new(token),
    }?;
    collect_health(&client).await
}

async fn publish_health(state: &AdminState, fixture: &Result<Option<String>, ApiError>) {
    match current_health(state, fixture).await {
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
    let fixture = fixture_origin();
    let mut cadence = tokio::time::interval(INTERVAL);
    cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        cadence.tick().await;
        publish_health(&state, &fixture).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_profile(id: &str) -> Profile {
        Profile {
            id: id.into(),
            platform: "android".into(),
            server_url: "http://127.0.0.1:4723".into(),
            device_id: format!("emulator-{id}"),
            device_name: id.into(),
            app_id: "com.android.settings".into(),
            activity: Some(".Settings".into()),
        }
    }

    fn fixture_health_snapshot() -> HealthSnapshot {
        HealthSnapshot {
            revision: 1,
            checked_at: Utc::now(),
            servers: vec![ServerStatus {
                profile_id: "first".into(),
                ready: Some(true),
            }],
        }
    }

    const FIXTURE_SETTINGS: [(&str, &str); 5] = [
        ("CONTROL_PANEL_TEST_APPIUM_ORIGIN", "http://127.0.0.1:8123"),
        ("CONTROL_PANEL_TEST_GATEWAY_ORIGIN", "http://127.0.0.1:8234"),
        ("DEPLOYMENT_ENVIRONMENT", "test"),
        ("CONTROL_PANEL_DATABASE_BACKEND", "sqlite"),
        ("BIND_HOST", "127.0.0.1"),
    ];

    fn origin_from_settings(settings: &[(&str, &str)]) -> Result<Option<String>, ApiError> {
        fixture_origin_from(|name| {
            settings
                .iter()
                .find_map(|&(key, value)| (key == name).then(|| value.to_owned()))
                .ok_or(std::env::VarError::NotPresent)
        })
    }

    fn assert_fixture_discriminants() {
        for (index, wrong) in [(2, "production"), (3, "postgres"), (4, "0.0.0.0")] {
            let mut settings = FIXTURE_SETTINGS;
            settings[index].1 = wrong;
            assert!(origin_from_settings(&settings).is_err());
        }
        for index in 1..FIXTURE_SETTINGS.len() {
            let mut settings = FIXTURE_SETTINGS.to_vec();
            settings.remove(index);
            assert!(origin_from_settings(&settings).is_err());
        }
    }

    fn assert_fixture_origin_rejections() {
        for (index, wrong) in [
            (0, "http://localhost:8123"),
            (0, "http://127.0.0.1:8123/path"),
            (0, "http://127.0.0.1:8123?mode=test"),
            (1, "http://192.0.2.1:8234"),
        ] {
            let mut settings = FIXTURE_SETTINGS;
            settings[index].1 = wrong;
            assert!(origin_from_settings(&settings).is_err());
        }
    }

    #[test]
    fn appium_fixture_origin_requires_exact_loopback_test_configuration() {
        assert!(matches!(origin_from_settings(&[]), Ok(None)));
        let selected = origin_from_settings(&FIXTURE_SETTINGS).ok().flatten();
        assert_eq!(selected.as_deref(), Some("http://127.0.0.1:8123"));
        assert_fixture_discriminants();
        assert_fixture_origin_rejections();
    }

    #[test]
    fn approved_server_is_checked_once_without_exposing_other_device_fields() {
        let grouped = approved_servers(["first", "second"].map(fixture_profile).to_vec());
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped.values().next().unwrap(), &vec!["first", "second"]);
        let encoded = json!(fixture_health_snapshot()).to_string();
        assert!(!encoded.contains("server_url") && !encoded.contains("emulator-"));
    }
}
