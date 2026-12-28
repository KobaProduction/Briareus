//! Valkey caches the next deadline and broadcasts invalidations. No job bodies or resource identifiers leave the owner.
use crate::Queue;
use anyhow::{Result, ensure};
use futures_util::StreamExt;
use redis::{Client, ConnectionAddr, IntoConnectionInfo};
use std::{env, time::Duration};
use tokio::time::{sleep, timeout};

const LIMIT: Duration = Duration::from_secs(4);
struct Bus {
    client: Client,
    channel: String,
    events: String,
    instance: String,
}

fn setting(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

fn client(raw: &str) -> Result<Client> {
    let mut info = raw.into_connection_info()?;
    ensure!(
        matches!(info.addr, ConnectionAddr::Tcp(..)) && info.redis.db == 0,
        "invalid bus"
    );
    ensure!(
        info.redis.password.is_none() && info.redis.username.is_none(),
        "unexpected credentials"
    );
    let password = setting("VALKEY_PASSWORD", "");
    if !password.is_empty() {
        info.redis.username = Some(setting("VALKEY_USERNAME", "default"));
        info.redis.password = Some(password);
    }
    Ok(Client::open(info)?)
}

impl Bus {
    fn new(queue: &Queue, raw: &str) -> Result<Self> {
        let owner = queue.owner();
        let namespace = setting("VALKEY_NAMESPACE", "briareus:v1");
        let namespace = namespace.trim_end_matches(':');
        let environment = setting("DEPLOYMENT_ENVIRONMENT", "local");
        let channel = format!("{namespace}:{owner}:{environment}:scheduler");
        ensure!(
            channel.len() < 192
                && channel
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.:".contains(&b)),
            "invalid namespace"
        );
        Ok(Self {
            client: client(raw)?,
            events: format!("{namespace}:{environment}:scheduler:events"),
            channel,
            instance: queue.instance().to_owned(),
        })
    }

    async fn publish(
        &self,
        queue: &Queue,
        sender: &mut redis::aio::MultiplexedConnection,
    ) -> Result<()> {
        let due = queue.next(32).await?.unwrap_or(0);
        self.cache_deadline(sender, due).await?;
        let mut cmd = redis::cmd("PUBLISH");
        cmd.arg(&self.channel).arg(&self.instance);
        timeout(LIMIT, cmd.query_async::<i64>(sender)).await??;
        timeout(
            LIMIT,
            redis::cmd("PUBLISH")
                .arg(&self.events)
                .arg("changed")
                .query_async::<i64>(sender),
        )
        .await??;
        Ok(())
    }
    async fn cache_deadline(
        &self,
        sender: &mut redis::aio::MultiplexedConnection,
        due: i64,
    ) -> Result<()> {
        let mut cache = redis::cmd("SET");
        cache
            .arg(format!("{}:next", self.channel))
            .arg(due)
            .arg("EX")
            .arg(300);
        timeout(LIMIT, cache.query_async::<()>(sender)).await??;
        Ok(())
    }
    // A publisher may disappear after COMMIT but before PUBLISH. Track only
    // opaque publisher IDs. Losing a peer causes one reconciliation, never
    // a periodic SQL poll while the queue is empty.
    async fn heartbeat(&self, sender: &mut redis::aio::MultiplexedConnection) -> Result<bool> {
        let key = format!("{}:publishers", self.channel);
        let mut cmds = redis::pipe();
        let now = crate::now();
        cmds.cmd("ZADD")
            .arg(&key)
            .arg(now)
            .arg(&self.instance)
            .ignore()
            .cmd("EXPIRE")
            .arg(&key)
            .arg(300)
            .ignore()
            .cmd("ZREMRANGEBYSCORE")
            .arg(&key)
            .arg("-inf")
            .arg(now - 90_000);
        let (gone,): (i64,) = timeout(LIMIT, cmds.query_async(sender)).await??;
        Ok(gone > 0)
    }

    async fn connected(&self, queue: &Queue) -> Result<()> {
        let mut changes = queue.publications();
        let (mut sender, sub) = self.subscribe(queue).await?;
        let (mut sink, mut messages) = sub.split();
        let mut heartbeat = tokio::time::interval(Duration::from_secs(30));
        heartbeat.tick().await;
        queue.wake();
        self.publish(queue, &mut sender).await?;
        loop {
            tokio::select! {
                result = changes.changed() => {
                    result?;
                    self.publish(queue, &mut sender).await?;
                },
                _ = heartbeat.tick() => self.check_peer(queue, &mut sender, &mut sink).await?,
                message = messages.next() => self.receive(queue, message)?,
            }
        }
    }
    async fn subscribe(
        &self,
        queue: &Queue,
    ) -> Result<(redis::aio::MultiplexedConnection, redis::aio::PubSub)> {
        let mut sub = timeout(LIMIT, self.client.get_async_pubsub()).await??;
        timeout(LIMIT, sub.subscribe(&self.channel)).await??;
        let mut sender = timeout(LIMIT, self.client.get_multiplexed_async_connection()).await??;
        self.heartbeat(&mut sender).await?;
        queue.mark_publisher();
        Ok((sender, sub))
    }
    fn receive(&self, queue: &Queue, message: Option<redis::Msg>) -> Result<()> {
        let msg = message.ok_or_else(|| anyhow::anyhow!("bus disconnected"))?;
        if msg.get_payload_bytes() != self.instance.as_bytes() {
            queue.wake();
        }
        Ok(())
    }
    async fn check_peer(
        &self,
        queue: &Queue,
        sender: &mut redis::aio::MultiplexedConnection,
        sink: &mut redis::aio::PubSubSink,
    ) -> Result<()> {
        timeout(LIMIT, sink.ping::<redis::Value>()).await??;
        if self.heartbeat(sender).await? {
            queue.wake();
            self.publish(queue, sender).await?;
        }
        queue.mark_publisher();
        self.wake_if_due(queue, sender).await
    }
    async fn wake_if_due(
        &self,
        queue: &Queue,
        sender: &mut redis::aio::MultiplexedConnection,
    ) -> Result<()> {
        let mut get = redis::cmd("GET");
        get.arg(format!("{}:next", self.channel));
        if let Some(at) = timeout(LIMIT, get.query_async::<Option<i64>>(sender)).await??
            && at > 0
            && at <= crate::now()
        {
            queue.wake()
        }
        Ok(())
    }

    async fn announce(&self) -> redis::RedisResult<()> {
        let key = format!("{}:publishers", self.channel);
        let mut conn = self.client.get_multiplexed_async_connection().await?;
        redis::pipe()
            .atomic()
            .cmd("ZADD")
            .arg(&key)
            .arg(crate::now())
            .arg(&self.instance)
            .ignore()
            .cmd("EXPIRE")
            .arg(&key)
            .arg(300)
            .ignore()
            .query_async::<()>(&mut conn)
            .await
    }
}

/// Announce the writer before accepting a new deadline. If it crashes before
/// the first PUBLISH, existing subscribers can still observe its disappearance.
pub(crate) async fn register(queue: &Queue, raw: &str) -> Result<()> {
    let bus = Bus::new(queue, raw)?;
    timeout(LIMIT, bus.announce()).await??;
    queue.mark_publisher();
    Ok(())
}

pub(crate) async fn listen(queue: Queue, report: crate::Reporter) {
    let Ok(raw) = env::var("VALKEY_URL") else {
        return;
    };
    let Ok(bus) = Bus::new(&queue, &raw) else {
        report("scheduler.valkey", "configuration");
        return;
    };
    reconnect(queue, report, bus).await
}

async fn reconnect(queue: Queue, report: crate::Reporter, bus: Bus) {
    let mut delay = 1;
    loop {
        let start = std::time::Instant::now();
        if bus.connected(&queue).await.is_err() {
            report("scheduler.valkey", "disconnected");
        }
        if start.elapsed() > Duration::from_secs(60) {
            delay = 1
        }
        sleep(Duration::from_secs(delay)).await;
        delay = (delay * 2).min(60);
    }
}
