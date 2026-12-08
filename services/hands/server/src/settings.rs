use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{env, path::PathBuf, time::Duration};

#[derive(Clone, Debug)]
pub struct Settings {
    pub workspace_root: PathBuf,
    pub home: PathBuf,
    pub cache_root: Option<PathBuf>,
    pub shell: String,
    pub path: String,
    pub lang: String,
    pub term: String,
    pub max_exec_output_bytes: usize,
    pub max_job_read_bytes: usize,
    pub max_job_log_bytes: u64,
    pub upload_max_bytes: u64,
    pub auto_cleanup_enabled: bool,
    pub cleanup_interval: Duration,
    pub job_retention_hours: u64,
    pub cleanup_batch_size: usize,
    pub build_cache_cleanup_enabled: bool,
    pub build_cache_cleanup_interval: Duration,
    pub build_cache_retention: crate::cache_ownership::RetentionPolicy,
    pub sccache_enabled: bool,
    pub sccache_cache_size_gib: u64,
}

fn read(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}
fn number(key: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let n: u64 = read(key, &default.to_string())
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid {key}"))?;
    ensure!((min..=max).contains(&n), "invalid {key} range");
    Ok(n)
}
fn flag(key: &str, default: bool) -> Result<bool> {
    match read(key, if default { "true" } else { "false" })
        .trim()
        .to_lowercase()
        .as_str()
    {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => anyhow::bail!("invalid {key}"),
    }
}
fn absolute(key: &str, default: &str) -> Result<PathBuf> {
    let path = PathBuf::from(read(key, default));
    ensure!(path.is_absolute(), "{key} must be absolute");
    Ok(path)
}
impl Settings {
    pub fn from_env() -> Result<Self> {
        Ok(Self {
            workspace_root: absolute("SERVER_MOUNT_PATH", "/workspace")?,
            home: absolute("TERMINAL_HOME", "/home/agent")?,
            cache_root: env::var_os("TERMINAL_CACHE_ROOT")
                .map(PathBuf::from)
                .map(|p| {
                    ensure!(p.is_absolute(), "TERMINAL_CACHE_ROOT must be absolute");
                    Ok(p)
                })
                .transpose()?,
            shell: read("TERMINAL_SHELL", "/bin/bash").trim().into(),
            path: read(
                "TERMINAL_PATH",
                "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            )
            .trim()
            .into(),
            lang: read("TERMINAL_LANG", "C.UTF-8").trim().into(),
            term: read("TERMINAL_TERM", "xterm-256color").trim().into(),
            max_exec_output_bytes: number(
                "TERMINAL_MAX_EXEC_OUTPUT_BYTES",
                2 * 1024 * 1024,
                1024,
                64 * 1024 * 1024,
            )? as usize,
            max_job_read_bytes: number(
                "TERMINAL_MAX_JOB_READ_BYTES",
                1024 * 1024,
                1024,
                16 * 1024 * 1024,
            )? as usize,
            max_job_log_bytes: number(
                "TERMINAL_MAX_JOB_LOG_BYTES",
                256 * 1024 * 1024,
                1024 * 1024,
                8 * 1024 * 1024 * 1024,
            )?,
            upload_max_bytes: number(
                "FILE_UPLOAD_MAX_BYTES",
                8 * 1024 * 1024 * 1024,
                1024 * 1024,
                64 * 1024 * 1024 * 1024,
            )?,
            auto_cleanup_enabled: flag("TERMINAL_AUTO_CLEANUP_ENABLED", true)?,
            cleanup_interval: Duration::from_secs(number(
                "TERMINAL_CLEANUP_INTERVAL_SECONDS",
                3600,
                10,
                86400,
            )?),
            job_retention_hours: number("TERMINAL_JOB_RETENTION_HOURS", 168, 24, 87600)?,
            cleanup_batch_size: number("TERMINAL_CLEANUP_BATCH_SIZE", 1000, 1, 10000)? as usize,
            build_cache_cleanup_enabled: flag("TERMINAL_BUILD_CACHE_AUTO_CLEANUP_ENABLED", false)?,
            build_cache_cleanup_interval: Duration::from_secs(number(
                "TERMINAL_BUILD_CACHE_CLEANUP_INTERVAL_SECONDS",
                3600,
                60,
                86400,
            )?),
            build_cache_retention: crate::cache_ownership::RetentionPolicy::from_env()?,
            sccache_enabled: flag("TERMINAL_SCCACHE_ENABLED", false)?,
            sccache_cache_size_gib: number("TERMINAL_SCCACHE_CACHE_SIZE_GIB", 5, 1, 64)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub max_concurrent_processes: usize,
    pub max_exec_timeout_seconds: u64,
    pub max_job_runtime_seconds: u64,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            max_concurrent_processes: 16,
            max_exec_timeout_seconds: 21600,
            max_job_runtime_seconds: 43200,
        }
    }
}
impl Policy {
    pub fn validate(self) -> Result<Self> {
        ensure!(
            (1..=256).contains(&self.max_concurrent_processes),
            "invalid process limit"
        );
        ensure!(
            (1..=86400).contains(&self.max_exec_timeout_seconds),
            "invalid exec timeout"
        );
        ensure!(
            (1..=604800).contains(&self.max_job_runtime_seconds),
            "invalid job timeout"
        );
        Ok(self)
    }
}
