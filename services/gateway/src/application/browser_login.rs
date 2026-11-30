//! Browser authorization contracts, independent of HTTP and provider SDKs.

use std::{fmt, future::Future};
use url::Url;

use super::browser_session::SessionTokenProvider;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LoginLocale {
    English,
    Russian,
}

impl LoginLocale {
    pub(crate) fn from_requested(value: Option<&str>) -> Self {
        match value {
            Some("ru") => Self::Russian,
            _ => Self::English,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::Russian => "ru",
        }
    }
}

/// Validated same-origin return target for the Control Panel hash router.
pub(crate) struct ReturnTarget(String);

impl ReturnTarget {
    pub(crate) fn from_requested(value: Option<&str>) -> Self {
        Self(
            value
                .filter(|value| {
                    value.len() <= 2048
                        && value.is_ascii()
                        && !value.bytes().any(|b| b.is_ascii_control() || b == b'\\')
                        && (*value == "/admin/" || value.starts_with("/admin/#"))
                })
                .unwrap_or("/admin/")
                .to_owned(),
        )
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

pub(crate) struct LoginOptions {
    pub(crate) locale: LoginLocale,
    pub(crate) select_account: bool,
    pub(crate) return_to: ReturnTarget,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AuthorizationDenial {
    AccessDenied,
    LoginRequired,
    InteractionRequired,
    ProviderUnavailable,
    Other,
}

impl AuthorizationDenial {
    pub(crate) fn from_provider_code(code: &str) -> Self {
        match code {
            "access_denied" => Self::AccessDenied,
            "login_required" => Self::LoginRequired,
            "interaction_required" | "consent_required" | "account_selection_required" => {
                Self::InteractionRequired
            }
            "server_error" | "temporarily_unavailable" => Self::ProviderUnavailable,
            _ => Self::Other,
        }
    }
}

pub(crate) enum AuthorizationOutcome {
    Code(String),
    Denied(AuthorizationDenial),
}

pub(crate) struct CallbackInput {
    pub(crate) state: String,
    pub(crate) issuer: Option<String>,
    pub(crate) outcome: AuthorizationOutcome,
}

/// A closed set of safe authorization-exchange errors. Never carries
/// provider response bodies, claims, codes, credentials or arbitrary strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExchangeFailure {
    TransactionExpired,
    InvalidState,
    InvalidCode,
    ProviderUnavailable,
    CodeExchange,
    MissingGrant,
    IdTokenMissing,
    IdTokenAlgorithm,
    IdTokenAudience,
    IdTokenAuthorizedParty,
    IdTokenProjectBinding,
    IdTokenIssuer,
    IdTokenNonce,
    IdTokenExpired,
    IdTokenSignature,
    IdTokenClaims,
    IdTokenAccessHashMissing,
    IdTokenAccessHash,
    AccessTokenType,
    AccessTokenInvalid,
    AccessTokenClaims,
    AccessTokenAudience,
    AccessTokenIdentity,
    TokenVerification,
}

impl ExchangeFailure {
    pub fn reason(self) -> &'static str {
        match self {
            Self::TransactionExpired => "transaction_expired",
            Self::InvalidState => "transaction_state",
            Self::InvalidCode => "invalid_authorization_code",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::CodeExchange => "code_exchange",
            Self::MissingGrant => "missing_grant",
            Self::IdTokenMissing => "id_token_missing",
            Self::IdTokenAlgorithm => "id_token_algorithm",
            Self::IdTokenAudience => "id_token_audience",
            Self::IdTokenAuthorizedParty => "id_token_authorized_party",
            Self::IdTokenProjectBinding => "id_token_project_binding",
            Self::IdTokenIssuer => "id_token_issuer",
            Self::IdTokenNonce => "id_token_nonce",
            Self::IdTokenExpired => "id_token_expired",
            Self::IdTokenSignature => "id_token_signature",
            Self::IdTokenClaims => "id_token_claims",
            Self::IdTokenAccessHashMissing => "id_token_access_hash_missing",
            Self::IdTokenAccessHash => "id_token_access_hash",
            Self::AccessTokenType => "access_token_type",
            Self::AccessTokenInvalid => "access_token_invalid",
            Self::AccessTokenClaims => "access_token_claims",
            Self::AccessTokenAudience => "access_token_audience",
            Self::AccessTokenIdentity => "access_token_identity",
            Self::TokenVerification => "token_verification",
        }
    }
}

impl fmt::Display for ExchangeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}
impl std::error::Error for ExchangeFailure {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LoginFailure {
    TransactionNotFound,
    TransactionConsumed,
    InvalidTransaction,
    ExpiredDuringExchange,
    Capacity,
    ProviderDenied(AuthorizationDenial),
    Exchange(ExchangeFailure),
}

pub(crate) trait BrowserLoginProvider: SessionTokenProvider {
    type Transaction: Send;

    fn begin_login(&self, options: &LoginOptions) -> (Url, Self::Transaction);
    fn check_state(
        &self,
        transaction: &Self::Transaction,
        state: &str,
    ) -> Result<(), ExchangeFailure>;
    fn complete_login(
        &self,
        transaction: Self::Transaction,
        state: &str,
        code: &str,
    ) -> impl Future<Output = Result<Self::Tokens, ExchangeFailure>> + Send;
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
            "/admin/#bad\\header",
        ] {
            assert_eq!(
                ReturnTarget::from_requested(Some(value)).as_str(),
                "/admin/"
            );
        }
        assert_eq!(
            ReturnTarget::from_requested(Some("/admin/#files")).as_str(),
            "/admin/#files"
        );
    }
}
