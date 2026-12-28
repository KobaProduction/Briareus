//! Transport-only ownership of opaque, upstream-issued session headers. No
//! Gateway-issued MCP sessions or SDK session manager.
use crate::application::mcp_session::SessionOwner;
use axum::http::{HeaderMap, Method, StatusCode};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::watch, time::Instant};

const MAX_SESSIONS: usize = 128;
const IDLE_TTL: Duration = Duration::from_secs(30 * 60);

pub(super) fn session_id(headers: &HeaderMap) -> Result<Option<String>, StatusCode> {
    let mut ids = headers.get_all(super::SESSION_HEADER).iter();
    let Some(value) = ids.next() else {
        return Ok(None);
    };
    let value = value.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
    if value.is_empty()
        || value.len() > 256
        || ids.next().is_some()
        || !value
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && b != b',')
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(Some(value.to_owned()))
}

struct OwnerRecord {
    // Random display identity scoped to this authenticated session lifetime.
    // The upstream header is never exposed in audit or telemetry.
    label: u128,
    owner: SessionOwner,
    last_used: Instant,
}
#[derive(Default)]
struct State {
    owners: HashMap<String, OwnerRecord>,
    pending: usize,
}
pub(super) struct SessionBoundary {
    state: Mutex<State>,
    closed: watch::Sender<bool>,
}

fn expire_idle_sessions(state: &mut State, now: Instant) {
    state
        .owners
        .retain(|_, entry| now.duration_since(entry.last_used) < IDLE_TTL);
}

fn touch_owned_session(
    state: &mut State,
    id: &str,
    owner: &SessionOwner,
    now: Instant,
) -> Result<u128, StatusCode> {
    let record = state
        .owners
        .get_mut(id)
        .filter(|record| &record.owner == owner)
        .ok_or(StatusCode::NOT_FOUND)?;
    record.last_used = now;
    Ok(record.label)
}

fn reserve_new_session(state: &mut State) -> Result<(), StatusCode> {
    if state.owners.len() + state.pending >= MAX_SESSIONS {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    state.pending += 1;
    Ok(())
}

fn new_admission(
    boundary: &Arc<SessionBoundary>,
    id: Option<&str>,
    owner: &SessionOwner,
    reserved: bool,
    label: Option<u128>,
) -> Admission {
    Admission {
        boundary: boundary.clone(),
        id: id.map(str::to_owned),
        label,
        owner: owner.clone(),
        reserved,
    }
}

impl SessionBoundary {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            closed: watch::channel(false).0,
        }
    }
    pub(super) fn invalidate(&self) {
        self.closed.send_replace(true);
    }
    pub(super) async fn invalidated(&self) {
        let mut receiver = self.closed.subscribe();
        let _ = receiver.wait_for(|v| *v).await;
    }
    pub(super) fn admit(
        self: &Arc<Self>,
        id: Option<&str>,
        owner: &SessionOwner,
        method: &Method,
    ) -> Result<Admission, StatusCode> {
        if *self.closed.borrow() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let now = Instant::now();
        expire_idle_sessions(&mut state, now);
        let reserved = id.is_none() && *method == Method::POST;
        if reserved {
            reserve_new_session(&mut state)?;
        }
        let label = id
            .map(|id| touch_owned_session(&mut state, id, owner, now))
            .transpose()?;
        Ok(new_admission(self, id, owner, reserved, label))
    }
}

pub(super) struct Admission {
    pub(super) label: Option<u128>,
    boundary: Arc<SessionBoundary>,
    id: Option<String>,
    owner: SessionOwner,
    reserved: bool,
}
impl Drop for Admission {
    fn drop(&mut self) {
        if self.reserved
            && let Ok(mut state) = self.boundary.state.lock()
        {
            state.pending = state.pending.saturating_sub(1);
        }
    }
}
fn complete_existing_session(
    state: &mut State,
    id: &str,
    returned: Option<&str>,
    status: StatusCode,
    method: &Method,
) -> Result<(), StatusCode> {
    if returned.is_some_and(|returned| returned != id) {
        return Err(StatusCode::BAD_GATEWAY);
    }
    if status == StatusCode::NOT_FOUND || (*method == Method::DELETE && status.is_success()) {
        state.owners.remove(id);
    }
    Ok(())
}

impl OwnerRecord {
    fn new(owner: &SessionOwner) -> Self {
        Self {
            label: rand::random(),
            owner: owner.clone(),
            last_used: Instant::now(),
        }
    }
}
fn complete_new_session(
    state: &mut State,
    owner: &SessionOwner,
    returned: Option<&str>,
    status: StatusCode,
    method: &Method,
) -> Result<(), StatusCode> {
    let Some(id) = returned else {
        return Ok(());
    };
    if *method != Method::POST
        || !status.is_success()
        || state.owners.contains_key(id)
        || state.owners.len() >= MAX_SESSIONS
    {
        return Err(StatusCode::BAD_GATEWAY);
    }
    state.owners.insert(id.to_owned(), OwnerRecord::new(owner));
    Ok(())
}

impl Admission {
    pub(super) fn complete(
        mut self,
        status: StatusCode,
        returned: Option<&str>,
        method: &Method,
    ) -> Result<(), StatusCode> {
        let mut state = self
            .boundary
            .state
            .lock()
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if self.reserved {
            state.pending = state.pending.saturating_sub(1);
            self.reserved = false;
        }
        if *self.boundary.closed.borrow() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        match self.id.as_deref() {
            Some(id) => complete_existing_session(&mut state, id, returned, status, method),
            None => complete_new_session(&mut state, &self.owner, returned, status, method),
        }
    }
}
