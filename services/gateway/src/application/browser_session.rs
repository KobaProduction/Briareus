//! Browser session use cases; independent of HTTP routes and OIDC SDK.
use super::browser_login::{
    AuthorizationOutcome, BrowserLoginProvider, CallbackInput, ExchangeFailure, LoginFailure,
    LoginOptions, ReturnTarget,
};
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use url::Url;

pub(crate) const TICKET_PREFIX: &str = "briareus-session.";
pub(crate) const TRANSACTION_TTL: Duration = Duration::from_secs(600);
pub(crate) const SESSION_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_PENDING: usize = 256;
const MAX_SESSIONS: usize = 256;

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
    InvalidClaims,
    InvalidAudience,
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

struct Pending<P> {
    transaction: Option<P>,
    return_to: ReturnTarget,
    deadline: Instant,
}
struct TokenState<T> {
    tokens: T,
    retry_after: Instant,
}
struct Entry<T> {
    ticket: String,
    csrf: String,
    active: Arc<AtomicBool>,
    deadline: Instant,
    tokens: tokio::sync::Mutex<TokenState<T>>,
}
struct Store<P, T> {
    pending: HashMap<String, Pending<P>>,
    browser: HashMap<String, Arc<Entry<T>>>,
    internal: HashMap<String, Arc<Entry<T>>>,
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
    fn remove(&mut self, id: &str) {
        if let Some(entry) = self.browser.remove(id) {
            entry.active.store(false, Ordering::Release);
            self.internal.remove(&entry.ticket);
        }
    }

    fn prune(&mut self) {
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

    fn queue_pending(
        &mut self,
        id: String,
        transaction: P,
        return_to: ReturnTarget,
        previous: Option<&str>,
    ) -> Result<(), LoginFailure> {
        self.prune();
        if let Some(previous) = previous {
            self.pending.remove(previous);
        }
        if self.pending.len() >= MAX_PENDING || self.pending.contains_key(&id) {
            return Err(LoginFailure::Capacity);
        }
        self.pending.insert(
            id,
            Pending {
                transaction: Some(transaction),
                return_to,
                deadline: Instant::now() + TRANSACTION_TTL,
            },
        );
        Ok(())
    }

    fn claim_pending(&mut self, id: &str) -> Result<P, LoginFailure> {
        self.prune();
        let pending = self
            .pending
            .get_mut(id)
            .ok_or(LoginFailure::TransactionNotFound)?;
        pending
            .transaction
            .take()
            .ok_or(LoginFailure::TransactionConsumed)
    }

    fn register_browser(
        &mut self,
        id: String,
        ticket: String,
        tokens: T,
        generate_id: fn() -> String,
    ) -> Result<(), LoginFailure> {
        if self.browser.len() >= MAX_SESSIONS
            || self.browser.contains_key(&id)
            || self.internal.contains_key(&ticket)
        {
            return Err(LoginFailure::Capacity);
        }
        let entry = Arc::new(Entry::new(
            ticket.clone(),
            generate_id(),
            tokens,
            SESSION_TTL,
        ));
        self.browser.insert(id, entry.clone());
        self.internal.insert(ticket, entry);
        Ok(())
    }
}

impl<T> Entry<T> {
    fn new(ticket: String, csrf: String, tokens: T, ttl: Duration) -> Self {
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

fn live<T>(entry: &Entry<T>) -> bool {
    entry.active.load(Ordering::Acquire) && entry.deadline > Instant::now()
}

fn unix_time() -> Result<u64, SessionError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|time| time.as_secs())
        .map_err(|_| SessionError::Unavailable)
}

fn refresh_due<T: SessionTokens>(state: &TokenState<T>, now: u64) -> bool {
    state.tokens.principal().expires_at <= now.saturating_add(45)
        && state.tokens.can_refresh()
        && Instant::now() >= state.retry_after
}

fn refresh_failure<T: SessionTokens>(
    entry: &Entry<T>,
    state: &mut TokenState<T>,
    now: u64,
    failure: RefreshFailure,
) -> Result<(), SessionError> {
    match failure {
        RefreshFailure::Denied => {
            entry.active.store(false, Ordering::Release);
            Err(SessionError::Unauthorized)
        }
        RefreshFailure::Unavailable => {
            state.retry_after = Instant::now() + Duration::from_secs(5);
            if state.tokens.principal().expires_at <= now {
                return Err(SessionError::Unavailable);
            }
            Ok(())
        }
    }
}

async fn refresh_if_due<P: SessionTokenProvider>(
    provider: &P,
    entry: &Entry<P::Tokens>,
    state: &mut TokenState<P::Tokens>,
    now: u64,
) -> Result<(), SessionError> {
    if !refresh_due(state, now) {
        return Ok(());
    }
    match provider.refresh(&state.tokens).await {
        Ok(tokens) => state.tokens = tokens,
        Err(failure) => refresh_failure(entry, state, now, failure)?,
    }
    Ok(())
}

fn verification_error<T: SessionTokens>(
    error: VerificationFailure,
    entry: &Entry<T>,
    state: &TokenState<T>,
) -> SessionError {
    match error {
        VerificationFailure::Unavailable => SessionError::Unavailable,
        VerificationFailure::Expired
            if state.tokens.can_refresh() && Instant::now() < state.retry_after =>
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
    }
}

fn authorized_session<T: SessionTokens>(
    entry: &Entry<T>,
    state: &TokenState<T>,
    principal: VerifiedPrincipal,
) -> AuthorizedSession {
    AuthorizedSession {
        ticket: entry.ticket.clone(),
        lease: SessionLease {
            active: entry.active.clone(),
            deadline: entry.deadline,
            expires_at: principal.expires_at,
        },
        principal,
        csrf: entry.csrf.clone(),
        locale: state.tokens.locale().map(str::to_owned),
    }
}

async fn resolve_session<P: SessionTokenProvider>(
    provider: &P,
    entry: Arc<Entry<P::Tokens>>,
) -> Result<AuthorizedSession, SessionError> {
    if !live(&entry) {
        return Err(SessionError::Unauthorized);
    }
    let mut guard = entry.tokens.lock().await;
    // A caller waiting for the refresh lock may have been revoked.
    if !live(&entry) {
        return Err(SessionError::Unauthorized);
    }
    refresh_if_due(provider, &entry, &mut guard, unix_time()?).await?;
    let principal = provider
        .verify_current(&guard.tokens)
        .await
        .map_err(|error| verification_error(error, &entry, &guard))?;
    if !live(&entry) {
        return Err(SessionError::Unauthorized);
    }
    Ok(authorized_session(&entry, &guard, principal))
}

/// The application owns the bounded store and every state transition.
/// HTTP adapters provide parsed, validated inputs and render these results.
pub(crate) struct BrowserSessionService<P: BrowserLoginProvider> {
    provider: P,
    issuer: String,
    generate_id: fn() -> String,
    store: Mutex<Store<P::Transaction, P::Tokens>>,
}

pub(crate) struct StartedLogin {
    pub(crate) id: String,
    pub(crate) authorization_url: Url,
}

pub(crate) struct CompletedLogin {
    pub(crate) id: String,
    pub(crate) return_to: ReturnTarget,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LogoutFailure {
    MissingCsrf,
    SessionChanged,
}

impl<P: BrowserLoginProvider> BrowserSessionService<P> {
    pub(crate) fn new(provider: P, issuer: String, generate_id: fn() -> String) -> Self {
        Self {
            provider,
            issuer,
            generate_id,
            store: Mutex::new(Store::default()),
        }
    }

    pub(crate) fn begin(
        &self,
        options: LoginOptions,
        previous: Option<&str>,
    ) -> Result<StartedLogin, LoginFailure> {
        let (authorization_url, transaction) = self.provider.begin_login(&options);
        let id = (self.generate_id)();
        self.store
            .lock()
            .expect("session store lock")
            .queue_pending(id.clone(), transaction, options.return_to, previous)?;
        Ok(StartedLogin {
            id,
            authorization_url,
        })
    }

    fn claim_transaction(&self, id: &str) -> Result<P::Transaction, LoginFailure> {
        self.store
            .lock()
            .expect("session store lock")
            .claim_pending(id)
    }

    fn remove_pending(&self, id: &str) {
        self.store
            .lock()
            .expect("session store lock")
            .pending
            .remove(id);
    }

    fn trusted_callback(&self, transaction: &P::Transaction, callback: &CallbackInput) -> bool {
        self.provider
            .check_state(transaction, &callback.state)
            .is_ok()
            && callback
                .issuer
                .as_ref()
                .is_none_or(|issuer| issuer == &self.issuer)
    }

    fn callback_code<'a>(
        &self,
        id: &str,
        transaction: &P::Transaction,
        callback: &'a CallbackInput,
    ) -> Result<&'a str, LoginFailure> {
        if !self.trusted_callback(transaction, callback) {
            self.remove_pending(id);
            return Err(LoginFailure::InvalidTransaction);
        }
        match &callback.outcome {
            AuthorizationOutcome::Code(code) => Ok(code),
            AuthorizationOutcome::Denied(denial) => {
                self.remove_pending(id);
                Err(LoginFailure::ProviderDenied(*denial))
            }
        }
    }

    fn finish_exchange(
        &self,
        pending_id: &str,
        previous_session: Option<&str>,
        result: Result<P::Tokens, ExchangeFailure>,
    ) -> Result<CompletedLogin, LoginFailure> {
        let mut store = self.store.lock().expect("session store lock");
        store.prune();
        let pending = store
            .pending
            .remove(pending_id)
            .ok_or(LoginFailure::ExpiredDuringExchange)?;
        let tokens = result.map_err(LoginFailure::Exchange)?;
        if let Some(previous) = previous_session {
            store.remove(previous);
        }
        let id = (self.generate_id)();
        let ticket = format!("{TICKET_PREFIX}{}", (self.generate_id)());
        store.register_browser(id.clone(), ticket, tokens, self.generate_id)?;
        Ok(CompletedLogin {
            id,
            return_to: pending.return_to,
        })
    }

    pub(crate) async fn complete(
        &self,
        id: &str,
        callback: CallbackInput,
        previous_session: Option<&str>,
    ) -> Result<CompletedLogin, LoginFailure> {
        let transaction = self.claim_transaction(id)?;
        let code = self.callback_code(id, &transaction, &callback)?;
        let result = self
            .provider
            .complete_login(transaction, &callback.state, code)
            .await;
        self.finish_exchange(id, previous_session, result)
    }

    pub(crate) fn logout(
        &self,
        browser_id: Option<&str>,
        pending_id: Option<&str>,
        csrf: Option<&str>,
    ) -> Result<(), LogoutFailure> {
        let mut store = self.store.lock().expect("session store lock");
        store.prune();
        if let Some(id) = browser_id {
            if let Some(entry) = store.browser.get(id) {
                let csrf = csrf.ok_or(LogoutFailure::MissingCsrf)?;
                if !matches_csrf(&entry.csrf, csrf) {
                    return Err(LogoutFailure::SessionChanged);
                }
            }
            store.remove(id);
        }
        if let Some(id) = pending_id {
            store.pending.remove(id);
        }
        Ok(())
    }

    pub(crate) async fn authorize(&self, id: &str) -> Result<AuthorizedSession, SessionError> {
        let entry = {
            let mut store = self.store.lock().expect("session store lock");
            store.prune();
            store
                .browser
                .get(id)
                .cloned()
                .ok_or(SessionError::Unauthorized)?
        };
        resolve_session(&self.provider, entry).await
    }

    pub(crate) async fn verify_ticket(
        &self,
        ticket: &str,
    ) -> Result<VerifiedPrincipal, SessionError> {
        if !ticket.strip_prefix(TICKET_PREFIX).is_some_and(valid_id) {
            return Err(SessionError::Unauthorized);
        }
        let entry = {
            let mut store = self.store.lock().expect("session store lock");
            store.prune();
            store
                .internal
                .get(ticket)
                .cloned()
                .ok_or(SessionError::Unauthorized)?
        };
        resolve_session(&self.provider, entry)
            .await
            .map(|session| session.principal)
    }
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
        exchanges: AtomicUsize,
        denied: bool,
        block_exchange: bool,
        exchange_started: tokio::sync::Notify,
        exchange_resume: tokio::sync::Notify,
    }
    impl Provider {
        fn new(denied: bool) -> Self {
            Self {
                refreshes: AtomicUsize::new(0),
                exchanges: AtomicUsize::new(0),
                denied,
                block_exchange: false,
                exchange_started: tokio::sync::Notify::new(),
                exchange_resume: tokio::sync::Notify::new(),
            }
        }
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

    async fn assert_removal_revokes_session(
        provider: &Provider,
        entry: Arc<Entry<Tokens>>,
        lease: SessionLease,
    ) {
        let mut store = Store::<(), Tokens>::default();
        store.browser.insert("browser".into(), entry.clone());
        store.internal.insert("ticket".into(), entry.clone());
        store.remove("browser");
        assert!(!lease.is_active());
        assert!(store.internal.is_empty());
        assert!(matches!(
            resolve_session(provider, entry).await,
            Err(SessionError::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn concurrent_session_resolution_refreshes_once_and_revocation_invalidates_lease() {
        let provider = Provider::new(false);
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
        assert_removal_revokes_session(&provider, entry, first.lease).await;
    }

    #[tokio::test]
    async fn denied_refresh_revokes_the_entry() {
        let provider = Provider::new(true);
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
    impl BrowserLoginProvider for Provider {
        type Transaction = &'static str;

        fn begin_login(&self, _: &LoginOptions) -> (Url, Self::Transaction) {
            (
                Url::parse("https://issuer.example/authorize").unwrap(),
                "fixture-state",
            )
        }

        fn check_state(
            &self,
            transaction: &Self::Transaction,
            state: &str,
        ) -> Result<(), crate::application::browser_login::ExchangeFailure> {
            use crate::application::browser_login::ExchangeFailure;
            if *transaction == state {
                Ok(())
            } else {
                Err(ExchangeFailure::InvalidState)
            }
        }

        async fn complete_login(
            &self,
            transaction: Self::Transaction,
            state: &str,
            code: &str,
        ) -> Result<Tokens, crate::application::browser_login::ExchangeFailure> {
            use crate::application::browser_login::ExchangeFailure;
            self.check_state(&transaction, state)?;
            self.exchanges.fetch_add(1, Ordering::SeqCst);
            if self.block_exchange {
                self.exchange_started.notify_one();
                self.exchange_resume.notified().await;
            }
            if code != "fixture-code" {
                return Err(ExchangeFailure::InvalidCode);
            }
            Ok(tokens(600))
        }
    }

    fn next_id() -> String {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        format!("{:043}", NEXT.fetch_add(1, Ordering::Relaxed))
    }

    fn service(provider: Provider) -> BrowserSessionService<Provider> {
        BrowserSessionService::new(provider, "https://issuer.example".into(), next_id)
    }

    fn options() -> LoginOptions {
        LoginOptions {
            locale: crate::application::browser_login::LoginLocale::Russian,
            select_account: false,
            return_to: ReturnTarget::from_requested(Some("/admin/#files")),
        }
    }

    fn callback() -> CallbackInput {
        CallbackInput {
            state: "fixture-state".into(),
            issuer: Some("https://issuer.example".into()),
            outcome: AuthorizationOutcome::Code("fixture-code".into()),
        }
    }

    #[tokio::test]
    async fn revoked_while_waiting_for_refresh_lock_never_exchanges_credentials() {
        let provider = Provider::new(false);
        let entry = Arc::new(Entry::new(
            "ticket".into(),
            "csrf".into(),
            tokens(1),
            Duration::from_secs(60),
        ));
        let guard = entry.tokens.lock().await;
        let mut waiting = std::pin::pin!(resolve_session(&provider, entry.clone()));
        assert!(futures_util::poll!(&mut waiting).is_pending());
        entry.active.store(false, Ordering::Release);
        drop(guard);
        assert!(matches!(waiting.await, Err(SessionError::Unauthorized)));
        assert_eq!(provider.refreshes.load(Ordering::SeqCst), 0);
    }

    async fn login_and_verify(
        service: &BrowserSessionService<Provider>,
    ) -> (CompletedLogin, AuthorizedSession) {
        let started = service.begin(options(), None).unwrap();
        let completed = service
            .complete(&started.id, callback(), None)
            .await
            .unwrap();
        assert_eq!(completed.return_to.as_str(), "/admin/#files");
        assert!(matches!(
            service.complete(&started.id, callback(), None).await,
            Err(LoginFailure::TransactionNotFound)
        ));
        assert_eq!(service.provider.exchanges.load(Ordering::SeqCst), 1);
        let authorized = service.authorize(&completed.id).await.unwrap();
        assert_eq!(
            service.verify_ticket(&authorized.ticket).await.unwrap(),
            authorized.principal
        );
        (completed, authorized)
    }

    fn assert_logout_denials(
        service: &BrowserSessionService<Provider>,
        completed: &CompletedLogin,
        authorized: &AuthorizedSession,
    ) {
        assert_eq!(
            service.logout(Some(&completed.id), None, None),
            Err(LogoutFailure::MissingCsrf)
        );
        assert_eq!(
            service.logout(Some(&completed.id), None, Some("incorrect")),
            Err(LogoutFailure::SessionChanged)
        );
        assert!(authorized.lease.is_active());
    }

    async fn assert_logout_revokes(
        service: &BrowserSessionService<Provider>,
        completed: &CompletedLogin,
        authorized: AuthorizedSession,
    ) {
        service
            .logout(Some(&completed.id), None, Some(&authorized.csrf))
            .unwrap();
        assert!(!authorized.lease.is_active());
        assert!(matches!(
            service.authorize(&completed.id).await,
            Err(SessionError::Unauthorized)
        ));
        assert!(matches!(
            service.verify_ticket(&authorized.ticket).await,
            Err(SessionError::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn login_replay_and_logout_preserve_private_ticket_and_csrf_boundary() {
        let service = service(Provider::new(false));
        let (completed, authorized) = login_and_verify(&service).await;
        assert_logout_denials(&service, &completed, &authorized);
        assert_logout_revokes(&service, &completed, authorized).await;
    }

    fn denied_callback_case() -> (CallbackInput, LoginFailure) {
        use crate::application::browser_login::AuthorizationDenial;
        let denied = CallbackInput {
            outcome: AuthorizationOutcome::Denied(AuthorizationDenial::AccessDenied),
            ..callback()
        };
        (
            denied,
            LoginFailure::ProviderDenied(AuthorizationDenial::AccessDenied),
        )
    }

    fn invalid_callback_cases() -> [(CallbackInput, LoginFailure); 3] {
        let wrong_state = CallbackInput {
            state: "forged".into(),
            ..callback()
        };
        let wrong_issuer = CallbackInput {
            issuer: Some("https://other.example".into()),
            ..callback()
        };
        [
            (wrong_state, LoginFailure::InvalidTransaction),
            (wrong_issuer, LoginFailure::InvalidTransaction),
            denied_callback_case(),
        ]
    }

    #[tokio::test]
    async fn state_issuer_and_provider_denial_consume_transaction_without_exchange() {
        let service = service(Provider::new(false));
        for (invalid, expected) in invalid_callback_cases() {
            let started = service.begin(options(), None).unwrap();
            assert!(matches!(
                service.complete(&started.id, invalid, None).await,
                Err(error) if error == expected
            ));
            assert!(matches!(
                service.complete(&started.id, callback(), None).await,
                Err(LoginFailure::TransactionNotFound)
            ));
        }
        assert_eq!(service.provider.exchanges.load(Ordering::SeqCst), 0);
    }

    async fn cancel_during_exchange(service: &BrowserSessionService<Provider>, id: &str) {
        service.provider.exchange_started.notified().await;
        assert!(matches!(
            service.complete(id, callback(), None).await,
            Err(LoginFailure::TransactionConsumed)
        ));
        service.logout(None, Some(id), None).unwrap();
        service.provider.exchange_resume.notify_one();
    }

    #[tokio::test]
    async fn concurrent_callback_and_logout_cannot_resurrect_consumed_transaction() {
        let mut provider = Provider::new(false);
        provider.block_exchange = true;
        let service = service(provider);
        let started = service.begin(options(), None).unwrap();
        let exchange = service.complete(&started.id, callback(), None);
        let concurrent = cancel_during_exchange(&service, &started.id);
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(exchange, concurrent)
        })
        .await
        .expect("isolated callback exchange must finish");
        assert!(matches!(result, Err(LoginFailure::ExpiredDuringExchange)));
        assert_eq!(service.provider.exchanges.load(Ordering::SeqCst), 1);
        let store = service.store.lock().unwrap();
        assert!(store.pending.is_empty() && store.browser.is_empty() && store.internal.is_empty());
    }

    #[tokio::test]
    async fn replacement_and_pending_capacity_are_bounded() {
        let service = service(Provider::new(false));
        let first = service.begin(options(), None).unwrap();
        let next = service.begin(options(), Some(&first.id)).unwrap();
        assert!(matches!(
            service.complete(&first.id, callback(), None).await,
            Err(LoginFailure::TransactionNotFound)
        ));
        for _ in 1..MAX_PENDING {
            service.begin(options(), None).unwrap();
        }
        assert!(matches!(
            service.begin(options(), None),
            Err(LoginFailure::Capacity)
        ));
        assert!(service.begin(options(), Some(&next.id)).is_ok());
    }
}
