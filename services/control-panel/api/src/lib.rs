//! Native Control Panel API: accounts, persistence, administration and realtime.
pub mod crypto;
pub mod database;
pub mod migrations;

pub mod accounts;
pub mod admin;
pub mod admin_hands;
pub mod admin_settings;
pub mod appium_admin;
pub mod audit;
pub mod dependencies;
pub mod events;
pub mod files;
pub mod frontend_telemetry;
pub mod grafana_policy;
pub mod identity;
pub mod internal;
pub mod playwright_admin;
pub mod policies;
pub mod provider_verify;
pub mod realtime;
pub mod runtime;
pub mod server_admin;
pub mod skills;
pub mod snapshots;

#[cfg(test)]
mod acceptance;
pub mod wire;
