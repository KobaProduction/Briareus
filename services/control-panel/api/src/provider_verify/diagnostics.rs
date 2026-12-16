//! Stable, bounded error classification. No upstream body or request URL in diagnostics.
use crate::accounts::AuthType;
use serde_json::Value;
use std::error::Error as StdError;
use thiserror::Error;

// Only fixed categories and observed numeric statuses leave the verifier.
// Provider bodies and reqwest error strings may contain sensitive material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("{kind}")]
pub struct VerifyError {
    pub kind: VerifyErrorKind,
    pub provider_status: Option<u16>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum VerifyErrorKind {
    #[error("The provider rejected the token; check its validity, expiry and revocation.")]
    TokenRejected,
    #[error("The provider reports that the token has expired. Issue a new token.")]
    TokenExpired,
    #[error("The provider reports that the token was revoked. Issue a new token.")]
    TokenRevoked,
    #[error("The provider rejected GitHub App authentication. Check the App ID and private key.")]
    AppRejected,
    #[error("Access denied by the provider. Check token permissions and provider policies.")]
    Forbidden,
    #[error(
        "The provider API endpoint was not found or is not accessible. Check the base URL and authorization."
    )]
    NotFound,
    #[error("The provider rate limit was reached. Try again later.")]
    RateLimited,
    #[error("The provider returned a server error.")]
    ServerError,
    #[error("The provider returned an unexpected HTTP status.")]
    HttpError,
    #[error(
        "The provider redirected the request. Redirects are blocked to protect credentials; check the base URL."
    )]
    Redirect,
    #[error("The provider request timed out.")]
    Timeout,
    #[error(
        "TLS verification or negotiation failed. Check the certificate, trust chain and hostname."
    )]
    Tls,
    #[error("Could not connect to the provider. Check its address, DNS and network availability.")]
    Connect,
    #[error("The provider connection failed while sending or receiving data.")]
    Transport,
    #[error("The configured CA certificate is invalid.")]
    InvalidCa,
    #[error("GitHub App ID must be numeric.")]
    InvalidAppId,
    #[error("Invalid GitHub App RSA private key. Use the PEM file, not the Client secret.")]
    InvalidPrivateKey,
    #[error("Could not initialize the provider HTTP client. Check the connection configuration.")]
    ClientConfiguration,
    #[error("The provider returned an invalid or unexpected response.")]
    InvalidResponse,
    #[error("The provider response exceeded the verification size limit.")]
    ResponseTooLarge,
}
impl VerifyErrorKind {
    pub fn code(self) -> &'static str {
        use VerifyErrorKind::*;
        match self {
            TokenRejected | TokenExpired | TokenRevoked | AppRejected | Forbidden => {
                self.account_code()
            }
            NotFound | RateLimited | ServerError | HttpError => self.http_code(),
            Redirect | Timeout | Tls | Connect | Transport => self.transport_code(),
            InvalidCa | InvalidAppId | InvalidPrivateKey | ClientConfiguration
            | InvalidResponse | ResponseTooLarge => self.configuration_code(),
        }
    }

    fn account_code(self) -> &'static str {
        match self {
            Self::TokenRejected => "provider_token_rejected",
            Self::TokenExpired => "provider_token_expired",
            Self::TokenRevoked => "provider_token_revoked",
            Self::AppRejected => "provider_app_rejected",
            Self::Forbidden => "provider_permission_denied",
            _ => unreachable!("only account states select account codes"),
        }
    }

    fn http_code(self) -> &'static str {
        match self {
            Self::NotFound => "provider_endpoint_not_found",
            Self::RateLimited => "provider_rate_limited",
            Self::ServerError => "provider_server_error",
            Self::HttpError => "provider_http_error",
            _ => unreachable!("only HTTP states select HTTP codes"),
        }
    }

    fn transport_code(self) -> &'static str {
        match self {
            Self::Redirect => "provider_redirect_blocked",
            Self::Timeout => "provider_timeout",
            Self::Tls => "provider_tls_error",
            Self::Connect => "provider_connect_error",
            Self::Transport => "provider_transport_error",
            _ => unreachable!("only transport states select transport codes"),
        }
    }

    fn configuration_code(self) -> &'static str {
        match self {
            Self::InvalidCa => "provider_invalid_ca",
            Self::InvalidAppId => "provider_invalid_app_id",
            Self::InvalidPrivateKey => "provider_invalid_private_key",
            Self::ClientConfiguration => "provider_client_configuration",
            Self::InvalidResponse => "provider_invalid_response",
            Self::ResponseTooLarge => "provider_response_too_large",
            _ => unreachable!("only configuration states select configuration codes"),
        }
    }
}

impl From<VerifyErrorKind> for VerifyError {
    fn from(kind: VerifyErrorKind) -> Self {
        Self {
            kind,
            provider_status: None,
        }
    }
}
pub(super) fn tls_error(error: &(dyn StdError + 'static), depth: usize) -> bool {
    if depth >= 16 {
        return false;
    }
    if error.downcast_ref::<rustls::Error>().is_some() {
        return true;
    }
    if let Some(io) = error.downcast_ref::<std::io::Error>()
        && let Some(inner) = io.get_ref()
        && tls_error(inner, depth + 1)
    {
        return true;
    }
    error
        .source()
        .is_some_and(|source| tls_error(source, depth + 1))
}
pub(super) fn transport_error(error: reqwest::Error) -> VerifyError {
    if error.is_timeout() {
        return VerifyErrorKind::Timeout.into();
    }
    if tls_error(&error, 0) {
        return VerifyErrorKind::Tls.into();
    }
    if error.is_connect() {
        return VerifyErrorKind::Connect.into();
    }
    if error.is_builder() {
        return VerifyErrorKind::ClientConfiguration.into();
    }
    VerifyErrorKind::Transport.into()
}

fn normalized_field(body: &Value, key: &str) -> String {
    body[key]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn expired_description(reason: &str) -> bool {
    matches!(
        reason,
        "the access token expired"
            | "the access token has expired"
            | "access token expired"
            | "token is expired"
            | "token has expired"
            | "token is expired. you can either do re-authorization or token refresh"
    )
}

fn revoked_description(reason: &str) -> bool {
    matches!(
        reason,
        "the access token was revoked"
            | "the access token has been revoked"
            | "access token revoked"
            | "token is revoked"
            | "token has been revoked"
            | "token was revoked. you can either do re-authorization or token refresh"
    )
}

fn token_description(reason: &str) -> Option<VerifyErrorKind> {
    let reason = reason.trim_end_matches('.');
    if expired_description(reason) {
        return Some(VerifyErrorKind::TokenExpired);
    }
    if revoked_description(reason) {
        return Some(VerifyErrorKind::TokenRevoked);
    }
    None
}

fn token_rejection(body: Option<&Value>) -> VerifyErrorKind {
    // A generic HTTP 401 or invalid_token alone proves neither expiry nor revocation.
    let Some(body) = body else {
        return VerifyErrorKind::TokenRejected;
    };
    match normalized_field(body, "error").as_str() {
        "expired_token" | "token_expired" => return VerifyErrorKind::TokenExpired,
        "revoked_token" | "token_revoked" => return VerifyErrorKind::TokenRevoked,
        _ => {}
    }
    for key in ["error_description", "message"] {
        if let Some(kind) = token_description(&normalized_field(body, key)) {
            return kind;
        }
    }
    VerifyErrorKind::TokenRejected
}

pub(super) fn status_error(
    status: reqwest::StatusCode,
    auth: AuthType,
    body: Option<&Value>,
    rate_limited: bool,
) -> VerifyError {
    let kind = match status.as_u16() {
        300..=399 => VerifyErrorKind::Redirect,
        401 if auth == AuthType::GithubApp => VerifyErrorKind::AppRejected,
        401 => token_rejection(body),
        403 if rate_limited => VerifyErrorKind::RateLimited,
        403 => VerifyErrorKind::Forbidden,
        404 => VerifyErrorKind::NotFound,
        429 => VerifyErrorKind::RateLimited,
        500..=599 => VerifyErrorKind::ServerError,
        _ => VerifyErrorKind::HttpError,
    };
    VerifyError {
        kind,
        provider_status: Some(status.as_u16()),
    }
}
