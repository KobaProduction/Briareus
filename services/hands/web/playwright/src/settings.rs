//! Typed environment configuration for the existing Playwright owner.
use crate::{cdp::Endpoint, lifecycle::Deadlines};
use std::{env, path::PathBuf, time::Duration};
use thiserror::Error;

#[derive(Debug, Error)]
#[error("invalid Playwright configuration: {0}")]
pub struct SettingsError(pub &'static str);
type Result<T> = std::result::Result<T, SettingsError>;

#[derive(Clone)]
pub struct Settings {
    pub cdp_url: String,
    pub endpoint: Endpoint,
    pub control_url: String,
    pub control_token: String,
    pub workspace: PathBuf,
    pub profile_dir: PathBuf,
    pub transfer_dir: PathBuf,
    pub executable_path: String,
    pub timezone: String,
    pub timeout: Duration,
    pub click_timeout: Duration,
    pub deadlines: Deadlines,
    pub developer_sync_timeout: Duration,
    pub idle_cleanup_interval: Duration,
    pub max_snapshot_text_chars: usize,
    pub max_snapshot_elements: usize,
}
fn read(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}
fn number(name: &'static str, default: u64, min: u64, max: u64) -> Result<u64> {
    let value = read(name, &default.to_string())
        .parse()
        .map_err(|_| SettingsError(name))?;
    if !(min..=max).contains(&value) {
        return Err(SettingsError(name));
    }
    Ok(value)
}
fn seconds(name: &'static str, default: f64, min: f64, max: f64) -> Result<Duration> {
    let value = read(name, &default.to_string())
        .parse::<f64>()
        .map_err(|_| SettingsError(name))?;
    if !value.is_finite() || !(min..=max).contains(&value) {
        return Err(SettingsError(name));
    }
    Ok(Duration::from_secs_f64(value))
}
fn ms(name: &'static str, default: u64, min: u64, max: u64) -> Result<Duration> {
    Ok(Duration::from_millis(number(name, default, min, max)?))
}
struct EndpointSettings {
    cdp_url: String,
    endpoint: Endpoint,
    control_url: String,
    control_token: String,
    workspace: PathBuf,
    profile_dir: PathBuf,
    transfer_dir: PathBuf,
    executable_path: String,
    timezone: String,
}

struct TimingSettings {
    timeout: Duration,
    click_timeout: Duration,
    deadlines: Deadlines,
    developer_sync_timeout: Duration,
    idle_cleanup_interval: Duration,
}

struct SnapshotSettings {
    text_chars: usize,
    elements: usize,
}

fn absolute_setting(name: &'static str, default: &str) -> Result<PathBuf> {
    let path = PathBuf::from(read(name, default));
    if !path.is_absolute() {
        return Err(SettingsError(name));
    }
    Ok(path)
}

fn environment_timezone() -> String {
    let timezone = read("TZ", "UTC").trim().to_owned();
    if timezone.is_empty() {
        "UTC".into()
    } else {
        timezone
    }
}

fn control_token() -> Result<String> {
    let token = read("BROWSER_CONTROL_TOKEN", "");
    if token.is_empty() {
        Err(SettingsError("BROWSER_CONTROL_TOKEN"))
    } else {
        Ok(token)
    }
}

impl EndpointSettings {
    fn from_env() -> Result<Self> {
        let cdp_url = read("BROWSER_CDP_URL", "http://chromium:9222");
        let endpoint = Endpoint::parse(&cdp_url).map_err(|_| SettingsError("BROWSER_CDP_URL"))?;
        Ok(Self {
            cdp_url: cdp_url.trim_end_matches('/').into(),
            endpoint,
            control_url: read("BROWSER_CONTROL_URL", "http://chromium:9001/RPC2"),
            control_token: control_token()?,
            workspace: absolute_setting("SERVER_MOUNT_PATH", "/workspace")?,
            profile_dir: absolute_setting("BROWSER_PROFILE_PATH", "/browser/profile")?,
            transfer_dir: PathBuf::from(read("TMPDIR", "/tmp/briareus-browser-transfers")),
            executable_path: read("BROWSER_EXECUTABLE_PATH", "/usr/bin/chromium")
                .trim()
                .into(),
            timezone: environment_timezone(),
        })
    }

    fn complete(self, timing: TimingSettings, snapshot: SnapshotSettings) -> Settings {
        Settings {
            cdp_url: self.cdp_url,
            endpoint: self.endpoint,
            control_url: self.control_url,
            control_token: self.control_token,
            workspace: self.workspace,
            profile_dir: self.profile_dir,
            transfer_dir: self.transfer_dir,
            executable_path: self.executable_path,
            timezone: self.timezone,
            timeout: timing.timeout,
            click_timeout: timing.click_timeout,
            deadlines: timing.deadlines,
            developer_sync_timeout: timing.developer_sync_timeout,
            idle_cleanup_interval: timing.idle_cleanup_interval,
            max_snapshot_text_chars: snapshot.text_chars,
            max_snapshot_elements: snapshot.elements,
        }
    }
}

impl TimingSettings {
    fn from_env() -> Result<Self> {
        Ok(Self {
            timeout: ms("BROWSER_TIMEOUT_MS", 30_000, 1_000, 120_000)?,
            click_timeout: ms("BROWSER_CLICK_TIMEOUT_MS", 10_000, 1_000, 120_000)?,
            deadlines: Deadlines {
                connect: ms("BROWSER_CDP_CONNECT_TIMEOUT_MS", 20_000, 1_000, 120_000)?,
                startup: ms("BROWSER_STARTUP_TIMEOUT_MS", 45_000, 5_000, 180_000)?,
                reconnect_backoff: seconds(
                    "BROWSER_IDLE_RECONNECT_BACKOFF_SECONDS",
                    60.,
                    10.,
                    600.,
                )?,
            },
            developer_sync_timeout: ms("BROWSER_DEVELOPER_SYNC_TIMEOUT_MS", 7_500, 1_000, 120_000)?,
            idle_cleanup_interval: seconds("BROWSER_IDLE_CLEANUP_INTERVAL_SECONDS", 10., 1., 600.)?,
        })
    }
}

impl SnapshotSettings {
    fn from_env() -> Result<Self> {
        Ok(Self {
            text_chars: number("BROWSER_MAX_SNAPSHOT_TEXT_CHARS", 30_000, 1_000, 200_000)? as usize,
            elements: number("BROWSER_MAX_SNAPSHOT_ELEMENTS", 250, 10, 2_000)? as usize,
        })
    }
}

impl Settings {
    pub fn from_env() -> Result<Self> {
        let endpoint = EndpointSettings::from_env()?;
        let timing = TimingSettings::from_env()?;
        let snapshot = SnapshotSettings::from_env()?;
        Ok(endpoint.complete(timing, snapshot))
    }
}
