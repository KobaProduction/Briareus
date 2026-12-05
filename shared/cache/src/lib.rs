//! Native read-side of the existing V1 shared JSON cache.
//! The Control Panel remains the writer and persistence authority.
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::Mutex,
    time::{Instant, timeout_at},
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
    state: Arc<Mutex<ConnectionState>>,
}

#[derive(Default)]
struct ConnectionState {
    socket: Option<BufReader<TcpStream>>,
    disabled_until: Option<Instant>,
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
            state: Arc::new(Mutex::new(ConnectionState::default())),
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
        let key = self.key(parts);
        if key.len() > 512 {
            return None;
        }
        let deadline = Instant::now() + self.connect_timeout + self.socket_timeout;
        let mut state = timeout_at(deadline, self.state.lock()).await.ok()?;
        if state
            .disabled_until
            .is_some_and(|until| Instant::now() < until)
        {
            return None;
        }
        // A cancelled or failed request must not leave unread bytes in a
        // reusable RESP connection. Return it to the slot only on success.
        let result = self.read(state.socket.take(), &key, deadline).await;
        match result {
            Ok((socket, raw)) => {
                state.socket = Some(socket);
                state.disabled_until = None;
                raw.and_then(|v| serde_json::from_slice(&v).ok())
            }
            Err(()) => {
                state.disabled_until = Some(Instant::now() + self.backoff);
                None
            }
        }
    }

    async fn read(
        &self,
        socket: Option<BufReader<TcpStream>>,
        key: &str,
        deadline: Instant,
    ) -> Result<(BufReader<TcpStream>, Option<Vec<u8>>), ()> {
        let fresh = socket.is_none();
        let mut socket = match socket {
            Some(socket) => socket,
            None => {
                let stream = timeout_at(
                    deadline.min(Instant::now() + self.connect_timeout),
                    TcpStream::connect((self.host.as_str(), self.port)),
                )
                .await
                .map_err(|_| ())?
                .map_err(|_| ())?;
                stream.set_nodelay(true).map_err(|_| ())?;
                BufReader::new(stream)
            }
        };
        let raw = timeout_at(deadline.min(Instant::now() + self.socket_timeout), async {
            if fresh {
                command(&mut socket, &["AUTH", &self.username, &self.password]).await?;
                if line(&mut socket).await? != b"+OK" {
                    return Err(());
                }
            }
            command(&mut socket, &["GET", key]).await?;
            let header = line(&mut socket).await?;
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
            socket.read_exact(&mut data).await.map_err(|_| ())?;
            if !data.ends_with(b"\r\n") {
                return Err(());
            }
            data.truncate(size);
            Ok(Some(data))
        })
        .await
        .map_err(|_| ())??;
        Ok((socket, raw))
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{io::AsyncBufReadExt, time::timeout};

    fn fixture(port: u16) -> CacheReader {
        CacheReader::new(CacheSettings {
            url: format!("redis://127.0.0.1:{port}/0"),
            username: "default".into(),
            password: "fixture".into(),
            namespace: "fixture".into(),
            connect_timeout: Duration::from_millis(150),
            socket_timeout: Duration::from_millis(250),
            failure_backoff: Duration::from_millis(100),
        })
        .unwrap()
    }

    async fn read_command(socket: &mut BufReader<TcpStream>) -> Vec<String> {
        let mut line = String::new();
        socket.read_line(&mut line).await.unwrap();
        let n = line
            .strip_prefix('*')
            .unwrap()
            .trim()
            .parse::<usize>()
            .unwrap();
        let mut args = Vec::new();
        for _ in 0..n {
            line.clear();
            socket.read_line(&mut line).await.unwrap();
            let n = line
                .strip_prefix('$')
                .unwrap()
                .trim()
                .parse::<usize>()
                .unwrap();
            let mut value = vec![0; n + 2];
            socket.read_exact(&mut value).await.unwrap();
            assert!(value.ends_with(b"\r\n"));
            value.truncate(n);
            args.push(String::from_utf8(value).unwrap());
        }
        args
    }

    #[tokio::test]
    async fn repeated_policy_reads_reuse_connection_and_read_fresh_values() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cache = fixture(listener.local_addr().unwrap().port());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            assert_eq!(
                read_command(&mut socket).await,
                ["AUTH", "default", "fixture"]
            );
            socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
            for n in 1..=3 {
                assert_eq!(read_command(&mut socket).await, ["GET", "fixture:policy"]);
                let data = n.to_string();
                socket
                    .get_mut()
                    .write_all(format!("${}\r\n{data}\r\n", data.len()).as_bytes())
                    .await
                    .unwrap();
            }
        });
        for n in 1..=3 {
            assert_eq!(
                cache.get_json(&["policy"]).await,
                Some(serde_json::json!(n))
            );
        }
        timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }
    #[tokio::test]
    async fn partial_reply_discards_connection_without_stale_policy() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cache = fixture(listener.local_addr().unwrap().port());
        let server = tokio::spawn(async move {
            for attempt in 0..2 {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                assert_eq!(read_command(&mut socket).await[0], "AUTH");
                socket.get_mut().write_all(b"+OK\r\n").await.unwrap();
                assert_eq!(read_command(&mut socket).await[0], "GET");
                if attempt == 0 {
                    socket.get_mut().write_all(b"$1\r\n1\r\n").await.unwrap();
                    assert_eq!(read_command(&mut socket).await[0], "GET");
                    socket.get_mut().write_all(b"$3\r\n1").await.unwrap();
                    // No complete reply on the old socket.
                } else {
                    socket.get_mut().write_all(b"$1\r\n2\r\n").await.unwrap();
                }
            }
        });
        assert_eq!(
            cache.get_json(&["policy"]).await,
            Some(serde_json::json!(1))
        );
        assert_eq!(cache.get_json(&["policy"]).await, None);
        assert_eq!(cache.get_json(&["policy"]).await, None);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            cache.get_json(&["policy"]).await,
            Some(serde_json::json!(2))
        );
        timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }
}
