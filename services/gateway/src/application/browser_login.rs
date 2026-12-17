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
    fn id_token_reason(self) -> Option<&'static str> {
        match self {
            Self::IdTokenMissing => Some("id_token_missing"),
            Self::IdTokenAlgorithm => Some("id_token_algorithm"),
            Self::IdTokenAudience => Some("id_token_audience"),
            Self::IdTokenAuthorizedParty => Some("id_token_authorized_party"),
            Self::IdTokenProjectBinding => Some("id_token_project_binding"),
            Self::IdTokenIssuer => Some("id_token_issuer"),
            Self::IdTokenNonce => Some("id_token_nonce"),
            Self::IdTokenExpired => Some("id_token_expired"),
            Self::IdTokenSignature => Some("id_token_signature"),
            Self::IdTokenClaims => Some("id_token_claims"),
            Self::IdTokenAccessHashMissing => Some("id_token_access_hash_missing"),
            Self::IdTokenAccessHash => Some("id_token_access_hash"),
            _ => None,
        }
    }

    pub fn reason(self) -> &'static str {
        if let Some(reason) = self.id_token_reason() {
            return reason;
        }
        match self {
            Self::TransactionExpired => "transaction_expired",
            Self::InvalidState => "transaction_state",
            Self::InvalidCode => "invalid_authorization_code",
            Self::ProviderUnavailable => "provider_unavailable",
            Self::CodeExchange => "code_exchange",
            Self::MissingGrant => "missing_grant",
            Self::AccessTokenType => "access_token_type",
            Self::AccessTokenInvalid => "access_token_invalid",
            Self::AccessTokenClaims => "access_token_claims",
            Self::AccessTokenAudience => "access_token_audience",
            Self::AccessTokenIdentity => "access_token_identity",
            Self::TokenVerification => "token_verification",
            _ => unreachable!("ID-token failures were handled above"),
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

    const EXCHANGE_REASON_CASES: [(ExchangeFailure, &str); 24] = [
        (ExchangeFailure::TransactionExpired, "transaction_expired"),
        (ExchangeFailure::InvalidState, "transaction_state"),
        (ExchangeFailure::InvalidCode, "invalid_authorization_code"),
        (ExchangeFailure::ProviderUnavailable, "provider_unavailable"),
        (ExchangeFailure::CodeExchange, "code_exchange"),
        (ExchangeFailure::MissingGrant, "missing_grant"),
        (ExchangeFailure::IdTokenMissing, "id_token_missing"),
        (ExchangeFailure::IdTokenAlgorithm, "id_token_algorithm"),
        (ExchangeFailure::IdTokenAudience, "id_token_audience"),
        (
            ExchangeFailure::IdTokenAuthorizedParty,
            "id_token_authorized_party",
        ),
        (
            ExchangeFailure::IdTokenProjectBinding,
            "id_token_project_binding",
        ),
        (ExchangeFailure::IdTokenIssuer, "id_token_issuer"),
        (ExchangeFailure::IdTokenNonce, "id_token_nonce"),
        (ExchangeFailure::IdTokenExpired, "id_token_expired"),
        (ExchangeFailure::IdTokenSignature, "id_token_signature"),
        (ExchangeFailure::IdTokenClaims, "id_token_claims"),
        (
            ExchangeFailure::IdTokenAccessHashMissing,
            "id_token_access_hash_missing",
        ),
        (ExchangeFailure::IdTokenAccessHash, "id_token_access_hash"),
        (ExchangeFailure::AccessTokenType, "access_token_type"),
        (ExchangeFailure::AccessTokenInvalid, "access_token_invalid"),
        (ExchangeFailure::AccessTokenClaims, "access_token_claims"),
        (
            ExchangeFailure::AccessTokenAudience,
            "access_token_audience",
        ),
        (
            ExchangeFailure::AccessTokenIdentity,
            "access_token_identity",
        ),
        (ExchangeFailure::TokenVerification, "token_verification"),
    ];

    #[test]
    fn all_exchange_failure_codes_keep_their_public_contract() {
        for (error, expected) in EXCHANGE_REASON_CASES {
            assert_eq!(error.reason(), expected);
        }
    }
}
