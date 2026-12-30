use super::*;
use std::collections::BTreeSet;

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
        Self::consume_bulk(stream, size).await
    }

    async fn consume_bulk(
        stream: &mut BufReader<TcpStream>,
        size: usize,
    ) -> Result<Option<String>, DiscoveryError> {
        let mut bytes = vec![0; size + 2];
        timeout(IO_TIMEOUT, stream.read_exact(&mut bytes))
            .await
            .map_err(|_| DiscoveryError::Transport)?
            .map_err(|_| DiscoveryError::Transport)?;
        if !bytes.ends_with(b"\r\n") {
            return Err(DiscoveryError::Transport);
        }
        bytes.truncate(size);
        Ok(String::from_utf8(bytes).ok())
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
        let keys = self.scan_keys(stream).await?;
        Ok(ScanPage { next, keys })
    }

    async fn scan_keys(
        &self,
        stream: &mut BufReader<TcpStream>,
    ) -> Result<Vec<String>, DiscoveryError> {
        let count = resp_length(&Self::line(stream).await?, b'*', 1024)?;
        let mut keys = Vec::with_capacity(count);
        for _ in 0..count {
            let Some(key) = Self::bulk(stream).await? else {
                continue;
            };
            if !key.starts_with(&self.prefix) {
                return Err(DiscoveryError::Transport);
            }
            keys.push(key);
        }
        Ok(keys)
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

    pub async fn active_services(&self) -> Result<BTreeSet<String>, DiscoveryError> {
        timeout(SNAPSHOT_TIMEOUT, async {
            self.leased_ids(&mut self.connect().await?).await
        })
        .await
        .map_err(|_| DiscoveryError::Transport)?
    }

    async fn leased_ids(
        &self,
        stream: &mut BufReader<TcpStream>,
    ) -> Result<BTreeSet<String>, DiscoveryError> {
        let prefix = format!("{}lease:", self.prefix);
        let keys = self.scan(stream, &format!("{prefix}*"), 3000).await?;
        Ok(keys
            .iter()
            .filter_map(|key| {
                let (id, instance) = key.strip_prefix(&prefix)?.split_once(':')?;
                (valid_service_slug(id, 54)
                    && instance.len() == 32
                    && instance.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| id.to_owned())
            })
            .collect())
    }

    pub async fn inventory(&self) -> Result<Vec<ServiceIdentity>, DiscoveryError> {
        Ok(self.live_snapshot().await?.1)
    }

    /// Resolve only keys belonging to a live lease. Older deployments may have
    /// left persistent inventory records, which must not exhaust the snapshot.
    pub async fn live_snapshot(
        &self,
    ) -> Result<(BTreeSet<String>, Vec<ServiceIdentity>), DiscoveryError> {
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
            // The inclusive end returns one extra byte to detect truncation.
            encode_command(&mut payload, &["GETRANGE", key, "0", "8192"]);
        }
        timeout(IO_TIMEOUT, stream.get_mut().write_all(&payload))
            .await
            .map_err(|_| DiscoveryError::Transport)?
            .map_err(|_| DiscoveryError::Transport)
    }

    async fn inventory_bulk(
        stream: &mut BufReader<TcpStream>,
    ) -> Result<Option<String>, DiscoveryError> {
        let header = Self::line(stream).await?;
        if header.starts_with(b"-WRONGTYPE ") || header == b"$-1" {
            return Ok(None);
        }
        let size = resp_length(&header, b'$', 8193)?;
        let payload = Self::consume_bulk(stream, size).await?;
        Ok(payload.filter(|v| v.len() <= 8192))
    }

    async fn collect_inventory_batch(
        stream: &mut BufReader<TcpStream>,
        keys: &[String],
        prefix: &str,
    ) -> Result<Vec<ServiceIdentity>, DiscoveryError> {
        let mut services = Vec::new();
        for key in keys {
            let Some(payload) = Self::inventory_bulk(stream).await? else {
                continue;
            };
            if let Some(identity) = inventory_identity(key, prefix, &payload) {
                services.push(identity);
            }
        }
        Ok(services)
    }

    async fn inventory_inner(
        &self,
    ) -> Result<(BTreeSet<String>, Vec<ServiceIdentity>), DiscoveryError> {
        let prefix = format!("{}inventory:", self.prefix);
        let mut stream = self.connect().await?;
        let active = self.leased_ids(&mut stream).await?;
        let keys: Vec<_> = active.iter().map(|id| format!("{prefix}{id}")).collect();
        let mut services = Vec::new();
        for keys in keys.chunks(INVENTORY_BATCH) {
            Self::request_inventory_batch(&mut stream, keys).await?;
            services.extend(Self::collect_inventory_batch(&mut stream, keys, &prefix).await?);
        }
        Ok((active, services))
    }
}

fn inventory_identity(key: &str, prefix: &str, payload: &str) -> Option<ServiceIdentity> {
    // Valid RESP framing with corrupt data affects this record only.
    let entry: ServiceIdentity = serde_json::from_str(payload).ok()?;
    let checked = ServiceIdentity::new(&entry.id, &entry.name, &entry.group).ok()?;
    (key.strip_prefix(prefix) == Some(checked.id.as_str())).then_some(checked)
}

#[cfg(test)]
#[path = "../test_support/inventory.rs"]
mod inventory;
#[cfg(test)]
#[path = "../test_support/reader_contracts.rs"]
mod reader_contracts;
#[cfg(test)]
#[path = "../test_support/tests.rs"]
mod tests;
