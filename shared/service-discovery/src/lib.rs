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
            || matches!(group, "api" | "admin" | "health")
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

    async fn renew(&self, stream: &mut BufReader<TcpStream>) -> Result<(), DiscoveryError> {
        let mut payload = Vec::new();
        encode_command(&mut payload, &["SET", &self.inventory_key, &self.inventory]);
        encode_command(&mut payload, &["SET", &self.lease_key, "1", "EX", "20"]);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_registry_timing() -> RegistryTiming {
        RegistryTiming {
            connect: Duration::from_secs(1),
            socket: Duration::from_secs(1),
            failure_grace: Duration::from_secs(15),
            warning_interval: Duration::from_secs(300),
        }
    }

    fn disabled_config() -> DiscoveryConfig {
        DiscoveryConfig {
            enabled: false,
            valkey_url: String::new(),
            username: String::new(),
            password: String::new(),
            namespace: String::new(),
            environment: String::new(),
        }
    }

    fn unsafe_enabled_config(mut config: DiscoveryConfig) -> DiscoveryConfig {
        config.enabled = true;
        config.valkey_url = "redis://user:pass@valkey:6379/0".into();
        config.username = "default".into();
        config.password = "secret".into();
        config.namespace = "briareus:v1".into();
        config.environment = "production".into();
        config
    }

    #[test]
    fn registration_warning_is_bounded_and_recovery_resets_episode() {
        let timing = sample_registry_timing();
        let start = Instant::now();
        let mut failure = FailureEpisode::default();
        for elapsed in [0, 5, 10] {
            assert!(!failure.failed(start + Duration::from_secs(elapsed), timing));
        }
        assert!(failure.failed(start + Duration::from_secs(15), timing));
        assert!(!failure.failed(start + Duration::from_secs(20), timing));
        assert!(failure.failed(start + Duration::from_secs(315), timing));
        assert_eq!(
            failure.recovered(start + Duration::from_secs(320)),
            Some((Duration::from_secs(320), 6))
        );
        assert!(
            failure
                .recovered(start + Duration::from_secs(321))
                .is_none()
        );
        assert!(!failure.failed(start + Duration::from_secs(322), timing));
    }

    #[test]
    fn resp_reader_rejects_oversized_and_malformed_boundaries() {
        assert_eq!(resp_length(b"$8192", b'$', 8192).unwrap(), 8192);
        assert!(resp_length(b"$8193", b'$', 8192).is_err());
        assert!(resp_length(b"*-1", b'*', 1024).is_err());
        let mut bytes = vec![b'x'; 510];
        assert!(DiscoveryReader::append_resp_chunk(&mut bytes, b"aa\r\n").is_err());
        assert!(DiscoveryReader::finish_resp_line(b"bad\n".to_vec()).is_err());
        assert_eq!(
            DiscoveryReader::finish_resp_line(b"ok\r\n".to_vec()).unwrap(),
            b"ok"
        );
    }

    #[test]
    fn scan_cursor_rejects_invalid_or_unbounded_values() {
        assert_eq!(
            DiscoveryReader::validated_scan_cursor(Some("0".into())).unwrap(),
            "0"
        );
        for invalid in [None, Some("x".into()), Some("2".repeat(25))] {
            assert!(DiscoveryReader::validated_scan_cursor(invalid).is_err());
        }
    }

    #[test]
    fn identity_is_provider_generic_and_fail_closed() {
        let github = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
        assert_eq!(github.id, "github");
        assert_eq!(github.mcp_path(), "/svc/github/mcp");
        assert_eq!(
            ServiceIdentity::new("server", "Server", "infrastructure")
                .unwrap()
                .mcp_path(),
            "/infrastructure/server/mcp"
        );
        assert_eq!(github.internal_origin(), "http://github-mcp-hand:8000");
        assert!(ServiceIdentity::new("GITHUB", "GitHub", "svc").is_err());
        assert!(ServiceIdentity::new("github", "GitHub", "admin").is_err());
        assert!(ServiceIdentity::new("github", "", "svc").is_err());
    }

    #[test]
    fn disabled_skips_valkey_and_rejects_unsafe_config() {
        let config = disabled_config();
        let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
        assert!(
            DiscoveryRegistry::new(config.clone(), &identity, "not-instance")
                .unwrap()
                .is_none()
        );
        assert!(
            DiscoveryRegistry::new(
                unsafe_enabled_config(config),
                &identity,
                "a".repeat(32).as_str()
            )
            .is_err()
        );
    }
}

/// Read-only discovery snapshot client used by the Gateway. It owns no leases.
/// SCAN is bounded and results require an independent HTTP /health/discovery probe.
#[derive(Clone)]
pub struct DiscoveryReader {
    host: String,
    port: u16,
    username: String,
    password: String,
    prefix: String,
}

struct ScanPage {
    next: String,
    keys: Vec<String>,
}

fn resp_length(line: &[u8], marker: u8, max: usize) -> Result<usize, DiscoveryError> {
    let digits = line
        .strip_prefix(&[marker])
        .ok_or(DiscoveryError::Transport)?;
    std::str::from_utf8(digits)
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value <= max)
        .ok_or(DiscoveryError::Transport)
}

impl DiscoveryReader {
    pub fn new(config: &DiscoveryConfig) -> Result<Self, DiscoveryError> {
        let (host, port) = reader_endpoint(config)?;
        Ok(Self {
            host,
            port,
            username: config.username.clone(),
            password: config.password.clone(),
            prefix: format!("{}:services:{}:", config.namespace, config.environment),
        })
    }

    async fn connect(&self) -> Result<tokio::io::BufReader<TcpStream>, DiscoveryError> {
        let stream = timeout(
            IO_TIMEOUT,
            TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| DiscoveryError::Transport)?
        .map_err(|_| DiscoveryError::Transport)?;
        stream
            .set_nodelay(true)
            .map_err(|_| DiscoveryError::Transport)?;
        let mut stream = tokio::io::BufReader::new(stream);
        self.send(&mut stream, &["AUTH", &self.username, &self.password])
            .await?;
        let answer = Self::line(&mut stream).await?;
        if answer != b"+OK" {
            return Err(DiscoveryError::Transport);
        }
        Ok(stream)
    }

    async fn send(
        &self,
        stream: &mut tokio::io::BufReader<TcpStream>,
        arguments: &[&str],
    ) -> Result<(), DiscoveryError> {
        let mut data = format!("*{}\r\n", arguments.len()).into_bytes();
        for arg in arguments {
            if arg.len() > 1024 {
                return Err(DiscoveryError::Configuration);
            }
            data.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            data.extend_from_slice(arg.as_bytes());
            data.extend_from_slice(b"\r\n");
        }
        timeout(IO_TIMEOUT, stream.get_mut().write_all(&data))
            .await
            .map_err(|_| DiscoveryError::Transport)?
            .map_err(|_| DiscoveryError::Transport)
    }

    fn append_resp_chunk(
        line: &mut Vec<u8>,
        buffer: &[u8],
    ) -> Result<(usize, bool), DiscoveryError> {
        let end = buffer.iter().position(|byte| *byte == b'\n');
        let take = end.map_or(buffer.len(), |index| index + 1);
        if line.len() + take > 512 {
            return Err(DiscoveryError::Transport);
        }
        line.extend_from_slice(&buffer[..take]);
        Ok((take, end.is_some()))
    }

    fn finish_resp_line(mut line: Vec<u8>) -> Result<Vec<u8>, DiscoveryError> {
        if !line.ends_with(b"\r\n") {
            return Err(DiscoveryError::Transport);
        }
        line.truncate(line.len() - 2);
        Ok(line)
    }

    async fn read_bounded_line(
        stream: &mut BufReader<TcpStream>,
    ) -> Result<Vec<u8>, DiscoveryError> {
        let mut line = Vec::with_capacity(32);
        loop {
            let buffer = stream
                .fill_buf()
                .await
                .map_err(|_| DiscoveryError::Transport)?;
            if buffer.is_empty() {
                return Err(DiscoveryError::Transport);
            }
            let (take, complete) = Self::append_resp_chunk(&mut line, buffer)?;
            stream.consume(take);
            if complete {
                return Self::finish_resp_line(line);
            }
        }
    }

    async fn line(stream: &mut BufReader<TcpStream>) -> Result<Vec<u8>, DiscoveryError> {
        timeout(IO_TIMEOUT, Self::read_bounded_line(stream))
            .await
            .map_err(|_| DiscoveryError::Transport)?
    }

    async fn bulk(stream: &mut BufReader<TcpStream>) -> Result<Option<String>, DiscoveryError> {
        let header = Self::line(stream).await?;
        if header == b"$-1" {
            return Ok(None);
        }
        let size = resp_length(&header, b'$', 8192)?;
        let mut bytes = vec![0; size + 2];
        timeout(IO_TIMEOUT, stream.read_exact(&mut bytes))
            .await
            .map_err(|_| DiscoveryError::Transport)?
            .map_err(|_| DiscoveryError::Transport)?;
        if !bytes.ends_with(b"\r\n") {
            return Err(DiscoveryError::Transport);
        }
        bytes.truncate(size);
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| DiscoveryError::Transport)
    }

    fn validated_scan_cursor(value: Option<String>) -> Result<String, DiscoveryError> {
        let next = value.ok_or(DiscoveryError::Transport)?;
        if next.len() > 24 || !next.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(DiscoveryError::Transport);
        }
        Ok(next)
    }

    async fn scan_page(
        &self,
        stream: &mut BufReader<TcpStream>,
        pattern: &str,
        cursor: &str,
    ) -> Result<ScanPage, DiscoveryError> {
        self.send(stream, &["SCAN", cursor, "MATCH", pattern, "COUNT", "100"])
            .await?;
        if Self::line(stream).await? != b"*2" {
            return Err(DiscoveryError::Transport);
        }
        let next = Self::validated_scan_cursor(Self::bulk(stream).await?)?;
        let count = resp_length(&Self::line(stream).await?, b'*', 1024)?;
        let mut keys = Vec::with_capacity(count);
        for _ in 0..count {
            let key = Self::bulk(stream).await?.ok_or(DiscoveryError::Transport)?;
            if !key.starts_with(&self.prefix) {
                return Err(DiscoveryError::Transport);
            }
            keys.push(key);
        }
        Ok(ScanPage { next, keys })
    }

    /// Redis SCAN in bounded pages; a partial snapshot fails closed rather than
    /// silently claiming a provider is absent or allowing stale access.
    async fn scan(
        &self,
        stream: &mut BufReader<TcpStream>,
        pattern: &str,
        limit: usize,
    ) -> Result<Vec<String>, DiscoveryError> {
        let mut cursor = "0".to_owned();
        let mut keys = std::collections::BTreeSet::new();
        for _ in 0..128 {
            let page = self.scan_page(stream, pattern, &cursor).await?;
            for key in page.keys {
                keys.insert(key);
                if keys.len() > limit {
                    return Err(DiscoveryError::Transport);
                }
            }
            if page.next == "0" {
                return Ok(keys.into_iter().collect());
            }
            cursor = page.next;
        }
        Err(DiscoveryError::Transport)
    }

    pub async fn active_services(
        &self,
    ) -> Result<std::collections::BTreeSet<String>, DiscoveryError> {
        timeout(SNAPSHOT_TIMEOUT, self.active_services_inner())
            .await
            .map_err(|_| DiscoveryError::Transport)?
    }

    async fn active_services_inner(
        &self,
    ) -> Result<std::collections::BTreeSet<String>, DiscoveryError> {
        let prefix = format!("{}lease:", self.prefix);
        let mut stream = self.connect().await?;
        let keys = self
            .scan(&mut stream, &(prefix.clone() + "*"), 3000)
            .await?;
        let mut ids = std::collections::BTreeSet::new();
        for key in keys {
            let Some((id, instance)) = key
                .strip_prefix(&prefix)
                .and_then(|value| value.split_once(':'))
            else {
                return Err(DiscoveryError::Transport);
            };
            if !instance.is_empty() && ServiceIdentity::new(id, "candidate", "svc").is_ok() {
                ids.insert(id.to_owned());
            }
        }
        Ok(ids)
    }

    pub async fn inventory(&self) -> Result<Vec<ServiceIdentity>, DiscoveryError> {
        timeout(SNAPSHOT_TIMEOUT, self.inventory_inner())
            .await
            .map_err(|_| DiscoveryError::Transport)?
    }

    async fn request_inventory_batch(
        stream: &mut BufReader<TcpStream>,
        keys: &[String],
    ) -> Result<(), DiscoveryError> {
        let mut payload = Vec::new();
        for key in keys {
            if key.len() > 1024 {
                return Err(DiscoveryError::Transport);
            }
            encode_command(&mut payload, &["GET", key]);
        }
        timeout(IO_TIMEOUT, stream.get_mut().write_all(&payload))
            .await
            .map_err(|_| DiscoveryError::Transport)?
            .map_err(|_| DiscoveryError::Transport)
    }

    async fn collect_inventory_batch(
        stream: &mut BufReader<TcpStream>,
        keys: &[String],
        prefix: &str,
    ) -> Result<Vec<ServiceIdentity>, DiscoveryError> {
        let mut services = Vec::new();
        for key in keys {
            let Some(payload) = Self::bulk(stream).await? else {
                continue;
            };
            let identity: ServiceIdentity =
                serde_json::from_str(&payload).map_err(|_| DiscoveryError::Transport)?;
            let checked = ServiceIdentity::new(&identity.id, &identity.name, &identity.group)?;
            if key.strip_prefix(prefix) != Some(checked.id.as_str()) {
                return Err(DiscoveryError::Transport);
            }
            services.push(checked);
        }
        Ok(services)
    }

    async fn inventory_inner(&self) -> Result<Vec<ServiceIdentity>, DiscoveryError> {
        let prefix = format!("{}inventory:", self.prefix);
        let mut stream = self.connect().await?;
        let keys = self
            .scan(&mut stream, &(prefix.clone() + "*"), 1000)
            .await?;
        let mut services = Vec::new();
        for keys in keys.chunks(INVENTORY_BATCH) {
            Self::request_inventory_batch(&mut stream, keys).await?;
            services.extend(Self::collect_inventory_batch(&mut stream, keys, &prefix).await?);
        }
        Ok(services)
    }
}

#[cfg(test)]
mod reader_contracts {
    use super::*;
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        time::sleep,
    };

    async fn read_command(stream: &mut BufReader<TcpStream>) -> Option<Vec<String>> {
        let mut line = String::new();
        stream.read_line(&mut line).await.ok()?;
        let count: usize = line.strip_prefix('*')?.trim().parse().ok()?;
        let mut arguments = Vec::new();
        for _ in 0..count {
            arguments.push(read_argument(stream).await?);
        }
        Some(arguments)
    }

    fn fixture_config(port: u16) -> DiscoveryConfig {
        DiscoveryConfig {
            enabled: true,
            valkey_url: format!("redis://127.0.0.1:{port}/0"),
            username: "default".into(),
            password: "fixture".into(),
            namespace: "briareus:v1".into(),
            environment: "test".into(),
        }
    }

    fn fixture_registry(port: u16) -> DiscoveryRegistry {
        DiscoveryRegistry::new(
            fixture_config(port),
            &ServiceIdentity::new("github", "GitHub", "svc").unwrap(),
            &"a".repeat(32),
        )
        .unwrap()
        .unwrap()
    }

    async fn read_argument(stream: &mut BufReader<TcpStream>) -> Option<String> {
        let mut line = String::new();
        stream.read_line(&mut line).await.ok()?;
        let count: usize = line.strip_prefix('$')?.trim().parse().ok()?;
        let mut buf = vec![0; count + 2];
        stream.read_exact(&mut buf).await.ok()?;
        if !buf.ends_with(b"\r\n") {
            return None;
        }
        buf.truncate(count);
        String::from_utf8(buf).ok()
    }

    async fn authenticated_connection(listener: &tokio::net::TcpListener) -> BufReader<TcpStream> {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        assert_eq!(
            read_command(&mut socket).await.unwrap(),
            ["AUTH", "default", "fixture"]
        );
        socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
        socket
    }

    async fn assert_renewal_commands(stream: &mut BufReader<TcpStream>) {
        let inventory = read_command(stream).await.unwrap();
        assert_eq!(inventory[0], "SET");
        assert!(inventory[1].ends_with("inventory:github"));
        let lease = read_command(stream).await.unwrap();
        assert_eq!(lease[0], "SET");
        assert!(lease[1].contains("lease:github:"));
        assert_eq!(&lease[2..], ["1", "EX", "20"]);
    }

    async fn assert_lease_withdrawal(stream: &mut BufReader<TcpStream>) {
        let del = read_command(stream).await.unwrap();
        assert_eq!(del[0], "DEL");
        assert!(del[1].contains("lease:github:"));
        stream.get_mut().write_all(b":1\r\n").await.unwrap();
    }

    async fn serve_reused_registry_connection(listener: tokio::net::TcpListener) {
        let mut socket = authenticated_connection(&listener).await;
        for _ in 0..2 {
            assert_renewal_commands(&mut socket).await;
            socket.get_mut().write_all(b"+OK\r\n+OK\r\n").await.unwrap();
        }
        assert_lease_withdrawal(&mut socket).await;
    }

    async fn serve_ambiguous_registry_connection(listener: tokio::net::TcpListener) {
        for attempt in 0..2 {
            let mut socket = authenticated_connection(&listener).await;
            assert_renewal_commands(&mut socket).await;
            if attempt == 0 {
                // Incomplete reply is ambiguous; never reuse this RESP stream.
                socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
            } else {
                socket.get_mut().write_all(b"+OK\r\n+OK\r\n").await.unwrap();
                assert_lease_withdrawal(&mut socket).await;
            }
        }
    }

    async fn send_inventory_scan(stream: &mut BufReader<TcpStream>) {
        let one = "briareus:v1:services:test:inventory:github";
        let two = "briareus:v1:services:test:inventory:gitlab";
        let answer = format!(
            "*2\r\n$1\r\n0\r\n*2\r\n${}\r\n{one}\r\n${}\r\n{two}\r\n",
            one.len(),
            two.len()
        );
        stream.get_mut().write_all(answer.as_bytes()).await.unwrap();
        assert_eq!(read_command(stream).await.unwrap(), ["GET", one]);
        assert_eq!(read_command(stream).await.unwrap(), ["GET", two]);
    }

    async fn send_inventory_payloads(stream: &mut BufReader<TcpStream>) {
        let first = r#"{"id":"github","name":"GitHub","group":"svc"}"#;
        let second = r#"{"id":"gitlab","name":"GitLab","group":"svc"}"#;
        let answer = format!(
            "${}\r\n{first}\r\n${}\r\n{second}\r\n",
            first.len(),
            second.len()
        );
        stream.get_mut().write_all(answer.as_bytes()).await.unwrap();
    }

    async fn serve_inventory_connection(listener: tokio::net::TcpListener) {
        let mut socket = authenticated_connection(&listener).await;
        assert_eq!(read_command(&mut socket).await.unwrap()[0], "SCAN");
        send_inventory_scan(&mut socket).await;
        send_inventory_payloads(&mut socket).await;
    }

    async fn serve_slow_scan_connection(listener: tokio::net::TcpListener) {
        let mut socket = authenticated_connection(&listener).await;
        assert_eq!(read_command(&mut socket).await.unwrap()[0], "SCAN");
        for chunk in [b"*2\r\n".as_slice(), b"$1\r\n0\r\n", b"*0\r\n"] {
            sleep(Duration::from_millis(750)).await;
            if socket.get_mut().write_all(chunk).await.is_err() {
                break;
            }
        }
    }

    fn scan_fixture_reply(key: &str) -> Vec<u8> {
        format!("*2\r\n$1\r\n0\r\n*1\r\n${}\r\n{}\r\n", key.len(), key).into_bytes()
    }

    fn live_valkey_reply(values: &[String]) -> Vec<u8> {
        match values {
            [op, user, pwd] if op == "AUTH" && user == "default" && pwd == "fixture" => {
                b"+OK\r\n".to_vec()
            }
            [op, _, _, pattern, _, _] if op == "SCAN" && pattern.ends_with("lease:*") => {
                scan_fixture_reply("briareus:v1:services:test:lease:github:abcdef")
            }
            [op, _, _, pattern, _, _] if op == "SCAN" && pattern.ends_with("inventory:*") => {
                scan_fixture_reply("briareus:v1:services:test:inventory:github")
            }
            [op, key] if op == "GET" && key.ends_with("inventory:github") => {
                let data = r#"{"id":"github","name":"GitHub","group":"svc"}"#;
                format!("${}\r\n{}\r\n", data.len(), data).into_bytes()
            }
            _ => b"-ERROR\r\n".to_vec(),
        }
    }

    async fn serve_live_client(socket: TcpStream) {
        let mut stream = BufReader::new(socket);
        while let Some(values) = read_command(&mut stream).await {
            if stream
                .get_mut()
                .write_all(&live_valkey_reply(&values))
                .await
                .is_err()
            {
                break;
            }
        }
    }

    async fn serve_live_valkey(listener: tokio::net::TcpListener) {
        for _ in 0..4 {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::spawn(serve_live_client(socket));
        }
    }

    #[test]
    fn registry_and_reader_reject_unsafe_valkey_endpoints() {
        let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
        let mut config = fixture_config(6379);
        for url in [
            "rediss://127.0.0.1/0",
            "redis://user@127.0.0.1/0",
            "redis://127.0.0.1/1",
            "redis://127.0.0.1/0?override=1",
            "redis://127.0.0.1/0#fragment",
        ] {
            config.valkey_url = url.to_owned();
            assert!(DiscoveryReader::new(&config).is_err(), "{url}");
            assert!(
                DiscoveryRegistry::new(config.clone(), &identity, &"a".repeat(32)).is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn reader_preserves_legacy_namespace_length_without_expanding_registration() {
        let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
        let mut config = fixture_config(6379);
        config.namespace = "n".repeat(65);
        assert!(DiscoveryReader::new(&config).is_ok());
        assert!(DiscoveryRegistry::new(config, &identity, &"a".repeat(32)).is_err());
    }

    #[tokio::test]
    async fn registry_pipelines_both_sets_and_reuses_authenticated_socket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_reused_registry_connection(listener));
        let registry = fixture_registry(port);
        registry.announce().await.unwrap();
        registry.announce().await.unwrap();
        registry.withdraw().await.unwrap();
        timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn failed_registration_discards_socket_and_next_renewal_recovers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_ambiguous_registry_connection(listener));
        let registry = fixture_registry(port);
        assert!(registry.announce().await.is_err());
        registry.announce().await.unwrap();
        registry.withdraw().await.unwrap();
        timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn inventory_reuses_scan_socket_and_pipelines_reads() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_inventory_connection(listener));
        let reader = DiscoveryReader::new(&fixture_config(port)).unwrap();
        let identities = timeout(Duration::from_secs(4), reader.inventory())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(identities.len(), 2);
        timeout(Duration::from_secs(3), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn slow_scan_cannot_extend_the_total_snapshot_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_slow_scan_connection(listener));
        let reader = DiscoveryReader::new(&fixture_config(port)).unwrap();
        let began = tokio::time::Instant::now();
        assert!(
            reader.active_services().await.is_err(),
            "a trickling peer exceeded the snapshot budget"
        );
        assert!(began.elapsed() < Duration::from_millis(2800));
        server.abort();
    }

    #[tokio::test]
    async fn authenticates_and_discovers_live_lease_and_inventory() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_live_valkey(listener));
        let client = DiscoveryReader::new(&fixture_config(port)).unwrap();
        assert_eq!(
            client.active_services().await.unwrap(),
            ["github".to_owned()].into()
        );
        assert_eq!(
            client.inventory().await.unwrap(),
            vec![ServiceIdentity::new("github", "GitHub", "svc").unwrap()]
        );
        server.abort();
    }
}
