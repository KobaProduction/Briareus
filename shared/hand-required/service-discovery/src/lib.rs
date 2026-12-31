//! Shared V1 Valkey inventory and short-lived instance registration for Rust Hands.
//! No provider-specific service identity or user grant authority.
use std::{sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::{Mutex, watch},
    time::{Instant, MissedTickBehavior, interval_at, timeout},
};
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("Invalid service discovery configuration")]
    Configuration,
    #[error("Service discovery transport unavailable")]
    Transport,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceIdentity {
    pub id: String,
    pub name: String,
    pub group: String,
}

fn valid_service_slug(slug: &str, max: usize) -> bool {
    !slug.is_empty()
        && slug.len() <= max
        && slug.as_bytes()[0].is_ascii_lowercase()
        && slug
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn valid_segment(value: &str, colon: bool) -> bool {
    !value.is_empty()
        && value.bytes().all(|ch| {
            ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_') || colon && ch == b':'
        })
}

fn parse_valkey_endpoint(config: &DiscoveryConfig) -> Result<(String, u16), DiscoveryError> {
    let url = Url::parse(&config.valkey_url).map_err(|_| DiscoveryError::Configuration)?;
    if url.scheme() != "redis"
        || url.username() != ""
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
        || url.path() != "/0"
    {
        return Err(DiscoveryError::Configuration);
    }
    Ok((
        url.host_str().unwrap().to_owned(),
        url.port().unwrap_or(6379),
    ))
}

fn valid_bounded_segment(value: &str, max: usize, colon: bool) -> bool {
    value.len() <= max && valid_segment(value, colon)
}

fn registry_endpoint(
    config: &DiscoveryConfig,
    instance_id: &str,
) -> Result<(String, u16), DiscoveryError> {
    let endpoint = parse_valkey_endpoint(config)?;
    if config.password.is_empty()
        || !valid_bounded_segment(&config.username, 64, false)
        || !valid_bounded_segment(&config.namespace, 64, true)
        || !valid_bounded_segment(&config.environment, 63, false)
        || instance_id.len() != 32
        || !instance_id.bytes().all(|ch| ch.is_ascii_hexdigit())
    {
        return Err(DiscoveryError::Configuration);
    }
    Ok(endpoint)
}

fn reader_endpoint(config: &DiscoveryConfig) -> Result<(String, u16), DiscoveryError> {
    let endpoint = parse_valkey_endpoint(config)?;
    if config.password.is_empty()
        || config.username.is_empty()
        || !valid_segment(&config.namespace, true)
        || !valid_segment(&config.environment, false)
    {
        return Err(DiscoveryError::Configuration);
    }
    Ok(endpoint)
}

impl ServiceIdentity {
    pub fn new(id: &str, name: &str, group: &str) -> Result<Self, DiscoveryError> {
        if !valid_service_slug(id, 54)
            || !valid_service_slug(group, 63)
            || matches!(group, "api" | "admin" | "health" | "internal")
            || name.trim().is_empty()
            || name.len() > 80
        {
            return Err(DiscoveryError::Configuration);
        }
        Ok(Self {
            id: id.to_owned(),
            name: name.to_owned(),
            group: group.to_owned(),
        })
    }

    pub fn mcp_path(&self) -> String {
        if self.id == self.group {
            format!("/{}/mcp", self.group)
        } else {
            format!("/{}/{}/mcp", self.group, self.id)
        }
    }

    pub fn internal_origin(&self) -> String {
        format!("http://{}-mcp-hand:8000", self.id)
    }
}

const IO_TIMEOUT: Duration = Duration::from_secs(1);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);
const RENEW_INTERVAL: Duration = Duration::from_secs(5);
const INVENTORY_BATCH: usize = 32;

#[derive(Clone, Copy)]
struct RegistryTiming {
    connect: Duration,
    socket: Duration,
    failure_grace: Duration,
    warning_interval: Duration,
}
fn registry_timeout_setting(
    key: &str,
    default: f64,
    min: f64,
    max: f64,
) -> Result<Duration, DiscoveryError> {
    let number = match std::env::var(key) {
        Ok(value) => value
            .parse::<f64>()
            .map_err(|_| DiscoveryError::Configuration)?,
        Err(std::env::VarError::NotPresent) => default,
        Err(_) => return Err(DiscoveryError::Configuration),
    };
    if !(min..=max).contains(&number) {
        return Err(DiscoveryError::Configuration);
    }
    Ok(Duration::from_secs_f64(number))
}

const CONNECT_TIMEOUT_ENV: &str = "VALKEY_REGISTRY_CONNECT_TIMEOUT_SECONDS";
const SOCKET_TIMEOUT_ENV: &str = "VALKEY_REGISTRY_SOCKET_TIMEOUT_SECONDS";
const FAILURE_GRACE_ENV: &str = "VALKEY_REGISTRY_FAILURE_GRACE_SECONDS";
const WARNING_INTERVAL_ENV: &str = "VALKEY_REGISTRY_WARNING_INTERVAL_SECONDS";

impl RegistryTiming {
    fn from_env() -> Result<Self, DiscoveryError> {
        Ok(Self {
            connect: registry_timeout_setting(CONNECT_TIMEOUT_ENV, 1.0, 0.1, 5.0)?,
            socket: registry_timeout_setting(SOCKET_TIMEOUT_ENV, 1.0, 0.1, 5.0)?,
            failure_grace: registry_timeout_setting(FAILURE_GRACE_ENV, 15.0, 0.0, 300.0)?,
            warning_interval: registry_timeout_setting(WARNING_INTERVAL_ENV, 300.0, 15.0, 3600.0)?,
        })
    }
}

/// State is bounded to one failure episode per instance, not one log per retry.
#[derive(Default)]
struct FailureEpisode {
    started: Option<Instant>,
    last_warning: Option<Instant>,
    attempts: u64,
}
impl FailureEpisode {
    fn failed(&mut self, now: Instant, timing: RegistryTiming) -> bool {
        let start = *self.started.get_or_insert(now);
        self.attempts = self.attempts.saturating_add(1);
        if now.duration_since(start) >= timing.failure_grace
            && self
                .last_warning
                .is_none_or(|last| now.duration_since(last) >= timing.warning_interval)
        {
            self.last_warning = Some(now);
            true
        } else {
            false
        }
    }
    fn recovered(&mut self, now: Instant) -> Option<(Duration, u64)> {
        let started = self.started.take()?;
        let attempts = self.attempts;
        self.last_warning = None;
        self.attempts = 0;
        Some((now.duration_since(started), attempts))
    }
}

fn encode_command(payload: &mut Vec<u8>, arguments: &[&str]) {
    payload.extend_from_slice(format!("*{}\r\n", arguments.len()).as_bytes());
    for arg in arguments {
        payload.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        payload.extend_from_slice(arg.as_bytes());
        payload.extend_from_slice(b"\r\n");
    }
}

#[derive(Clone)]
pub struct DiscoveryConfig {
    pub enabled: bool,
    pub valkey_url: String,
    pub username: String,
    pub password: String,
    pub namespace: String,
    pub environment: String,
}

#[derive(Clone)]
pub struct DiscoveryRegistry {
    host: String,
    port: u16,
    username: String,
    password: String,
    inventory_key: String,
    lease_key: String,
    inventory: String,
    service_id: String,
    timing: RegistryTiming,
    connection: Arc<Mutex<Option<BufReader<TcpStream>>>>,
}

impl DiscoveryRegistry {
    pub fn new(
        config: DiscoveryConfig,
        service: &ServiceIdentity,
        instance_id: &str,
    ) -> Result<Option<Self>, DiscoveryError> {
        if !config.enabled {
            return Ok(None);
        }
        ServiceIdentity::new(&service.id, &service.name, &service.group)?;
        let endpoint = registry_endpoint(&config, instance_id)?;
        Ok(Some(Self::validated(
            config,
            service,
            instance_id,
            endpoint,
        )?))
    }

    fn validated(
        config: DiscoveryConfig,
        service: &ServiceIdentity,
        instance_id: &str,
        (host, port): (String, u16),
    ) -> Result<Self, DiscoveryError> {
        let prefix = format!("{}:services:{}:", config.namespace, config.environment);
        Ok(Self {
            host,
            port,
            username: config.username,
            password: config.password,
            inventory_key: format!("{prefix}inventory:{}", service.id),
            lease_key: format!("{prefix}lease:{}:{instance_id}", service.id),
            inventory: serde_json::to_string(service).map_err(|_| DiscoveryError::Configuration)?,
            service_id: service.id.clone(),
            timing: RegistryTiming::from_env()?,
            connection: Arc::new(Mutex::new(None)),
        })
    }

    async fn authenticate(&self, stream: &mut BufReader<TcpStream>) -> Result<(), DiscoveryError> {
        let mut payload = Vec::new();
        encode_command(&mut payload, &["AUTH", &self.username, &self.password]);
        timeout(self.timing.socket, async {
            stream
                .get_mut()
                .write_all(&payload)
                .await
                .map_err(|_| DiscoveryError::Transport)?;
            Self::expect_reply(stream, b"+OK\r\n").await
        })
        .await
        .map_err(|_| DiscoveryError::Transport)??;
        Ok(())
    }

    async fn connected(&self) -> Result<BufReader<TcpStream>, DiscoveryError> {
        let stream = timeout(
            self.timing.connect,
            TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| DiscoveryError::Transport)?
        .map_err(|_| DiscoveryError::Transport)?;
        stream
            .set_nodelay(true)
            .map_err(|_| DiscoveryError::Transport)?;
        let mut stream = BufReader::new(stream);
        self.authenticate(&mut stream).await?;
        Ok(stream)
    }

    async fn expect_reply(
        stream: &mut BufReader<TcpStream>,
        expected: &[u8],
    ) -> Result<(), DiscoveryError> {
        let mut answer = [0u8; 5];
        let answer = &mut answer[..expected.len()];
        stream
            .read_exact(answer)
            .await
            .map_err(|_| DiscoveryError::Transport)?;
        if answer == expected {
            Ok(())
        } else {
            Err(DiscoveryError::Transport)
        }
    }

    fn renewal_commands(&self) -> Vec<u8> {
        let mut payload = Vec::new();
        // Each live replica refreshes the same record. Withdrawing one replica
        // removes only its lease. The final replica leaves no permanent key.
        encode_command(
            &mut payload,
            &["SET", &self.inventory_key, &self.inventory, "EX", "60"],
        );
        encode_command(&mut payload, &["SET", &self.lease_key, "1", "EX", "20"]);
        payload
    }

    async fn renew(&self, stream: &mut BufReader<TcpStream>) -> Result<(), DiscoveryError> {
        let payload = self.renewal_commands();
        timeout(self.timing.socket, async {
            stream
                .get_mut()
                .write_all(&payload)
                .await
                .map_err(|_| DiscoveryError::Transport)?;
            Self::expect_reply(stream, b"+OK\r\n").await?;
            Self::expect_reply(stream, b"+OK\r\n").await
        })
        .await
        .map_err(|_| DiscoveryError::Transport)?
    }

    pub async fn announce(&self) -> Result<(), DiscoveryError> {
        let mut slot = self.connection.lock().await;
        // Remove the socket before awaiting I/O. Failed or cancelled operations
        // never return a partially consumed RESP stream to the next renewal.
        let mut stream = match slot.take() {
            Some(stream) => stream,
            None => self.connected().await?,
        };
        self.renew(&mut stream).await?;
        *slot = Some(stream);
        Ok(())
    }

    async fn delete_lease_reply(
        &self,
        stream: &mut BufReader<TcpStream>,
    ) -> Result<[u8; 4], DiscoveryError> {
        let mut payload = Vec::new();
        encode_command(&mut payload, &["DEL", &self.lease_key]);
        stream
            .get_mut()
            .write_all(&payload)
            .await
            .map_err(|_| DiscoveryError::Transport)?;
        let mut answer = [0; 4];
        stream
            .read_exact(&mut answer)
            .await
            .map_err(|_| DiscoveryError::Transport)?;
        Ok(answer)
    }

    async fn remove_lease(&self, stream: &mut BufReader<TcpStream>) -> Result<(), DiscoveryError> {
        let answer = timeout(self.timing.socket, self.delete_lease_reply(stream))
            .await
            .map_err(|_| DiscoveryError::Transport)??;
        if matches!(&answer, b":0\r\n" | b":1\r\n") {
            Ok(())
        } else {
            Err(DiscoveryError::Transport)
        }
    }

    pub async fn withdraw(&self) -> Result<(), DiscoveryError> {
        let mut slot = self.connection.lock().await;
        let mut stream = match slot.take() {
            Some(stream) => stream,
            None => self.connected().await?,
        };
        self.remove_lease(&mut stream).await
    }

    async fn report_renewal(&self, failure: &mut FailureEpisode) {
        if self.announce().await.is_err() {
            if failure.failed(Instant::now(), self.timing) {
                eprintln!(
                    "Service registration unavailable service={} failed_attempts={}",
                    self.service_id, failure.attempts
                );
            }
        } else if let Some((duration, attempts)) = failure.recovered(Instant::now()) {
            eprintln!(
                "Service registration recovered service={} failed_attempts={} outage_seconds={:.1}",
                self.service_id,
                attempts,
                duration.as_secs_f64()
            );
        }
    }

    async fn cleanup_registration(&self) {
        if self.withdraw().await.is_err() {
            eprintln!(
                "Service lease cleanup unavailable service={}",
                self.service_id
            );
        }
    }

    async fn renew_until_stopped(&self, mut stop: watch::Receiver<bool>) {
        let mut failure = FailureEpisode::default();
        let mut ticks = interval_at(Instant::now() + RENEW_INTERVAL, RENEW_INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            if *stop.borrow() {
                break;
            }
            tokio::select! {
                biased;
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() { break; }
                },
                _ = ticks.tick() => self.report_renewal(&mut failure).await,
            }
        }
        self.cleanup_registration().await;
    }

    pub fn launch(self: Arc<Self>, stop: watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            // The caller already announced before exposing its private listener.
            self.renew_until_stopped(stop).await;
        })
    }
}

mod reader;
pub use reader::DiscoveryReader;
