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

impl ServiceIdentity {
    pub fn new(id: &str, name: &str, group: &str) -> Result<Self, DiscoveryError> {
        let valid_slug = |slug: &str, max: usize| {
            !slug.is_empty()
                && slug.len() <= max
                && slug.as_bytes()[0].is_ascii_lowercase()
                && slug
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        };
        if !valid_slug(id, 54)
            || !valid_slug(group, 63)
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
impl RegistryTiming {
    fn from_env() -> Result<Self, DiscoveryError> {
        fn setting(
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
        Ok(Self {
            connect: setting("VALKEY_REGISTRY_CONNECT_TIMEOUT_SECONDS", 1.0, 0.1, 5.0)?,
            socket: setting("VALKEY_REGISTRY_SOCKET_TIMEOUT_SECONDS", 1.0, 0.1, 5.0)?,
            failure_grace: setting("VALKEY_REGISTRY_FAILURE_GRACE_SECONDS", 15.0, 0.0, 300.0)?,
            warning_interval: setting(
                "VALKEY_REGISTRY_WARNING_INTERVAL_SECONDS",
                300.0,
                15.0,
                3600.0,
            )?,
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
        let url = Url::parse(&config.valkey_url).map_err(|_| DiscoveryError::Configuration)?;
        if url.scheme() != "redis"
            || url.username() != ""
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.host_str().is_none()
            || url.path() != "/0"
            || config.password.is_empty()
            || config.username.is_empty()
            || config.username.len() > 64
            || !config
                .username
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
            || config.namespace.is_empty()
            || config.namespace.len() > 64
            || !config
                .namespace
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b':'))
            || config.environment.is_empty()
            || config.environment.len() > 63
            || !config
                .environment
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
            || instance_id.len() != 32
            || !instance_id.bytes().all(|ch| ch.is_ascii_hexdigit())
        {
            return Err(DiscoveryError::Configuration);
        }
        let prefix = format!("{}:services:{}:", config.namespace, config.environment);
        Ok(Some(Self {
            host: url.host_str().unwrap().to_owned(),
            port: url.port().unwrap_or(6379),
            username: config.username,
            password: config.password,
            inventory_key: format!("{prefix}inventory:{}", service.id),
            lease_key: format!("{prefix}lease:{}:{instance_id}", service.id),
            inventory: serde_json::to_string(service).map_err(|_| DiscoveryError::Configuration)?,
            service_id: service.id.clone(),
            timing: RegistryTiming::from_env()?,
            connection: Arc::new(Mutex::new(None)),
        }))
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
        let mut payload = Vec::new();
        encode_command(&mut payload, &["AUTH", &self.username, &self.password]);
        timeout(self.timing.socket, async {
            stream
                .get_mut()
                .write_all(&payload)
                .await
                .map_err(|_| DiscoveryError::Transport)?;
            Self::expect_reply(&mut stream, b"+OK\r\n").await
        })
        .await
        .map_err(|_| DiscoveryError::Transport)??;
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

    pub async fn withdraw(&self) -> Result<(), DiscoveryError> {
        let mut slot = self.connection.lock().await;
        let mut stream = match slot.take() {
            Some(stream) => stream,
            None => self.connected().await?,
        };
        let mut payload = Vec::new();
        encode_command(&mut payload, &["DEL", &self.lease_key]);
        timeout(self.timing.socket, async {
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
            if matches!(&answer, b":0\r\n" | b":1\r\n") {
                Ok(())
            } else {
                Err(DiscoveryError::Transport)
            }
        })
        .await
        .map_err(|_| DiscoveryError::Transport)?
    }

    pub fn launch(self: Arc<Self>, mut stop: watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut failure = FailureEpisode::default();
            // The caller already announced before exposing its private listener.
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
                    _ = ticks.tick() => {
                        if self.announce().await.is_err() {
                            if failure.failed(Instant::now(), self.timing) {
                                eprintln!("Service registration unavailable service={} failed_attempts={}", self.service_id, failure.attempts);
                            }
                        } else if let Some((duration, attempts)) = failure.recovered(Instant::now()) {
                            eprintln!("Service registration recovered service={} failed_attempts={} outage_seconds={:.1}", self.service_id, attempts, duration.as_secs_f64());
                        }
                    }
                }
            }
            if self.withdraw().await.is_err() {
                eprintln!(
                    "Service lease cleanup unavailable service={}",
                    self.service_id
                );
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registration_warning_is_bounded_and_recovery_resets_episode() {
        let timing = RegistryTiming {
            connect: Duration::from_secs(1),
            socket: Duration::from_secs(1),
            failure_grace: Duration::from_secs(15),
            warning_interval: Duration::from_secs(300),
        };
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
        let config = DiscoveryConfig {
            enabled: false,
            valkey_url: "".into(),
            username: "".into(),
            password: "".into(),
            namespace: "".into(),
            environment: "".into(),
        };
        assert!(
            DiscoveryRegistry::new(
                config.clone(),
                &ServiceIdentity::new("github", "GitHub", "svc").unwrap(),
                "not-instance",
            )
            .unwrap()
            .is_none()
        );
        let mut enabled = config;
        enabled.enabled = true;
        enabled.valkey_url = "redis://user:pass@valkey:6379/0".into();
        enabled.username = "default".into();
        enabled.password = "secret".into();
        enabled.namespace = "briareus:v1".into();
        enabled.environment = "production".into();
        assert!(
            DiscoveryRegistry::new(
                enabled,
                &ServiceIdentity::new("github", "GitHub", "svc").unwrap(),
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

impl DiscoveryReader {
    pub fn new(config: &DiscoveryConfig) -> Result<Self, DiscoveryError> {
        let url = Url::parse(&config.valkey_url).map_err(|_| DiscoveryError::Configuration)?;
        if url.scheme() != "redis"
            || url.username() != ""
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.host_str().is_none()
            || url.path() != "/0"
            || config.password.is_empty()
            || config.username.is_empty()
            || config.namespace.is_empty()
            || config.environment.is_empty()
            || !config
                .namespace
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b':' | b'-' | b'_'))
            || !config
                .environment
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(DiscoveryError::Configuration);
        }
        Ok(Self {
            host: url.host_str().unwrap().to_owned(),
            port: url.port().unwrap_or(6379),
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

    async fn line(stream: &mut BufReader<TcpStream>) -> Result<Vec<u8>, DiscoveryError> {
        timeout(IO_TIMEOUT, async {
            let mut line = Vec::with_capacity(32);
            loop {
                let buffer = stream
                    .fill_buf()
                    .await
                    .map_err(|_| DiscoveryError::Transport)?;
                if buffer.is_empty() {
                    return Err(DiscoveryError::Transport);
                }
                let end = buffer.iter().position(|byte| *byte == b'\n');
                let take = end.map_or(buffer.len(), |index| index + 1);
                if line.len() + take > 512 {
                    return Err(DiscoveryError::Transport);
                }
                line.extend_from_slice(&buffer[..take]);
                stream.consume(take);
                if end.is_some() {
                    if !line.ends_with(b"\r\n") {
                        return Err(DiscoveryError::Transport);
                    }
                    line.truncate(line.len() - 2);
                    return Ok(line);
                }
            }
        })
        .await
        .map_err(|_| DiscoveryError::Transport)?
    }

    async fn bulk(
        stream: &mut tokio::io::BufReader<TcpStream>,
    ) -> Result<Option<String>, DiscoveryError> {
        let length = Self::line(stream).await?;
        if length == b"$-1" {
            return Ok(None);
        }
        let size = std::str::from_utf8(length.strip_prefix(b"$").ok_or(DiscoveryError::Transport)?)
            .ok()
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|n| *n <= 8192)
            .ok_or(DiscoveryError::Transport)?;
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
            self.send(stream, &["SCAN", &cursor, "MATCH", pattern, "COUNT", "100"])
                .await?;
            if Self::line(stream).await? != b"*2" {
                return Err(DiscoveryError::Transport);
            }
            let next = Self::bulk(stream).await?.ok_or(DiscoveryError::Transport)?;
            if next.len() > 24 || !next.bytes().all(|c| c.is_ascii_digit()) {
                return Err(DiscoveryError::Transport);
            }
            let count = Self::line(stream).await?;
            let count =
                std::str::from_utf8(count.strip_prefix(b"*").ok_or(DiscoveryError::Transport)?)
                    .ok()
                    .and_then(|n| n.parse::<usize>().ok())
                    .filter(|n| *n <= 1024)
                    .ok_or(DiscoveryError::Transport)?;
            for _ in 0..count {
                let key = Self::bulk(stream).await?.ok_or(DiscoveryError::Transport)?;
                if !key.starts_with(&self.prefix) {
                    return Err(DiscoveryError::Transport);
                }
                keys.insert(key);
                if keys.len() > limit {
                    return Err(DiscoveryError::Transport);
                }
            }
            if next == "0" {
                return Ok(keys.into_iter().collect());
            }
            cursor = next;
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

    async fn inventory_inner(&self) -> Result<Vec<ServiceIdentity>, DiscoveryError> {
        let prefix = format!("{}inventory:", self.prefix);
        let mut stream = self.connect().await?;
        let keys = self
            .scan(&mut stream, &(prefix.clone() + "*"), 1000)
            .await?;
        let mut services = Vec::new();
        for batch in keys.chunks(INVENTORY_BATCH) {
            let mut payload = Vec::new();
            for key in batch {
                if key.len() > 1024 {
                    return Err(DiscoveryError::Transport);
                }
                encode_command(&mut payload, &["GET", key]);
            }
            timeout(IO_TIMEOUT, stream.get_mut().write_all(&payload))
                .await
                .map_err(|_| DiscoveryError::Transport)?
                .map_err(|_| DiscoveryError::Transport)?;
            for key in batch {
                let Some(payload) = Self::bulk(&mut stream).await? else {
                    continue;
                };
                let identity: ServiceIdentity =
                    serde_json::from_str(&payload).map_err(|_| DiscoveryError::Transport)?;
                let checked = ServiceIdentity::new(&identity.id, &identity.name, &identity.group)?;
                if *key != prefix.clone() + &checked.id {
                    return Err(DiscoveryError::Transport);
                }
                services.push(checked);
            }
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
        if !line.starts_with('*') {
            return None;
        }
        let len: usize = line[1..].trim().parse().ok()?;
        let mut values = Vec::new();
        for _ in 0..len {
            line.clear();
            stream.read_line(&mut line).await.ok()?;
            let count: usize = line.strip_prefix('$')?.trim().parse().ok()?;
            let mut buf = vec![0; count + 2];
            stream.read_exact(&mut buf).await.ok()?;
            if !buf.ends_with(b"\r\n") {
                return None;
            }
            buf.truncate(count);
            values.push(String::from_utf8(buf).ok()?);
        }
        Some(values)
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

    #[tokio::test]
    async fn registry_pipelines_both_sets_and_reuses_authenticated_socket() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            assert_eq!(
                read_command(&mut socket).await.unwrap(),
                ["AUTH", "default", "fixture"]
            );
            socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
            for _ in 0..2 {
                let inventory = read_command(&mut socket).await.unwrap();
                assert_eq!(inventory[0], "SET");
                assert!(inventory[1].ends_with("inventory:github"));
                let lease = read_command(&mut socket).await.unwrap();
                assert_eq!(lease[0], "SET");
                assert!(lease[1].contains("lease:github:"));
                assert_eq!(&lease[2..], ["1", "EX", "20"]);
                socket.get_mut().write_all(b"+OK\r\n+OK\r\n").await.unwrap();
            }
            let del = read_command(&mut socket).await.unwrap();
            assert_eq!(del[0], "DEL");
            assert!(del[1].contains("lease:github:"));
            socket.get_mut().write_all(b":1\r\n").await.unwrap();
        });
        let registry = DiscoveryRegistry::new(
            fixture_config(port),
            &ServiceIdentity::new("github", "GitHub", "svc").unwrap(),
            &"a".repeat(32),
        )
        .unwrap()
        .unwrap();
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
        let server = tokio::spawn(async move {
            for attempt in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                assert_eq!(read_command(&mut socket).await.unwrap()[0], "AUTH");
                socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
                assert_eq!(read_command(&mut socket).await.unwrap()[0], "SET");
                assert_eq!(read_command(&mut socket).await.unwrap()[0], "SET");
                if attempt == 0 {
                    // Incomplete reply is ambiguous; never reuse this RESP stream.
                    socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
                } else {
                    socket.get_mut().write_all(b"+OK\r\n+OK\r\n").await.unwrap();
                    assert_eq!(read_command(&mut socket).await.unwrap()[0], "DEL");
                    socket.get_mut().write_all(b":1\r\n").await.unwrap();
                }
            }
        });
        let registry = DiscoveryRegistry::new(
            fixture_config(port),
            &ServiceIdentity::new("github", "GitHub", "svc").unwrap(),
            &"a".repeat(32),
        )
        .unwrap()
        .unwrap();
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
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            assert_eq!(
                read_command(&mut socket).await.unwrap(),
                ["AUTH", "default", "fixture"]
            );
            socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
            assert_eq!(read_command(&mut socket).await.unwrap()[0], "SCAN");
            let one = "briareus:v1:services:test:inventory:github";
            let two = "briareus:v1:services:test:inventory:gitlab";
            let answer = format!(
                "*2\r\n$1\r\n0\r\n*2\r\n${}\r\n{one}\r\n${}\r\n{two}\r\n",
                one.len(),
                two.len()
            );
            socket.get_mut().write_all(answer.as_bytes()).await.unwrap();
            assert_eq!(read_command(&mut socket).await.unwrap(), ["GET", one]);
            assert_eq!(read_command(&mut socket).await.unwrap(), ["GET", two]);
            let first = r#"{"id":"github","name":"GitHub","group":"svc"}"#;
            let second = r#"{"id":"gitlab","name":"GitLab","group":"svc"}"#;
            let answer = format!(
                "${}\r\n{first}\r\n${}\r\n{second}\r\n",
                first.len(),
                second.len()
            );
            socket.get_mut().write_all(answer.as_bytes()).await.unwrap();
        });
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
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            assert_eq!(read_command(&mut socket).await.unwrap()[0], "AUTH");
            socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
            assert_eq!(read_command(&mut socket).await.unwrap()[0], "SCAN");
            for chunk in [b"*2\r\n".as_slice(), b"$1\r\n0\r\n", b"*0\r\n"] {
                sleep(Duration::from_millis(750)).await;
                if socket.get_mut().write_all(chunk).await.is_err() {
                    break;
                }
            }
        });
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
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (stream, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut stream = BufReader::new(stream);
                    while let Some(values) = read_command(&mut stream).await {
                        let answer = match values.as_slice() {
                            [op, user, pwd]
                                if op == "AUTH" && user == "default" && pwd == "fixture" =>
                            {
                                b"+OK\r\n".to_vec()
                            }
                            [op, _, _, pattern, _, _]
                                if op == "SCAN" && pattern.ends_with("lease:*") =>
                            {
                                let key = "briareus:v1:services:test:lease:github:abcdef";
                                format!("*2\r\n$1\r\n0\r\n*1\r\n${}\r\n{}\r\n", key.len(), key)
                                    .into_bytes()
                            }
                            [op, _, _, pattern, _, _]
                                if op == "SCAN" && pattern.ends_with("inventory:*") =>
                            {
                                let key = "briareus:v1:services:test:inventory:github";
                                format!("*2\r\n$1\r\n0\r\n*1\r\n${}\r\n{}\r\n", key.len(), key)
                                    .into_bytes()
                            }
                            [op, key] if op == "GET" && key.ends_with("inventory:github") => {
                                let data = r#"{"id":"github","name":"GitHub","group":"svc"}"#;
                                format!("${}\r\n{}\r\n", data.len(), data).into_bytes()
                            }
                            _ => b"-ERROR\r\n".to_vec(),
                        };
                        if stream.get_mut().write_all(&answer).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let client = DiscoveryReader::new(&DiscoveryConfig {
            enabled: true,
            valkey_url: format!("redis://127.0.0.1:{port}/0"),
            username: "default".into(),
            password: "fixture".into(),
            namespace: "briareus:v1".into(),
            environment: "test".into(),
        })
        .unwrap();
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
