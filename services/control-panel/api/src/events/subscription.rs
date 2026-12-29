use super::*;
#[derive(Clone, Copy)]
pub(super) enum SubscriptionKind {
    Fanout(Duration),
    Playwright,
    Scheduler,
    Statistics,
}

impl SubscriptionKind {
    pub(super) fn channel(self, bus: &Events) -> String {
        match self {
            Self::Fanout(_) => bus.channel(),
            Self::Playwright => bus.playwright_channel.to_string(),
            Self::Scheduler => bus.scheduler_channel.to_string(),
            Self::Statistics => bus.statistics_channel.to_string(),
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Fanout(_) => "subscriber",
            Self::Playwright => "playwright_subscriber",
            Self::Scheduler => "scheduler_subscriber",
            Self::Statistics => "statistics_subscriber",
        }
    }

    fn heartbeat(self) -> Duration {
        match self {
            Self::Fanout(heartbeat) => heartbeat,
            Self::Playwright | Self::Scheduler | Self::Statistics => Duration::from_secs(10),
        }
    }
}

pub(super) struct Subscription {
    pub(super) kind: SubscriptionKind,
    sink: redis::aio::PubSubSink,
    messages: redis::aio::PubSubStream,
    ticks: tokio::time::Interval,
}

impl Subscription {
    pub(super) fn new(sub: redis::aio::PubSub, kind: SubscriptionKind) -> Self {
        let (sink, messages) = sub.split();
        let heartbeat = kind.heartbeat();
        let mut ticks =
            tokio::time::interval_at(tokio::time::Instant::now() + heartbeat, heartbeat);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        Self {
            kind,
            sink,
            messages,
            ticks,
        }
    }

    pub(super) async fn next(&mut self) -> Result<Option<redis::Msg>, &'static str> {
        tokio::select! {
            // A quiet pubsub connection must prove it is still alive.
            // No replay of an ambiguously delivered publication.
            _ = self.ticks.tick() => {
                match tokio::time::timeout(Duration::from_secs(2), self.sink.ping::<redis::Value>()).await {
                    Ok(Ok(_)) => Ok(None),
                    Ok(Err(_)) => Err("heartbeat"),
                    Err(_) => Err("heartbeat_timeout"),
                }
            }
            message = self.messages.next() => message.map(Some).ok_or("stream_closed"),
        }
    }
}

impl Events {
    async fn subscription_status(&self, kind: SubscriptionKind, online: bool) {
        match kind {
            SubscriptionKind::Scheduler => self.scheduler_status(online).await,
            SubscriptionKind::Statistics => self.statistics_status(online),
            SubscriptionKind::Playwright if online => {
                self.local_publish(Envelope::new(
                    "browser.sessions",
                    "reconcile",
                    serde_json::json!({}),
                ))
                .await;
            }
            _ => {}
        }
    }
    pub(super) async fn listen_subscriptions(self, kind: SubscriptionKind) {
        let Some(client) = self.redis.clone() else {
            return;
        };
        let mut delay = Duration::from_millis(500);
        let mut episode = Outage::default();
        loop {
            let reason = self
                .listen_subscription(&client, &mut episode, &mut delay, kind)
                .await;
            self.subscription_status(kind, false).await;
            client.failed(&mut episode, kind.label(), reason);
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    }

    pub(super) async fn listen_subscription(
        &self,
        client: &Valkey,
        episode: &mut Outage,
        delay: &mut Duration,
        kind: SubscriptionKind,
    ) -> &'static str {
        let sub = match client.subscribe(&kind.channel(self)).await {
            Ok(sub) => sub,
            Err(reason) => return reason,
        };
        self.subscription_status(kind, true).await;
        self.consume_subscription(Subscription::new(sub, kind), client, episode, delay)
            .await
    }

    async fn consume_subscription(
        &self,
        mut sub: Subscription,
        client: &Valkey,
        episode: &mut Outage,
        delay: &mut Duration,
    ) -> &'static str {
        loop {
            let message = match sub.next().await {
                Ok(message) => message,
                Err(reason) => return reason,
            };
            client.recovered(episode, sub.kind.label());
            *delay = Duration::from_millis(500);
            if let Some(message) = message {
                self.receive_subscription(sub.kind, &message).await;
            }
        }
    }

    async fn receive_subscription(&self, kind: SubscriptionKind, message: &redis::Msg) {
        let event = match kind {
            SubscriptionKind::Statistics => return self.statistics_message(message),
            SubscriptionKind::Playwright
                if message.get_channel_name() == &*self.playwright_channel =>
            {
                Self::playwright_change(message.get_payload_bytes())
            }
            SubscriptionKind::Playwright => None,
            SubscriptionKind::Scheduler => (message.get_channel_name() == &*self.scheduler_channel
                && message.get_payload_bytes() == b"changed")
                .then(|| Envelope::new("scheduler.jobs", "changed", serde_json::json!({}))),
            SubscriptionKind::Fanout(_) => self.remote_fanout(message.get_payload_bytes()),
        };
        if let Some(event) = event {
            self.local_publish(event).await;
        }
    }
}
