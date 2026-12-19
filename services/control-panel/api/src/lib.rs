//! Native Control Panel API: accounts, persistence, administration and realtime.
pub mod crypto;
pub mod database;
pub mod migrations;

pub mod accounts;
pub mod admin;
pub mod admin_hands;
pub mod admin_settings;
pub mod appium_admin;
pub mod dependencies;
pub mod events;
pub mod files;
pub mod frontend_telemetry;
pub mod grafana_policy;
pub mod identity;
pub mod internal;
#[cfg(feature = "local-ui-dev")]
pub mod local_ui_dev;
pub mod playwright_admin;
pub mod policies;
mod private_http;
pub mod provider_verify;
pub mod realtime;
pub mod runtime;
mod runtime_reconciliation;
pub mod server_admin;
pub mod skills;
pub mod snapshots;

#[cfg(any(test, feature = "local-ui-dev"))]
use crate::database::Database;

#[cfg(any(test, feature = "local-ui-dev"))]
#[path = "../tests/native/schema_fixture.rs"]
pub(crate) mod schema_fixture;

#[cfg(test)]
mod acceptance;
pub mod wire;
mod workspace_admission;
