//! Typed environment configuration. Persisted project identities remain unchanged.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{env, path::PathBuf, time::Duration};

#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub project_id: String,
    pub folder: PathBuf,
}
/// A caller or operator-action rejection, safe to report without provider payloads.
#[derive(Debug)]
pub struct Rejected(pub &'static str);
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Rejected {}

pub fn validate_id(id: &str) -> Result<()> {
    let b = id.as_bytes();
    ensure!(
        !b.is_empty()
            && b.len() <= 63
            && b[0].is_ascii_lowercase()
            && b.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-')),
        Rejected("invalid project_id")
    );
    Ok(())
}
#[derive(Clone, Debug)]
pub struct Settings {
    pub workspace: PathBuf,
    pub state: PathBuf,
    pub command: PathBuf,
    pub max_processes: usize,
    pub idle: Duration,
    pub sweep: Duration,
    pub projects: Vec<Project>,
}
pub fn read(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.to_owned())
}
pub fn number(name: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let n: u64 = read(name, &default.to_string())
        .parse()
        .with_context(|| format!("invalid {name}"))?;
    ensure!((min..=max).contains(&n), "invalid {name} range");
    Ok(n)
}
pub fn flag(name: &str, default: bool) -> Result<bool> {
    match read(name, if default { "true" } else { "false" }).as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => anyhow::bail!("invalid {name}"),
    }
}
impl Settings {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            workspace: read("SERVER_MOUNT_PATH", "/workspace").into(),
            state: read("SERENA_STATE_ROOT", "/var/lib/briareus/serena").into(),
            command: read("SERENA_COMMAND", "/opt/serena/.venv/bin/serena").into(),
            max_processes: number("SERENA_MAX_PROCESSES", 0, 0, 64)? as usize,
            idle: Duration::from_secs(number("SERENA_IDLE_SECONDS", 300, 30, 86400)?),
            sweep: Duration::from_secs(number("SERENA_REAP_INTERVAL_SECONDS", 15, 1, 3600)?),
            projects: serde_json::from_str(&read("SERENA_PROJECTS", "[]"))
                .context("invalid SERENA_PROJECTS")?,
        })
    }
}
