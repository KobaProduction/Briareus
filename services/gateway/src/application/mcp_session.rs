//! MCP session ownership and token lifetime, independent of HTTP and SDK state.
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::Instant;

const MAX_OWNER_BYTES: usize = 4096;

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct SessionOwner {
    subject: String,
    client_id: String,
}

impl SessionOwner {
    pub(crate) fn subject(&self) -> &str {
        &self.subject
    }

    pub(crate) fn from_principal(principal: &VerifiedPrincipal) -> Option<Self> {
        if principal.subject.len() > MAX_OWNER_BYTES || principal.client_id.len() > MAX_OWNER_BYTES
        {
            return None;
        }
        Some(Self {
            subject: principal.subject.clone(),
            client_id: principal.client_id.clone(),
        })
    }
}
pub(crate) fn token_deadline(expires_at: u64) -> Option<Instant> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let remaining = Duration::from_secs(expires_at).checked_sub(now)?;
    if remaining.is_zero() {
        return None;
    }
    Instant::now().checked_add(remaining)
}
