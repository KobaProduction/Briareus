//! Gateway-owned browser transactions and sessions. Provider tokens are never
//! returned to JavaScript or forwarded to Control Panel. The private API
//! receives a separate opaque handle resolved by the authenticated identity RPC.

use axum::{
    Json,
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use briareus_gateway_rust::oidc_client::{
    GatewayOidcClient, PendingLogin, RefreshFailure, UserTokens,
};
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use openidconnect::CsrfToken;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

pub const LOGIN: &str = "/api/identity/login";
pub const CALLBACK: &str = "/admin/";
pub const SESSION: &str = "/api/identity/session";
pub const LOGOUT: &str = "/api/identity/logout";
pub const TICKET_PREFIX: &str = "briareus-session.";
const CSRF_HEADER: &str = "x-briareus-csrf";
const TRANSACTION_TTL: Duration = Duration::from_secs(600);
const SESSION_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_PENDING: usize = 256;
const MAX_SESSIONS: usize = 256;

struct Pending {
    transaction: Option<PendingLogin>,
    return_to: String,
    deadline: Instant,
}
struct TokenState {
    tokens: UserTokens,
    retry_after: Instant,
}
struct Entry {
    ticket: String,
    csrf: String,
    active: Arc<AtomicBool>,
    deadline: Instant,
    tokens: tokio::sync::Mutex<TokenState>,
}
#[derive(Default)]
struct Store {
    pending: HashMap<String, Pending>,
    browser: HashMap<String, Arc<Entry>>,
    internal: HashMap<String, Arc<Entry>>,
}

impl Store {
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
}

#[derive(Clone)]
pub struct BrowserSessions {
    client: GatewayOidcClient,
    origin: String,
    host: String,
    issuer: String,
    secure: bool,
    store: Arc<Mutex<Store>>,
}

#[derive(Clone)]
pub struct SessionLease {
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

pub struct AuthorizedSession {
    pub ticket: String,
    pub principal: VerifiedPrincipal,
    pub lease: SessionLease,
    csrf: String,
    locale: Option<String>,
}

impl AuthorizedSession {
    pub fn matches_csrf(&self, value: &str) -> bool {
        matches_csrf(&self.csrf, value)
    }
}

fn matches_csrf(expected: &str, value: &str) -> bool {
    valid_id(value) && bool::from(expected.as_bytes().ct_eq(value.as_bytes()))
}

pub fn is_gateway_cookie(name: &str) -> bool {
    matches!(
        name,
        "__Host-briareus-session"
            | "__Host-briareus-login"
            | "briareus-local-session"
            | "briareus-local-login"
    )
}

pub fn session_failure(status: StatusCode) -> Response {
    if status == StatusCode::CONFLICT {
        let mut response =
            no_store((status, Json(json!({"error":{"code":"session_changed"}}))).into_response());
        response
            .headers_mut()
            .insert("x-briareus-session-changed", HeaderValue::from_static("1"));
        response
    } else {
        failure(status)
    }
}

fn random_id() -> String {
    CsrfToken::new_random_len(32).secret().to_owned()
}

fn valid_id(id: &str) -> bool {
    id.len() == 43
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn cookie(headers: &HeaderMap, name: &str) -> Result<Option<String>, StatusCode> {
    let mut found = None;
    for raw in headers.get_all(header::COOKIE) {
        let raw = raw.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
        for part in raw.split(';') {
            if let Some((key, value)) = part.trim().split_once('=')
                && key == name
            {
                if found.is_some() || !valid_id(value) {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                found = Some(value.to_owned());
            }
        }
    }
    Ok(found)
}

fn one_header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn params(query: Option<&str>) -> Result<HashMap<String, String>, StatusCode> {
    let query = query.unwrap_or("");
    if query.len() > 8192 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut result = HashMap::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        if result
            .insert(key.into_owned(), value.into_owned())
            .is_some()
        {
            return Err(StatusCode::BAD_REQUEST);
        }
    }
    Ok(result)
}

fn return_path(raw: Option<&String>) -> String {
    let Some(value) = raw else {
        return "/admin/".into();
    };
    // Control Panel navigation is a hash router under one fixed entrypoint.
    if value.len() > 2048
        || !value.is_ascii()
        || value.bytes().any(|b| b.is_ascii_control() || b == b'\\')
        || !(value == "/admin/" || value.starts_with("/admin/#"))
    {
        return "/admin/".into();
    }
    value.clone()
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

fn redirect(location: &str) -> Response {
    let Ok(value) = HeaderValue::from_str(location) else {
        return no_store(StatusCode::BAD_REQUEST.into_response());
    };
    let mut response = StatusCode::SEE_OTHER.into_response();
    response.headers_mut().insert(header::LOCATION, value);
    no_store(response)
}

fn failure(status: StatusCode) -> Response {
    let code = match status {
        StatusCode::FORBIDDEN => "access_denied",
        StatusCode::SERVICE_UNAVAILABLE => "authentication_unavailable",
        _ => "login_required",
    };
    no_store((status, Json(json!({"error":{"code":code}}))).into_response())
}

impl BrowserSessions {
    pub fn new(client: GatewayOidcClient, origin: String, host: String, issuer: String) -> Self {
        Self {
            client,
            secure: origin.starts_with("https://"),
            origin,
            host,
            issuer,
            store: Arc::new(Mutex::new(Store::default())),
        }
    }

    fn session_cookie(&self) -> &'static str {
        if self.secure {
            "__Host-briareus-session"
        } else {
            "briareus-local-session"
        }
    }
    fn pending_cookie(&self) -> &'static str {
        if self.secure {
            "__Host-briareus-login"
        } else {
            "briareus-local-login"
        }
    }
    fn set_cookie(&self, response: &mut Response, name: &str, value: &str, age: u64) {
        let secure = if self.secure { "; Secure" } else { "" };
        let cookie =
            format!("{name}={value}; Path=/; Max-Age={age}; HttpOnly; SameSite=Lax{secure}");
        response.headers_mut().append(
            header::SET_COOKIE,
            HeaderValue::from_str(&cookie).expect("fixed cookie format"),
        );
    }
    fn admission(&self, headers: &HeaderMap, unsafe_method: bool) -> Result<(), StatusCode> {
        if one_header(headers, header::HOST) != Some(&self.host) {
            return Err(StatusCode::MISDIRECTED_REQUEST);
        }
        let origin = one_header(headers, header::ORIGIN);
        if headers.contains_key(header::ORIGIN) && origin != Some(&self.origin) {
            return Err(StatusCode::FORBIDDEN);
        }
        if unsafe_method && origin != Some(&self.origin) {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(())
    }

    pub fn is_route(uri: &Uri) -> bool {
        matches!(uri.path(), LOGIN | SESSION | LOGOUT)
            || (uri.path() == CALLBACK
                && uri.query().is_some_and(|query| {
                    url::form_urlencoded::parse(query.as_bytes())
                        .any(|(key, _)| matches!(key.as_ref(), "code" | "state" | "error"))
                }))
    }

    pub async fn route(&self, request: Request<Body>) -> Response {
        let (parts, _) = request.into_parts();
        let method = &parts.method;
        let path = parts.uri.path();
        if let Err(status) = self.admission(&parts.headers, method == Method::POST) {
            return failure(status);
        }
        match (method, path) {
            (&Method::GET, LOGIN) => self.login(&parts.headers, parts.uri.query()),
            (&Method::GET, CALLBACK) => self.callback(&parts.headers, parts.uri.query()).await,
            (&Method::GET, SESSION) => match self.authorize(&parts.headers, false).await {
                Ok(Some(session)) => no_store(
                    Json(json!({
                        "authenticated": true,
                        "subject": session.principal.subject,
                        "display_name": session.principal.display_name,
                        "locale": session.locale,
                        "expires_at": session.principal.expires_at,
                        "csrf_token": session.csrf
                    }))
                    .into_response(),
                ),
                Ok(None) => failure(StatusCode::UNAUTHORIZED),
                Err(status) => failure(status),
            },
            (&Method::POST, LOGOUT) => self.logout(&parts.headers),
            _ => no_store(StatusCode::METHOD_NOT_ALLOWED.into_response()),
        }
    }

    fn login(&self, headers: &HeaderMap, query: Option<&str>) -> Response {
        let Ok(params) = params(query) else {
            return failure(StatusCode::BAD_REQUEST);
        };
        let locale = params.get("locale").map(String::as_str).unwrap_or("en");
        let select = params.get("select_account").is_some_and(|v| v == "1");
        let (url, transaction) = self.client.begin_for(locale, select);
        let id = random_id();
        let mut store = self.store.lock().expect("session store lock");
        store.prune();
        if let Ok(Some(previous)) = cookie(headers, self.pending_cookie()) {
            store.pending.remove(&previous);
        }
        if store.pending.len() >= MAX_PENDING {
            return self.callback_error("providerUnavailable", "capacity");
        }
        store.pending.insert(
            id.clone(),
            Pending {
                transaction: Some(transaction),
                return_to: return_path(params.get("return_to")),
                deadline: Instant::now() + TRANSACTION_TTL,
            },
        );
        let mut response = redirect(url.as_str());
        self.set_cookie(
            &mut response,
            self.pending_cookie(),
            &id,
            TRANSACTION_TTL.as_secs(),
        );
        response
    }

    fn callback_error(&self, code: &'static str, reason: &'static str) -> Response {
        // Only fixed categories: never log a query, cookie, code, claim,
        // credential, subject or raw provider response.
        eprintln!("browser_login_rejected reason={reason}");
        let mut response = redirect(&format!("/admin/?identity_error={code}"));
        self.set_cookie(&mut response, self.pending_cookie(), "", 0);
        response
    }

    async fn callback(&self, headers: &HeaderMap, query: Option<&str>) -> Response {
        let (Ok(Some(id)), Ok(params)) = (cookie(headers, self.pending_cookie()), params(query))
        else {
            return self.callback_error("callback", "missing_or_invalid_transaction_cookie");
        };
        let state = params.get("state").map(String::as_str).unwrap_or("");
        let transaction = {
            let mut store = self.store.lock().expect("session store lock");
            store.prune();
            let Some(pending) = store.pending.get_mut(&id) else {
                return self.callback_error("callback", "transaction_not_found");
            };
            let Some(transaction) = pending.transaction.take() else {
                return self.callback_error("callback", "transaction_already_consumed");
            };
            transaction
        };
        if transaction.check_state(state).is_err()
            || params
                .get("iss")
                .is_some_and(|issuer| issuer != &self.issuer)
        {
            self.store
                .lock()
                .expect("session store lock")
                .pending
                .remove(&id);
            return self.callback_error("callback", "transaction_state_or_issuer");
        }
        if let Some(error) = params.get("error") {
            self.store
                .lock()
                .expect("session store lock")
                .pending
                .remove(&id);
            let code = match error.as_str() {
                "access_denied" => "accessDenied",
                "login_required" => "loginRequired",
                "interaction_required" | "consent_required" | "account_selection_required" => {
                    "interactionRequired"
                }
                "server_error" | "temporarily_unavailable" => "providerUnavailable",
                _ => "callback",
            };
            return self.callback_error(code, "provider_authorization_denied");
        }
        let code = params.get("code").map(String::as_str).unwrap_or("");
        let result = self.client.complete(transaction, state, code).await;
        let mut store = self.store.lock().expect("session store lock");
        store.prune();
        let Some(pending) = store.pending.remove(&id) else {
            return self.callback_error("callback", "transaction_expired_during_exchange");
        };
        let tokens = match result {
            Ok(tokens) => tokens,
            Err(error) => {
                let (code, reason) = match error.to_string().as_str() {
                    "missing_grant" => ("accessDenied", "missing_grant"),
                    "provider_unavailable" | "introspection_failed" | "OIDC discovery failed" => {
                        ("providerUnavailable", "provider_unavailable")
                    }
                    "id_token_audience" => ("verificationFailed", "id_token_audience"),
                    "id_token_authorized_party" => {
                        ("verificationFailed", "id_token_authorized_party")
                    }
                    "id_token_project_binding" => {
                        ("verificationFailed", "id_token_project_binding")
                    }
                    "id_token_issuer" => ("verificationFailed", "id_token_issuer"),
                    "id_token_nonce" => ("verificationFailed", "id_token_nonce"),
                    "id_token_expired" => ("verificationFailed", "id_token_expired"),
                    "id_token_signature" => ("verificationFailed", "id_token_signature"),
                    "id_token_claims" => ("verificationFailed", "id_token_claims"),
                    "id_token_access_hash_missing" | "OIDC access token hash mismatch" => {
                        ("verificationFailed", "id_token_access_hash")
                    }
                    "OIDC code exchange failed" => ("verificationFailed", "code_exchange"),
                    "invalid_claims" => ("verificationFailed", "access_token_claims"),
                    "invalid_audience" => ("verificationFailed", "access_token_audience"),
                    "OIDC access token does not match the authenticated user/client" => {
                        ("verificationFailed", "access_token_identity")
                    }
                    _ => ("verificationFailed", "token_verification"),
                };
                return self.callback_error(code, reason);
            }
        };
        if let Ok(Some(old)) = cookie(headers, self.session_cookie()) {
            store.remove(&old);
        }
        if store.browser.len() >= MAX_SESSIONS {
            return self.callback_error("providerUnavailable", "capacity");
        }
        let id = random_id();
        let ticket = format!("{TICKET_PREFIX}{}", random_id());
        let entry = Arc::new(Entry {
            ticket: ticket.clone(),
            csrf: random_id(),
            active: Arc::new(AtomicBool::new(true)),
            deadline: Instant::now() + SESSION_TTL,
            tokens: tokio::sync::Mutex::new(TokenState {
                tokens,
                retry_after: Instant::now(),
            }),
        });
        store.browser.insert(id.clone(), entry.clone());
        store.internal.insert(ticket, entry);
        let mut response = redirect(&pending.return_to);
        self.set_cookie(&mut response, self.pending_cookie(), "", 0);
        self.set_cookie(
            &mut response,
            self.session_cookie(),
            &id,
            SESSION_TTL.as_secs(),
        );
        response
    }

    fn logout(&self, headers: &HeaderMap) -> Response {
        let mut store = self.store.lock().expect("session store lock");
        store.prune();
        let id = match cookie(headers, self.session_cookie()) {
            Ok(id) => id,
            Err(status) => return failure(status),
        };
        if let Some(id) = id {
            if let Some(entry) = store.browser.get(&id) {
                let Some(csrf) = one_header(headers, header::HeaderName::from_static(CSRF_HEADER))
                else {
                    return failure(StatusCode::FORBIDDEN);
                };
                if !matches_csrf(&entry.csrf, csrf) {
                    return session_failure(StatusCode::CONFLICT);
                }
            }
            store.remove(&id);
        }
        if let Ok(Some(id)) = cookie(headers, self.pending_cookie()) {
            store.pending.remove(&id);
        }
        let mut response = no_store(StatusCode::NO_CONTENT.into_response());
        self.set_cookie(&mut response, self.session_cookie(), "", 0);
        self.set_cookie(&mut response, self.pending_cookie(), "", 0);
        response
    }

    async fn resolve(&self, entry: Arc<Entry>) -> Result<AuthorizedSession, StatusCode> {
        if !entry.active.load(Ordering::Acquire) || entry.deadline <= Instant::now() {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let mut guard = entry.tokens.lock().await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
            .as_secs();
        if guard.tokens.principal().expires_at <= now.saturating_add(45)
            && guard.tokens.can_refresh()
            && Instant::now() >= guard.retry_after
        {
            match self.client.refresh(&guard.tokens).await {
                Ok(tokens) => guard.tokens = tokens,
                Err(RefreshFailure::Denied) => {
                    entry.active.store(false, Ordering::Release);
                    return Err(StatusCode::UNAUTHORIZED);
                }
                Err(RefreshFailure::Unavailable) => {
                    guard.retry_after = Instant::now() + Duration::from_secs(5);
                    if guard.tokens.principal().expires_at <= now {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                }
            }
        }
        let principal =
            self.client
                .verify_current(&guard.tokens)
                .await
                .map_err(|error| match error.reason {
                    "provider_unavailable" | "introspection_failed" => {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                    "expired"
                        if guard.tokens.can_refresh() && Instant::now() < guard.retry_after =>
                    {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                    "missing_grant" => {
                        entry.active.store(false, Ordering::Release);
                        StatusCode::FORBIDDEN
                    }
                    _ => {
                        entry.active.store(false, Ordering::Release);
                        StatusCode::UNAUTHORIZED
                    }
                })?;
        if !entry.active.load(Ordering::Acquire) || entry.deadline <= Instant::now() {
            return Err(StatusCode::UNAUTHORIZED);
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

    pub async fn authorize(
        &self,
        headers: &HeaderMap,
        unsafe_method: bool,
    ) -> Result<Option<AuthorizedSession>, StatusCode> {
        let Some(id) = cookie(headers, self.session_cookie())? else {
            return Ok(None);
        };
        self.admission(headers, unsafe_method)?;
        if headers.contains_key(header::AUTHORIZATION) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let entry = {
            let mut store = self.store.lock().expect("session store lock");
            store.prune();
            store
                .browser
                .get(&id)
                .cloned()
                .ok_or(StatusCode::UNAUTHORIZED)?
        };
        self.resolve(entry).await.map(Some)
    }

    pub async fn verify_ticket(&self, ticket: &str) -> Result<VerifiedPrincipal, StatusCode> {
        if !ticket.strip_prefix(TICKET_PREFIX).is_some_and(valid_id) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let entry = {
            let mut store = self.store.lock().expect("session store lock");
            store.prune();
            store
                .internal
                .get(ticket)
                .cloned()
                .ok_or(StatusCode::UNAUTHORIZED)?
        };
        self.resolve(entry).await.map(|session| session.principal)
    }

    pub async fn prepare_api(&self, request: &mut Request<Body>) -> Result<(), StatusCode> {
        let method = request.method();
        let unsafe_method = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
        let headers = request.headers_mut();
        if headers.get_all(header::AUTHORIZATION).iter().any(|v| {
            v.to_str().ok().is_some_and(|v| {
                v.split_whitespace()
                    .nth(1)
                    .is_some_and(|token| token.starts_with(TICKET_PREFIX))
            })
        }) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let lease = if let Some(session) = self.authorize(headers, unsafe_method).await? {
            let csrf = one_header(headers, header::HeaderName::from_static(CSRF_HEADER));
            if unsafe_method && csrf.is_none() {
                return Err(StatusCode::FORBIDDEN);
            }
            if !csrf.is_some_and(|value| session.matches_csrf(value)) {
                return Err(StatusCode::CONFLICT);
            }
            headers.insert(
                header::AUTHORIZATION,
                HeaderValue::from_str(&format!("Bearer {}", session.ticket))
                    .expect("opaque ticket"),
            );
            Some(session.lease)
        } else {
            None
        };
        self.strip_gateway_cookies(headers);
        headers.remove(CSRF_HEADER);
        if let Some(lease) = lease {
            request.extensions_mut().insert(lease);
        }
        Ok(())
    }

    pub fn strip_gateway_cookies(&self, headers: &mut HeaderMap) {
        let retained = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .map(str::trim)
            .filter(|part| {
                part.split_once('=')
                    .is_some_and(|(key, _)| !is_gateway_cookie(key))
            })
            .collect::<Vec<_>>()
            .join("; ");
        headers.remove(header::COOKIE);
        if !retained.is_empty()
            && let Ok(value) = HeaderValue::from_str(&retained)
        {
            headers.insert(header::COOKIE, value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_same_origin_admin_fragment_can_be_return_target() {
        for value in [
            "//evil.example",
            "/admin/../../evil",
            "/admin/?code=foo",
            "/admin/#bad\nheader",
        ] {
            assert_eq!(return_path(Some(&value.into())), "/admin/");
        }
        assert_eq!(return_path(Some(&"/admin/#files".into())), "/admin/#files");
    }
    #[test]
    fn registered_admin_callback_does_not_consume_ordinary_panel_navigation() {
        for path in [
            "/admin/",
            "/admin/?identity_error=callback",
            "/admin/?locale=ru",
        ] {
            assert!(!BrowserSessions::is_route(&path.parse().unwrap()));
        }
        for path in [
            "/admin/?code=fixture&state=state",
            "/admin/?error=access_denied&state=state",
            "/admin/?%63ode=fixture",
            "/admin/?state=x&state=y",
        ] {
            assert!(BrowserSessions::is_route(&path.parse().unwrap()));
        }
    }

    #[test]
    fn duplicate_callback_and_session_credentials_are_rejected() {
        assert!(params(Some("state=first&state=second")).is_err());
        let id = random_id();
        assert!(valid_id(&id));
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("session={id}; session={id}")).unwrap(),
        );
        assert!(cookie(&headers, "session").is_err());
    }
}
