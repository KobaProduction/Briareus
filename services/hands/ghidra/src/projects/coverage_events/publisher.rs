use super::*;
use anyhow::{Result, ensure};
use redis::{Client, ConnectionAddr, IntoConnectionInfo, aio::MultiplexedConnection};
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_secs(3);

struct Publisher {
    client: Client,
    channel: String,
    changes: mpsc::Receiver<Change>,
    overflow: Arc<AtomicBool>,
    buffer: Buffer,
}

pub(super) fn client(config: &DiscoveryConfig) -> Result<Client> {
    let mut info = config
        .valkey_url
        .as_str()
        .into_connection_info()
        .map_err(|_| anyhow::anyhow!("invalid statistics Valkey URL"))?;
    ensure!(
        matches!(info.addr, ConnectionAddr::Tcp(..))
            && info.redis.db == 0
            && info.redis.password.is_none()
            && info.redis.username.is_none(),
        "invalid statistics Valkey connection"
    );
    info.redis.username = Some(config.username.clone());
    info.redis.password = Some(config.password.clone());
    Ok(Client::open(info)?)
}

pub(super) fn channel(config: &DiscoveryConfig) -> Result<String> {
    let namespace = config.namespace.trim_end_matches(':');
    let channel = format!(
        "{namespace}:ghidra:{}:statistics:events",
        config.environment
    );
    ensure!(
        !namespace.is_empty()
            && channel.len() < 192
            && channel
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c)),
        "invalid statistics namespace"
    );
    Ok(channel)
}

impl CoverageEvents {
    pub(super) fn start(&self, config: &DiscoveryConfig) -> Result<()> {
        if config.environment.is_empty() || config.password.is_empty() {
            return Ok(());
        }
        let (changes, rx) = mpsc::channel(CAPACITY);
        let overflow = Arc::new(AtomicBool::new(false));
        let publisher = Publisher {
            client: client(config)?,
            channel: channel(config)?,
            changes: rx,
            overflow: overflow.clone(),
            buffer: Buffer::default(),
        };
        ensure!(
            self.0.set(Sender { changes, overflow }).is_ok(),
            "publisher already started"
        );
        tokio::spawn(publisher.run());
        Ok(())
    }
}

impl Publisher {
    async fn publish(&self, connection: &mut MultiplexedConnection, data: Value) -> Result<()> {
        let mut command = redis::cmd("PUBLISH");
        command.arg(&self.channel).arg(data.to_string());
        timeout(LIMIT, command.query_async::<i64>(connection)).await??;
        Ok(())
    }

    async fn batch(&mut self) -> Option<Vec<Value>> {
        self.buffer.push(self.changes.recv().await?);
        sleep(COALESCE).await;
        for _ in 1..CAPACITY {
            let Ok(event) = self.changes.try_recv() else {
                break;
            };
            self.buffer.push(event);
        }
        let lost = self.overflow.swap(false, Ordering::AcqRel);
        Some(self.buffer.drain(lost))
    }

    async fn connected(&mut self) -> Result<()> {
        let mut connection =
            timeout(LIMIT, self.client.get_multiplexed_async_connection()).await??;
        // A restart or failed publication loses continuity. Reconcile even
        // with no further changes; the API likewise reconciles on subscribe.
        self.publish(&mut connection, json!({"full":true})).await?;
        while let Some(messages) = self.batch().await {
            for message in messages {
                self.publish(&mut connection, message).await?;
            }
        }
        Ok(())
    }

    async fn run(mut self) {
        let mut delay = Duration::from_millis(300);
        while self.connected().await.is_err() && !self.changes.is_closed() {
            sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(10));
        }
    }
}
