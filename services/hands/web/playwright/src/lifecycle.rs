//! One shared CDP recovery boundary. Chromium lifecycle is explicit;
//! reconnects never start or restart the independent process owner.
use crate::{
    cdp::{Cdp, CdpError, Endpoint},
    control::{Action, BrowserControlState, Control, ControlError},
};
use serde_json::json;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::{Mutex, Semaphore},
    time::{Instant, timeout},
};

#[derive(Debug, Error)]
pub enum LifecycleError {
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error(transparent)]
    Control(#[from] ControlError),
    #[error("Chromium was explicitly stopped; call browser_restart")]
    Stopped,
    #[error("Chromium CDP unavailable; reconnect cooldown active")]
    Cooldown,
    #[error("Chromium CDP startup exceeded configured deadline")]
    StartupTimeout,
    #[error("browser lifecycle worker stopped")]
    Worker,
}
type Result<T> = std::result::Result<T, LifecycleError>;

#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    pub connect: Duration,
    pub startup: Duration,
    pub reconnect_backoff: Duration,
}

struct State {
    client: Option<Cdp>,
    next_retry: Option<Instant>,
    last_probe: Option<Instant>,
    probe_failed_since: Option<(Instant, u64)>,
    explicitly_stopped: bool,
}

struct Inner {
    endpoint: Endpoint,
    control: Control,
    deadlines: Deadlines,
    state: Mutex<State>,
    closed: AtomicBool,
    waiters: Arc<Semaphore>,
}

#[derive(Clone)]
pub struct Lifecycle(Arc<Inner>);

impl Lifecycle {
    pub fn new(endpoint: Endpoint, control: Control, deadlines: Deadlines) -> Self {
        Self(Arc::new(Inner {
            endpoint,
            control,
            deadlines,
            closed: AtomicBool::new(false),
            waiters: Arc::new(Semaphore::new(64)),
            state: Mutex::new(State {
                client: None,
                next_retry: None,
                last_probe: None,
                probe_failed_since: None,
                explicitly_stopped: false,
            }),
        }))
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.0.endpoint
    }

    /// Passive callers can inspect an already owned connection, but cannot
    /// start a recovery task. Return None during transitions.
    pub fn attached(&self) -> Option<Cdp> {
        let state = self.0.state.try_lock().ok()?;
        state.client.as_ref().filter(|c| c.alive()).cloned()
    }

    pub async fn process_state(&self) -> Result<BrowserControlState> {
        Ok(self.0.control.state().await?)
    }

    fn stalled_probe(&self, state: &mut State, client: &Cdp) -> Result<()> {
        let responses = client.response_count();
        let since = match state.probe_failed_since {
            Some((since, observed)) if observed == responses => since,
            _ => {
                let now = Instant::now();
                state.probe_failed_since = Some((now, responses));
                now
            }
        };
        if since.elapsed() < self.0.deadlines.connect.max(Duration::from_secs(10)) {
            return Err(CdpError::Deadline.into());
        }
        eprintln!("shared CDP browser probe persistently unresponsive; recovering transport");
        Ok(())
    }

    fn observed_probe(
        &self,
        state: &mut State,
        client: Cdp,
        outcome: std::result::Result<serde_json::Value, CdpError>,
    ) -> Result<Option<Cdp>> {
        match outcome {
            Ok(_) => {
                state.last_probe = Some(Instant::now());
                state.probe_failed_since = None;
                Ok(Some(client))
            }
            Err(CdpError::Deadline) if client.alive() => {
                self.stalled_probe(state, &client)?;
                Ok(None)
            }
            Err(error) if client.alive() && error != CdpError::Disconnected => Err(error.into()),
            Err(_) => Ok(None),
        }
    }

    async fn probe_existing(&self, state: &mut State) -> Result<Option<Cdp>> {
        let Some(client) = state
            .client
            .as_ref()
            .filter(|client| client.alive())
            .cloned()
        else {
            return Ok(None);
        };
        if state
            .last_probe
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return Ok(Some(client));
        }
        let outcome = client
            .call("Browser.getVersion", json!({}), Duration::from_secs(2))
            .await;
        self.observed_probe(state, client, outcome)
    }

    async fn abandon_transport(state: &mut State) {
        state.last_probe = None;
        state.probe_failed_since = None;
        if let Some(client) = state.client.take() {
            client.close().await;
        }
    }

    async fn configure_connected(&self, client: &Cdp) -> std::result::Result<(), CdpError> {
        client
            .call("Browser.getVersion", json!({}), self.0.deadlines.connect)
            .await?;
        client
            .call("Target.getTargets", json!({}), self.0.deadlines.connect)
            .await?;
        client
            .call(
                "Target.setDiscoverTargets",
                json!({"discover":true}),
                self.0.deadlines.connect,
            )
            .await?;
        Ok(())
    }

    async fn start_transport(&self) -> Result<Cdp> {
        let remote = self.0.control.state().await?;
        if remote.manually_stopped {
            return Err(LifecycleError::Stopped);
        }
        let client = Cdp::connect(&self.0.endpoint, self.0.deadlines.connect).await?;
        if let Err(error) = self.configure_connected(&client).await {
            client.close().await;
            return Err(error.into());
        }
        Ok(client)
    }

    fn commit_transport(&self, state: &mut State, result: Result<Cdp>) -> Result<Cdp> {
        match result {
            Ok(client) => {
                state.next_retry = None;
                state.last_probe = Some(Instant::now());
                state.probe_failed_since = None;
                state.client = Some(client.clone());
                Ok(client)
            }
            Err(error) => {
                state.next_retry = Some(Instant::now() + self.0.deadlines.reconnect_backoff);
                Err(error)
            }
        }
    }

    async fn connect_locked(&self, state: &mut State) -> Result<Cdp> {
        if self.0.closed.load(Ordering::Acquire) {
            return Err(LifecycleError::Worker);
        }
        if state.explicitly_stopped {
            return Err(LifecycleError::Stopped);
        }
        if let Some(client) = self.probe_existing(state).await? {
            return Ok(client);
        }
        if state.next_retry.is_some_and(|until| Instant::now() < until) {
            return Err(LifecycleError::Cooldown);
        }
        Self::abandon_transport(state).await;
        let result = timeout(self.0.deadlines.startup, self.start_transport())
            .await
            .unwrap_or(Err(LifecycleError::StartupTimeout));
        self.commit_transport(state, result)
    }

    /// An independent owner task holds the transition lock. Dropping one
    /// caller's future cannot cancel an in-progress shared attach.
    pub async fn ensure(&self) -> Result<Cdp> {
        let permit = self
            .0
            .waiters
            .clone()
            .try_acquire_owned()
            .map_err(|_| CdpError::Busy)?;
        let owner = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let mut state = owner.0.state.lock().await;
            owner.connect_locked(&mut state).await
        })
        .await
        .map_err(|_| LifecycleError::Worker)?
    }

    /// Stop only our connection on Hand shutdown, not the browser.
    pub async fn shutdown(&self) {
        self.0.closed.store(true, Ordering::Release);
        let mut state = self.0.state.lock().await;
        if let Some(client) = state.client.take() {
            client.close().await;
        }
    }

    /// Explicit operator action. The caller supplies the launch manifest
    /// preparation callback; no restart is performed by ensure/status.
    pub async fn restart(
        &self,
        prepare: impl FnOnce() -> std::result::Result<(), ControlError> + Send + 'static,
    ) -> Result<Cdp> {
        let owner = self.clone();
        tokio::spawn(async move {
            let mut state = owner.0.state.lock().await;
            if owner.0.closed.load(Ordering::Acquire) {
                return Err(LifecycleError::Worker);
            }
            if let Some(client) = state.client.take() {
                client.close().await;
            }
            owner.0.control.command(Action::Restart, prepare).await?;
            state.explicitly_stopped = false;
            state.next_retry = None;
            owner.connect_locked(&mut state).await
        })
        .await
        .map_err(|_| LifecycleError::Worker)?
    }

    /// Start after an explicit operator profile reset; unlike restart,
    /// do not issue a second stop request.
    pub async fn start(
        &self,
        prepare: impl FnOnce() -> std::result::Result<(), ControlError> + Send + 'static,
    ) -> Result<Cdp> {
        let owner = self.clone();
        tokio::spawn(async move {
            let mut state = owner.0.state.lock().await;
            if owner.0.closed.load(Ordering::Acquire) {
                return Err(LifecycleError::Worker);
            }
            owner.0.control.command(Action::Start, prepare).await?;
            state.explicitly_stopped = false;
            state.next_retry = None;
            owner.connect_locked(&mut state).await
        })
        .await
        .map_err(|_| LifecycleError::Worker)?
    }
    pub async fn hard_stop(&self) -> Result<()> {
        let owner = self.clone();
        tokio::spawn(async move {
            let mut state = owner.0.state.lock().await;
            if owner.0.closed.load(Ordering::Acquire) {
                return Err(LifecycleError::Worker);
            }
            state.explicitly_stopped = true;
            if let Some(client) = state.client.take() {
                client.close().await;
            }
            owner.0.control.command(Action::Stop, || Ok(())).await?;
            Ok(())
        })
        .await
        .map_err(|_| LifecycleError::Worker)?
    }
}
