use super::*;
#[derive(Clone, Copy)]
pub(super) enum SubscriptionKind {
    Fanout(Duration),
    Playwright,
    Scheduler,
}

impl SubscriptionKind {
    pub(super) fn channel(self, bus: &Events) -> String {
        match self {
            Self::Fanout(_) => bus.channel(),
            Self::Playwright => bus.playwright_channel.to_string(),
            Self::Scheduler => bus.scheduler_channel.to_string(),
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Fanout(_) => "subscriber",
            Self::Playwright => "playwright_subscriber",
            Self::Scheduler => "scheduler_subscriber",
        }
    }

    fn heartbeat(self) -> Duration {
        match self {
            Self::Fanout(heartbeat) => heartbeat,
            Self::Playwright | Self::Scheduler => Duration::from_secs(10),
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
