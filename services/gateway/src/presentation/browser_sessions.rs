//! Gateway-owned browser transactions and sessions. Provider tokens are never
//! returned to JavaScript or forwarded to Control Panel. The private API
//! receives a separate opaque handle resolved by the authenticated identity RPC.

use super::contracts::{ErrorReply, SessionView};
use crate::application::{
    browser_login::{
        AuthorizationDenial, AuthorizationOutcome, CallbackInput, ExchangeFailure, LoginFailure,
        LoginLocale, LoginOptions, ReturnTarget,
    },
    browser_session::{
        AuthorizedSession, BrowserSessionService, CompletedLogin, LogoutFailure, SESSION_TTL,
        SessionError, SessionLease, TICKET_PREFIX, TRANSACTION_TTL, valid_id,
    },
};
use crate::infrastructure::{oidc_client::GatewayOidcClient, telemetry::GatewayTelemetry};
use axum::{
    Json,
    body::Body,
    http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use briareus_oidc_verifier_rs::VerifiedPrincipal;
use std::collections::HashMap;

pub const LOGIN: &str = "/api/identity/login";
pub const CALLBACK: &str = "/admin/";
pub const SESSION: &str = "/api/identity/session";
pub const LOGOUT: &str = "/api/identity/logout";
const CSRF_HEADER: &str = "x-briareus-csrf";

pub struct BrowserSessions {
    sessions: BrowserSessionService<GatewayOidcClient>,
    origin: String,
    host: String,
    secure: bool,
    telemetry: GatewayTelemetry,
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

fn session_status(error: SessionError) -> StatusCode {
    match error {
        SessionError::Unauthorized => StatusCode::UNAUTHORIZED,
        SessionError::Forbidden => StatusCode::FORBIDDEN,
        SessionError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
    }
}

pub fn session_failure(status: StatusCode) -> Response {
    if status == StatusCode::CONFLICT {
        let mut response =
            no_store((status, Json(ErrorReply::new("session_changed"))).into_response());
        response
            .headers_mut()
            .insert("x-briareus-session-changed", HeaderValue::from_static("1"));
        response
    } else {
        failure(status)
    }
}

fn cookie_value<'a>(part: &'a str, name: &str) -> Option<&'a str> {
    let (key, value) = part.trim().split_once('=')?;
    (key == name).then_some(value)
}

fn cookie(headers: &HeaderMap, name: &str) -> Result<Option<String>, StatusCode> {
    let mut found = None;
    for raw in headers.get_all(header::COOKIE) {
        let raw = raw.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
        for part in raw.split(';') {
            let Some(value) = cookie_value(part, name) else {
                continue;
            };
            if found.is_some() || !valid_id(value) {
                return Err(StatusCode::UNAUTHORIZED);
            }
            found = Some(value.to_owned());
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

fn login_options(query: Option<&str>) -> Result<LoginOptions, StatusCode> {
    let params = params(query)?;
    Ok(LoginOptions {
        locale: LoginLocale::from_requested(params.get("locale").map(String::as_str)),
        select_account: params
            .get("select_account")
            .is_some_and(|value| value == "1"),
        return_to: ReturnTarget::from_requested(params.get("return_to").map(String::as_str)),
    })
}

fn callback_input(query: Option<&str>) -> Result<CallbackInput, StatusCode> {
    let mut params = params(query)?;
    let outcome = match params.remove("error") {
        Some(error) => {
            AuthorizationOutcome::Denied(AuthorizationDenial::from_provider_code(&error))
        }
        None => AuthorizationOutcome::Code(params.remove("code").unwrap_or_default()),
    };
    Ok(CallbackInput {
        state: params.remove("state").unwrap_or_default(),
        issuer: params.remove("iss"),
        outcome,
    })
}

enum CallbackFailure {
    InvalidRequest,
    Login(LoginFailure),
}

impl From<LoginFailure> for CallbackFailure {
    fn from(error: LoginFailure) -> Self {
        Self::Login(error)
    }
}

fn provider_denial_code(denial: AuthorizationDenial) -> &'static str {
    match denial {
        AuthorizationDenial::AccessDenied => "accessDenied",
        AuthorizationDenial::LoginRequired => "loginRequired",
        AuthorizationDenial::InteractionRequired => "interactionRequired",
        AuthorizationDenial::ProviderUnavailable => "providerUnavailable",
        AuthorizationDenial::Other => "callback",
    }
}

fn exchange_error_code(error: ExchangeFailure) -> &'static str {
    match error {
        ExchangeFailure::MissingGrant => "accessDenied",
        ExchangeFailure::ProviderUnavailable => "providerUnavailable",
        _ => "verificationFailed",
    }
}

fn login_failure_response(error: CallbackFailure) -> (&'static str, &'static str) {
    let CallbackFailure::Login(error) = error else {
        return ("callback", "missing_or_invalid_transaction_cookie");
    };
    match error {
        LoginFailure::TransactionNotFound => ("callback", "transaction_not_found"),
        LoginFailure::TransactionConsumed => ("callback", "transaction_already_consumed"),
        LoginFailure::InvalidTransaction => ("callback", "transaction_state_or_issuer"),
        LoginFailure::ExpiredDuringExchange => ("callback", "transaction_expired_during_exchange"),
        LoginFailure::Capacity => ("providerUnavailable", "capacity"),
        LoginFailure::ProviderDenied(denial) => (
            provider_denial_code(denial),
            "provider_authorization_denied",
        ),
        LoginFailure::Exchange(error) => (exchange_error_code(error), error.reason()),
    }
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
    no_store((status, Json(ErrorReply::new(code))).into_response())
}

impl BrowserSessions {
    pub(crate) fn new(
        sessions: BrowserSessionService<GatewayOidcClient>,
        origin: String,
        host: String,
        telemetry: GatewayTelemetry,
    ) -> Self {
        Self {
            sessions,
            secure: origin.starts_with("https://"),
            origin,
            host,
            telemetry,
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

    fn session_view(session: AuthorizedSession) -> Response {
        no_store(
            Json(SessionView {
                authenticated: true,
                subject: session.principal.subject,
                display_name: session.principal.display_name,
                locale: session.locale,
                expires_at: session.principal.expires_at,
                csrf_token: session.csrf,
            })
            .into_response(),
        )
    }

    async fn session_reply(&self, headers: &HeaderMap) -> Response {
        match self.authorize(headers, false).await {
            Ok(Some(session)) => Self::session_view(session),
            Ok(None) => failure(StatusCode::UNAUTHORIZED),
            Err(status) => failure(status),
        }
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
            (&Method::GET, SESSION) => self.session_reply(&parts.headers).await,
            (&Method::POST, LOGOUT) => self.logout(&parts.headers),
            _ => no_store(StatusCode::METHOD_NOT_ALLOWED.into_response()),
        }
    }

    fn login(&self, headers: &HeaderMap, query: Option<&str>) -> Response {
        let Ok(options) = login_options(query) else {
            return failure(StatusCode::BAD_REQUEST);
        };
        let previous = cookie(headers, self.pending_cookie()).ok().flatten();
        let started = match self.sessions.begin(options, previous.as_deref()) {
            Ok(started) => started,
            Err(error) => return self.callback_error(error.into()),
        };
        let mut response = redirect(started.authorization_url.as_str());
        self.set_cookie(
            &mut response,
            self.pending_cookie(),
            &started.id,
            TRANSACTION_TTL.as_secs(),
        );
        response
    }

    fn callback_error(&self, error: CallbackFailure) -> Response {
        let (code, reason) = login_failure_response(error);
        self.telemetry.record_oidc_failure(code, reason);
        let mut response = redirect(&format!("/admin/?identity_error={code}"));
        self.set_cookie(&mut response, self.pending_cookie(), "", 0);
        response
    }

    fn session_failure(&self, error: SessionError, reason: &'static str) -> StatusCode {
        if matches!(&error, SessionError::Unavailable) {
            self.telemetry
                .record_oidc_failure("providerUnavailable", reason);
        }
        session_status(error)
    }

    fn completed_response(&self, completed: CompletedLogin) -> Response {
        let mut response = redirect(completed.return_to.as_str());
        self.set_cookie(&mut response, self.pending_cookie(), "", 0);
        self.set_cookie(
            &mut response,
            self.session_cookie(),
            &completed.id,
            SESSION_TTL.as_secs(),
        );
        response
    }

    async fn callback(&self, headers: &HeaderMap, query: Option<&str>) -> Response {
        let (Ok(Some(id)), Ok(callback)) = (
            cookie(headers, self.pending_cookie()),
            callback_input(query),
        ) else {
            return self.callback_error(CallbackFailure::InvalidRequest);
        };
        let previous = cookie(headers, self.session_cookie()).ok().flatten();
        let completed = match self
            .sessions
            .complete(&id, callback, previous.as_deref())
            .await
        {
            Ok(completed) => completed,
            Err(error) => return self.callback_error(error.into()),
        };
        self.completed_response(completed)
    }

    fn logout(&self, headers: &HeaderMap) -> Response {
        let id = match cookie(headers, self.session_cookie()) {
            Ok(id) => id,
            Err(status) => return failure(status),
        };
        let pending = cookie(headers, self.pending_cookie()).ok().flatten();
        let csrf = one_header(headers, header::HeaderName::from_static(CSRF_HEADER));
        match self
            .sessions
            .logout(id.as_deref(), pending.as_deref(), csrf)
        {
            Ok(()) => {}
            Err(LogoutFailure::MissingCsrf) => return failure(StatusCode::FORBIDDEN),
            Err(LogoutFailure::SessionChanged) => return session_failure(StatusCode::CONFLICT),
        }
        let mut response = no_store(StatusCode::NO_CONTENT.into_response());
        self.set_cookie(&mut response, self.session_cookie(), "", 0);
        self.set_cookie(&mut response, self.pending_cookie(), "", 0);
        response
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
        self.sessions
            .authorize(&id)
            .await
            .map(Some)
            .map_err(|error| self.session_failure(error, "session_authorization"))
    }

    pub async fn verify_ticket(&self, ticket: &str) -> Result<VerifiedPrincipal, StatusCode> {
        self.sessions
            .verify_ticket(ticket)
            .await
            .map_err(|error| self.session_failure(error, "ticket_verification"))
    }

    fn has_private_ticket_bearer(headers: &HeaderMap) -> bool {
        headers.get_all(header::AUTHORIZATION).iter().any(|value| {
            value.to_str().ok().is_some_and(|value| {
                value
                    .split_whitespace()
                    .nth(1)
                    .is_some_and(|token| token.starts_with(TICKET_PREFIX))
            })
        })
    }

    async fn api_lease(
        &self,
        headers: &mut HeaderMap,
        unsafe_method: bool,
    ) -> Result<Option<SessionLease>, StatusCode> {
        let Some(session) = self.authorize(headers, unsafe_method).await? else {
            return Ok(None);
        };
        let csrf = one_header(headers, header::HeaderName::from_static(CSRF_HEADER));
        if unsafe_method && csrf.is_none() {
            return Err(StatusCode::FORBIDDEN);
        }
        if !csrf.is_some_and(|value| session.matches_csrf(value)) {
            return Err(StatusCode::CONFLICT);
        }
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", session.ticket)).expect("opaque ticket"),
        );
        Ok(Some(session.lease))
    }

    pub async fn prepare_api(&self, request: &mut Request<Body>) -> Result<(), StatusCode> {
        let method = request.method();
        let unsafe_method = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
        let headers = request.headers_mut();
        if Self::has_private_ticket_bearer(headers) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let lease = self.api_lease(headers, unsafe_method).await?;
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
        let id = "A".repeat(43);
        assert!(valid_id(&id));
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_str(&format!("session={id}; session={id}")).unwrap(),
        );
        assert!(cookie(&headers, "session").is_err());
    }
}
