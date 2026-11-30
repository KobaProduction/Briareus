//! Browser session use cases; independent of HTTP routes and OIDC SDK.
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

pub(crate) const TICKET_PREFIX: &str = "briareus-session.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshFailure {
    Denied,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VerificationFailure {
    Unavailable,
    Expired,
    MissingGrant,
    Rejected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SessionError {
    Unauthorized,
    Forbidden,
    Unavailable,
}

pub(crate) trait SessionTokens {
    fn principal(&self) -> &VerifiedPrincipal;
    fn can_refresh(&self) -> bool;
    fn locale(&self) -> Option<&str>;
}

pub(crate) trait SessionTokenProvider {
    type Tokens: SessionTokens + Send + Sync;
    fn refresh(
        &self,
        previous: &Self::Tokens,
    ) -> impl Future<Output = Result<Self::Tokens, RefreshFailure>> + Send;
    fn verify_current(
        &self,
        tokens: &Self::Tokens,
    ) -> impl Future<Output = Result<VerifiedPrincipal, VerificationFailure>> + Send;
}

pub(crate) struct Pending<P> {
    pub(crate) transaction: Option<P>,
    pub(crate) return_to: String,
    pub(crate) deadline: Instant,
}
struct TokenState<T> {
    tokens: T,
    retry_after: Instant,
}
pub(crate) struct Entry<T> {
    ticket: String,
    pub(crate) csrf: String,
    active: Arc<AtomicBool>,
    deadline: Instant,
    tokens: tokio::sync::Mutex<TokenState<T>>,
}
pub(crate) struct Store<P, T> {
    pub(crate) pending: HashMap<String, Pending<P>>,
    pub(crate) browser: HashMap<String, Arc<Entry<T>>>,
    pub(crate) internal: HashMap<String, Arc<Entry<T>>>,
}

impl<P, T> Default for Store<P, T> {
    fn default() -> Self {
        Self {
            pending: HashMap::new(),
            browser: HashMap::new(),
            internal: HashMap::new(),
        }
    }
}

impl<P, T> Store<P, T> {
    pub(crate) fn remove(&mut self, id: &str) {
        if let Some(entry) = self.browser.remove(id) {
            entry.active.store(false, Ordering::Release);
            self.internal.remove(&entry.ticket);
        }
    }

    pub(crate) fn prune(&mut self) {
        let now = Instant::now();
        self.pending.retain(|_, entry| entry.deadline > now);
        let expired = self
            .browser
            .iter()
            .filter(|(_, entry)| entry.deadline <= now || !entry.active.load(Ordering::Acquire))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in expired {
            self.remove(&id);
        }
    }
}

impl<T> Entry<T> {
    pub(crate) fn new(ticket: String, csrf: String, tokens: T, ttl: Duration) -> Self {
        Self {
            ticket,
            csrf,
            active: Arc::new(AtomicBool::new(true)),
            deadline: Instant::now() + ttl,
            tokens: tokio::sync::Mutex::new(TokenState {
                tokens,
                retry_after: Instant::now(),
            }),
        }
    }
}

#[derive(Clone)]
pub(crate) struct SessionLease {
    active: Arc<AtomicBool>,
    deadline: Instant,
    expires_at: u64,
}

impl SessionLease {
    pub fn session_active(&self) -> bool {
        self.active.load(Ordering::Acquire) && self.deadline > Instant::now()
    }

    pub fn is_active(&self) -> bool {
        self.session_active()
            && SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .is_ok_and(|now| now.as_secs() < self.expires_at)
    }

    pub async fn wait_inactive(&self) {
        while self.is_active() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

pub(crate) struct AuthorizedSession {
    pub ticket: String,
    pub principal: VerifiedPrincipal,
    pub lease: SessionLease,
    pub(crate) csrf: String,
    pub(crate) locale: Option<String>,
}

impl AuthorizedSession {
    pub fn matches_csrf(&self, value: &str) -> bool {
        matches_csrf(&self.csrf, value)
    }
}

pub(crate) fn matches_csrf(expected: &str, value: &str) -> bool {
    valid_id(value) && bool::from(expected.as_bytes().ct_eq(value.as_bytes()))
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.len() == 43
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub(crate) async fn resolve_session<P: SessionTokenProvider>(
    provider: &P,
    entry: Arc<Entry<P::Tokens>>,
) -> Result<AuthorizedSession, SessionError> {
    if !entry.active.load(Ordering::Acquire) || entry.deadline <= Instant::now() {
        return Err(SessionError::Unauthorized);
    }
    let mut guard = entry.tokens.lock().await;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| SessionError::Unavailable)?
        .as_secs();
    if guard.tokens.principal().expires_at <= now.saturating_add(45)
        && guard.tokens.can_refresh()
        && Instant::now() >= guard.retry_after
    {
        match provider.refresh(&guard.tokens).await {
            Ok(tokens) => guard.tokens = tokens,
            Err(RefreshFailure::Denied) => {
                entry.active.store(false, Ordering::Release);
                return Err(SessionError::Unauthorized);
            }
            Err(RefreshFailure::Unavailable) => {
                guard.retry_after = Instant::now() + Duration::from_secs(5);
                if guard.tokens.principal().expires_at <= now {
                    return Err(SessionError::Unavailable);
                }
            }
        }
    }
    let principal = provider
        .verify_current(&guard.tokens)
        .await
        .map_err(|error| match error {
            VerificationFailure::Unavailable => SessionError::Unavailable,
            VerificationFailure::Expired
                if guard.tokens.can_refresh() && Instant::now() < guard.retry_after =>
            {
                SessionError::Unavailable
            }
            VerificationFailure::MissingGrant => {
                entry.active.store(false, Ordering::Release);
                SessionError::Forbidden
            }
            _ => {
                entry.active.store(false, Ordering::Release);
                SessionError::Unauthorized
            }
        })?;
    if !entry.active.load(Ordering::Acquire) || entry.deadline <= Instant::now() {
        return Err(SessionError::Unauthorized);
    }
    Ok(AuthorizedSession {
        ticket: entry.ticket.clone(),
        lease: SessionLease {
            active: entry.active.clone(),
            deadline: entry.deadline,
            expires_at: principal.expires_at,
        },
        principal,
        csrf: entry.csrf.clone(),
        locale: guard.tokens.locale().map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct Tokens {
        principal: VerifiedPrincipal,
    }
    impl SessionTokens for Tokens {
        fn principal(&self) -> &VerifiedPrincipal {
            &self.principal
        }
        fn can_refresh(&self) -> bool {
            true
        }
        fn locale(&self) -> Option<&str> {
            Some("ru")
        }
    }

    struct Provider {
        refreshes: AtomicUsize,
        denied: bool,
    }
    impl SessionTokenProvider for Provider {
        type Tokens = Tokens;
        async fn refresh(&self, _: &Tokens) -> Result<Tokens, RefreshFailure> {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
            if self.denied {
                Err(RefreshFailure::Denied)
            } else {
                Ok(tokens(600))
            }
        }
        async fn verify_current(
            &self,
            tokens: &Tokens,
        ) -> Result<VerifiedPrincipal, VerificationFailure> {
            Ok(tokens.principal.clone())
        }
    }

    fn tokens(lifetime: u64) -> Tokens {
        Tokens {
            principal: VerifiedPrincipal {
                subject: "user".into(),
                username: "user".into(),
                display_name: "User".into(),
                roles: vec!["node".into()],
                client_id: "panel".into(),
                scopes: vec![],
                expires_at: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    + lifetime,
            },
        }
    }

    #[tokio::test]
    async fn concurrent_session_resolution_refreshes_once_and_revocation_invalidates_lease() {
        let provider = Provider {
            refreshes: AtomicUsize::new(0),
            denied: false,
        };
        let entry = Arc::new(Entry::new(
            "ticket".into(),
            "csrf".into(),
            tokens(1),
            Duration::from_secs(60),
        ));
        let (first, second) = tokio::join!(
            resolve_session(&provider, entry.clone()),
            resolve_session(&provider, entry.clone())
        );
        let first = first.unwrap();
        assert_eq!(second.unwrap().principal, first.principal);
        assert_eq!(provider.refreshes.load(Ordering::SeqCst), 1);
        assert!(first.lease.is_active());
        let mut store = Store::<(), Tokens>::default();
        store.browser.insert("browser".into(), entry.clone());
        store.internal.insert("ticket".into(), entry.clone());
        store.remove("browser");
        assert!(!first.lease.is_active());
        assert!(store.internal.is_empty());
        assert!(matches!(
            resolve_session(&provider, entry).await,
            Err(SessionError::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn denied_refresh_revokes_the_entry() {
        let provider = Provider {
            refreshes: AtomicUsize::new(0),
            denied: true,
        };
        let entry = Arc::new(Entry::new(
            "ticket".into(),
            "csrf".into(),
            tokens(1),
            Duration::from_secs(60),
        ));
        for _ in 0..2 {
            assert!(matches!(
                resolve_session(&provider, entry.clone()).await,
                Err(SessionError::Unauthorized)
            ));
        }
        assert_eq!(provider.refreshes.load(Ordering::SeqCst), 1);
    }
}
