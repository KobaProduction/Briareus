//! Native read-side of the existing V1 shared JSON cache.
//! The Control Panel remains the writer and persistence authority.
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::{Instant, timeout},
};
use url::Url;

#[derive(Debug, thiserror::Error)]
#[error("invalid shared cache configuration")]
pub struct CacheConfigError;

#[derive(Clone)]
pub struct CacheReader {
    host: String,
    port: u16,
    username: String,
    password: String,
    namespace: String,
    connect_timeout: Duration,
    socket_timeout: Duration,
    backoff: Duration,
    disabled_until: Arc<Mutex<Option<Instant>>>,
}

pub struct CacheSettings {
    pub url: String,
    pub username: String,
    pub password: String,
    pub namespace: String,
    pub connect_timeout: Duration,
    pub socket_timeout: Duration,
    pub failure_backoff: Duration,
}

impl CacheReader {
    pub fn new(settings: CacheSettings) -> Result<Self, CacheConfigError> {
        let url = Url::parse(settings.url.trim()).map_err(|_| CacheConfigError)?;
        let username = settings.username.trim();
        let namespace = settings.namespace.trim().trim_end_matches(':');
        if url.scheme() != "redis"
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/0"
            || username.is_empty()
            || username.len() > 64
            || !username
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || settings.password.is_empty()
            || settings.password.len() > 1024
            || namespace.is_empty()
            || namespace.len() > 64
            || !namespace
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
            || !(Duration::from_millis(10)..=Duration::from_secs(5))
                .contains(&settings.connect_timeout)
            || !(Duration::from_millis(10)..=Duration::from_secs(5))
                .contains(&settings.socket_timeout)
            || !(Duration::from_millis(100)..=Duration::from_secs(60))
                .contains(&settings.failure_backoff)
        {
            return Err(CacheConfigError);
        }
        Ok(Self {
            host: url.host_str().unwrap().into(),
            port: url.port().unwrap_or(6379),
            username: username.into(),
            password: settings.password,
            namespace: namespace.into(),
            connect_timeout: settings.connect_timeout,
            socket_timeout: settings.socket_timeout,
            backoff: settings.failure_backoff,
            disabled_until: Arc::new(Mutex::new(None)),
        })
    }
    pub fn key(&self, parts: &[&str]) -> String {
        let mut key = self.namespace.clone();
        for part in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
            key.push(':');
            key.push_str(&part.to_lowercase());
        }
        key
    }
    /// Only read bounded JSON. No stale local policy is retained on error.
    /// The Panel already fills misses with its configured TTL, so a client
    /// must not rewrite a policy that might have just been updated.
    pub async fn get_json(&self, parts: &[&str]) -> Option<Value> {
        if self
            .disabled_until
            .lock()
            .ok()?
            .is_some_and(|until| Instant::now() < until)
        {
            return None;
        }
        let key = self.key(parts);
        if key.len() > 512 {
            return None;
        }
        match self.get(&key).await {
            Ok(raw) => {
                if let Ok(mut state) = self.disabled_until.lock() {
                    *state = None;
                }
                raw.and_then(|v| serde_json::from_slice(&v).ok())
            }
            Err(()) => {
                if let Ok(mut state) = self.disabled_until.lock() {
                    *state = Some(Instant::now() + self.backoff);
                }
                None
            }
        }
    }
    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>, ()> {
        let stream = timeout(
            self.connect_timeout,
            TcpStream::connect((self.host.as_str(), self.port)),
        )
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
        let mut stream = BufReader::new(stream);
        timeout(self.socket_timeout, async {
            command(&mut stream, &["AUTH", &self.username, &self.password]).await?;
            if line(&mut stream).await? != b"+OK" {
                return Err(());
            }
            command(&mut stream, &["GET", key]).await?;
            let header = line(&mut stream).await?;
            if header == b"$-1" {
                return Ok(None);
            }
            let size = std::str::from_utf8(header.strip_prefix(b"$").ok_or(())?)
                .map_err(|_| ())?
                .parse::<usize>()
                .map_err(|_| ())?;
            if size > 65536 {
                return Err(());
            }
            let mut data = vec![0; size + 2];
            stream.read_exact(&mut data).await.map_err(|_| ())?;
            if !data.ends_with(b"\r\n") {
                return Err(());
            }
            data.truncate(size);
            Ok(Some(data))
        })
        .await
        .map_err(|_| ())?
    }
}

async fn command(stream: &mut BufReader<TcpStream>, args: &[&str]) -> Result<(), ()> {
    let mut data = format!("*{}\r\n", args.len()).into_bytes();
    for arg in args {
        data.extend_from_slice(format!("{}{}\r\n", '$', arg.len()).as_bytes());
        data.extend_from_slice(arg.as_bytes());
        data.extend_from_slice(b"\r\n");
    }
    stream.get_mut().write_all(&data).await.map_err(|_| ())
}
async fn line(stream: &mut BufReader<TcpStream>) -> Result<Vec<u8>, ()> {
    let mut data = Vec::new();
    for _ in 0..128 {
        let byte = stream.read_u8().await.map_err(|_| ())?;
        data.push(byte);
        if data.ends_with(b"\r\n") {
            data.truncate(data.len() - 2);
            return Ok(data);
        }
    }
    Err(())
}
