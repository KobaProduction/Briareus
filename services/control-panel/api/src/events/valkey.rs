//! Bounded command connection reuse; no replay of ambiguous writes.
use briareus_telemetry::TelemetryProviders;
use opentelemetry::logs::{AnyValue, LogRecord, Logger, Severity};
use redis::aio::MultiplexedConnection;
use std::{
    sync::{Arc, Mutex as StateMutex},
    time::Duration,
};
use tokio::{
    sync::{Mutex, Semaphore},
    time::{Instant, timeout_at},
};

const COMMAND_BUDGET: Duration = Duration::from_secs(1);
const RETRY_DELAY: Duration = Duration::from_millis(500);
const WARNING_GRACE: Duration = Duration::from_secs(15);
const WARNING_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy)]
pub(super) enum Operation {
    Policy,
    Publish,
    Snapshot,
}
impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Policy => "policy",
            Self::Publish => "publish",
            Self::Snapshot => "snapshot",
        }
    }
}

#[derive(Default)]
pub(super) struct Outage {
    started: Option<Instant>,
    warned: Option<Instant>,
    attempts: u64,
}
impl Outage {
    fn failed(&mut self, now: Instant) -> bool {
        let start = *self.started.get_or_insert(now);
        self.attempts = self.attempts.saturating_add(1);
        if now.duration_since(start) >= WARNING_GRACE
            && self
                .warned
                .is_none_or(|last| now.duration_since(last) >= WARNING_INTERVAL)
        {
            self.warned = Some(now);
            true
        } else {
            false
        }
    }
    fn recovered(&mut self) -> Option<(u64, Duration)> {
        let started = self.started.take()?;
        let attempts = self.attempts;
        self.attempts = 0;
        self.warned = None;
        Some((attempts, started.elapsed()))
    }
}

#[derive(Default)]
struct CommandState {
    socket: Option<Arc<MultiplexedConnection>>,
    retry_at: Option<Instant>,
    outage: Outage,
}
pub(super) struct Valkey {
    pub(super) client: redis::Client,
    commands: StateMutex<CommandState>,
    connecting: Mutex<()>,
    admission: Semaphore,
    telemetry: Option<Arc<TelemetryProviders>>,
}
impl Valkey {
    pub(super) fn new(client: redis::Client, telemetry: Option<Arc<TelemetryProviders>>) -> Self {
        Self {
            client,
            commands: StateMutex::new(CommandState::default()),
            connecting: Mutex::new(()),
            admission: Semaphore::new(64),
            telemetry,
        }
    }

    fn emit(
        &self,
        recovery: bool,
        channel: &'static str,
        reason: &'static str,
        attempts: u64,
        elapsed: Duration,
    ) {
        let (level, body, severity) = if recovery {
            ("INFO", "Valkey transport recovered", Severity::Info)
        } else {
            ("WARNING", "Valkey transport unavailable", Severity::Warn)
        };
        eprintln!(
            "{level} {body} channel={channel} reason={reason} attempts={attempts} outage_seconds={:.1}",
            elapsed.as_secs_f64()
        );
        if let Some(telemetry) = &self.telemetry {
            let logger = telemetry.logger("briareus.valkey");
            let mut record = logger.create_log_record();
            record.set_body(body.into());
            record.set_severity_number(severity);
            record.set_severity_text(level);
            record.add_attributes([
                ("valkey.channel", AnyValue::from(channel)),
                ("valkey.reason", AnyValue::from(reason)),
                (
                    "valkey.failed_attempts",
                    AnyValue::from(i64::try_from(attempts).unwrap_or(i64::MAX)),
                ),
                (
                    "valkey.outage_seconds",
                    AnyValue::from(elapsed.as_secs_f64()),
                ),
            ]);
            logger.emit(record);
        }
    }

    pub(super) fn failed(&self, episode: &mut Outage, channel: &'static str, reason: &'static str) {
        if episode.failed(Instant::now()) {
            self.emit(
                false,
                channel,
                reason,
                episode.attempts,
                episode.started.unwrap().elapsed(),
            );
        }
    }
    pub(super) fn recovered(&self, episode: &mut Outage, channel: &'static str) {
        if let Some((attempts, elapsed)) = episode.recovered() {
            self.emit(true, channel, "success", attempts, elapsed);
        }
    }

    fn invalidate(&self, state: &mut CommandState, reason: &'static str, operation: Operation) {
        state.socket = None;
        state.retry_at = Some(Instant::now() + RETRY_DELAY);
        self.failed(&mut state.outage, operation.name(), reason);
    }

    async fn connection(
        &self,
        deadline: Instant,
        operation: Operation,
    ) -> Option<Arc<MultiplexedConnection>> {
        // A separate async gate serializes connection establishment. State is
        // never held across network I/O; completing an old command cannot
        // wait on a new socket's handshake beyond its own deadline.
        {
            let state = self.commands.lock().ok()?;
            if let Some(socket) = &state.socket {
                return Some(socket.clone());
            }
            if Self::cooling_down(&state, operation) {
                return None;
            }
        }
        let _connect = timeout_at(deadline, self.connecting.lock()).await.ok()?;
        {
            let state = self.commands.lock().ok()?;
            if let Some(socket) = &state.socket {
                return Some(socket.clone());
            }
            if Self::cooling_down(&state, operation) {
                return None;
            }
        }
        // Policy writes retain their prior best-effort attempt on every
        // database read/update; realtime cooldown must not suppress them.
        let result = timeout_at(deadline, self.client.get_multiplexed_async_connection()).await;
        let mut state = self.commands.lock().ok()?;
        match result {
            Ok(Ok(socket)) => {
                let socket = Arc::new(socket);
                state.socket = Some(socket.clone());
                state.retry_at = None;
                Some(socket)
            }
            Ok(Err(_)) => {
                self.invalidate(&mut state, "connect", operation);
                None
            }
            Err(_) => {
                self.invalidate(&mut state, "connect_timeout", operation);
                None
            }
        }
    }

    fn cooling_down(state: &CommandState, operation: Operation) -> bool {
        !matches!(operation, Operation::Policy)
            && state.retry_at.is_some_and(|at| Instant::now() < at)
    }

    pub(super) async fn query<T>(
        &self,
        operation: Operation,
        action: impl AsyncFnOnce(&mut MultiplexedConnection) -> redis::RedisResult<T>,
    ) -> Option<T> {
        let deadline = Instant::now() + COMMAND_BUDGET;
        let _permit = timeout_at(deadline, self.admission.acquire())
            .await
            .ok()?
            .ok()?;
        let socket = self.connection(deadline, operation).await?;
        let mut connection = (*socket).clone();
        let result = timeout_at(deadline, action(&mut connection)).await;
        // A late failure from an obsolete socket must not invalidate a
        // replacement. Never replay a possibly committed command.
        let mut state = self.commands.lock().ok()?;
        if state
            .socket
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &socket))
        {
            match &result {
                Ok(Ok(_)) => self.recovered(&mut state.outage, operation.name()),
                Ok(Err(_)) => self.invalidate(&mut state, "command", operation),
                Err(_) => self.invalidate(&mut state, "command_timeout", operation),
            }
        }
        result.ok()?.ok()
    }
}
