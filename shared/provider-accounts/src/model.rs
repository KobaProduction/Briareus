use chrono::DateTime;
use fernet::Fernet;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderHand {
    Extension(crate::Registration),
    Coolify,
    Waylane,
    Github,
    Gitlab,
    Grafana,
    Signoz,
}
impl ProviderHand {
    pub const ALL: [Self; 6] = [
        Self::Coolify,
        Self::Waylane,
        Self::Github,
        Self::Gitlab,
        Self::Grafana,
        Self::Signoz,
    ];
    pub const fn provider(self) -> &'static str {
        match self {
            Self::Extension(d) => d.id,
            Self::Coolify => "coolify",
            Self::Waylane => "waylane",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Grafana => "grafana",
            Self::Signoz => "signoz",
        }
    }
    /// Closed schema names, never provided by an API caller or SQL input.
    pub const fn schema(self) -> &'static str {
        match self {
            Self::Extension(d) => d.schema,
            Self::Coolify => "coolify_hand",
            Self::Waylane => "waylane_hand",
            Self::Github => "github_hand",
            Self::Gitlab => "gitlab_hand",
            Self::Grafana => "grafana_hand",
            Self::Signoz => "signoz_hand",
        }
    }

    /// Fixed private Compose hostname. No caller-supplied origin, provider
    /// URL, or user account alias may redirect administrative credentials.
    pub const fn private_host(self) -> &'static str {
        match self {
            Self::Extension(d) => d.host,
            Self::Coolify => "coolify-mcp-hand",
            Self::Waylane => "waylane-mcp-hand",
            Self::Github => "github-mcp-hand",
            Self::Gitlab => "gitlab-mcp-hand",
            Self::Grafana => "grafana-mcp-hand",
            Self::Signoz => "signoz-mcp-hand",
        }
    }
    pub const fn lock_suffix(self) -> i32 {
        match self {
            Self::Extension(d) => d.lock,
            Self::Coolify => 736011,
            Self::Waylane => 736016,
            Self::Github => 736012,
            Self::Gitlab => 736013,
            Self::Grafana => 736014,
            Self::Signoz => 736015,
        }
    }
    fn accepts(self, auth: &str) -> bool {
        match self {
            Self::Extension(d) => d
                .adapter
                .probe(auth)
                .is_some_and(|p| p.checked(self, auth).is_ok()),
            Self::Coolify => auth == "coolify_api_token",
            Self::Waylane => auth == "waylane_api_key",
            Self::Github => matches!(auth, "github_app" | "github_token"),
            Self::Gitlab => matches!(auth, "private_token" | "bearer" | "job_token"),
            Self::Grafana => auth == "grafana_service_token",
            Self::Signoz => auth == "signoz_api_key",
        }
    }
}

#[derive(Debug, Error, Eq, PartialEq)]
pub enum ProviderAccountError {
    #[error("account payload invalid")]
    Invalid,
    #[error("account store not activated")]
    NotActive,
    #[error("account not found or disabled")]
    Unavailable,
    #[error("stale account or ownership revision")]
    Conflict,
    #[error("owned account storage unavailable")]
    Storage,
    #[error("credential unavailable")]
    Credential,
}
impl From<sqlx::Error> for ProviderAccountError {
    fn from(_: sqlx::Error) -> Self {
        Self::Storage
    }
}

/// Durable local Git permissions. One row per Git provider owner schema,
/// always revision-checked; absent storage is not an implicit allow policy.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GitRuntimePolicy {
    pub revision: i64,
    pub local_first_guidance: bool,
    pub local_git_transport_enabled: bool,
    pub remote_source_mutations_enabled: bool,
}
impl GitRuntimePolicy {
    pub fn validate(&self) -> Result<(), ProviderAccountError> {
        if !(1..i64::MAX).contains(&self.revision) {
            return Err(ProviderAccountError::Invalid);
        }
        Ok(())
    }
}

/// ProviderHand-local SigNoz grant, bound to the exact account metadata revision.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignozGrant {
    pub account_id: String,
    pub account_revision: String,
    pub test_notifications_enabled: bool,
}

/// The authoritative SigNoz alert mutation grant policy. Missing/corrupt
/// storage rejects all mutation attempts; there is no Panel fallback.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignozRuntimePolicy {
    pub grants: Vec<SignozGrant>,
    pub revision: i32,
}
impl SignozRuntimePolicy {
    pub fn validate(&self) -> Result<(), ProviderAccountError> {
        if self.revision < 1 || self.revision == i32::MAX || self.grants.len() > 256 {
            return Err(ProviderAccountError::Invalid);
        }
        if self.grants.iter().any(|g| {
            g.account_id.is_empty()
                || g.account_id.len() > 256
                || g.account_revision.is_empty()
                || g.account_revision.len() > 128
        }) {
            return Err(ProviderAccountError::Invalid);
        }
        let mut ids = std::collections::BTreeSet::new();
        if self.grants.iter().any(|g| !ids.insert(&g.account_id)) {
            return Err(ProviderAccountError::Invalid);
        }
        Ok(())
    }
}

/// Public metadata. Does not contain a secret or a ciphertext; do not extend
/// this type with an auth token. Stable ids and revisions survive migration.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AccountPublic {
    pub id: String,
    pub alias: String,
    pub provider: String,
    pub auth_type: String,
    pub base_url: String,
    pub external_id: Option<String>,
    pub verify_tls: bool,
    pub ca_cert_pem: Option<String>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_identity: Option<CommitIdentity>,
    /// Public, schema-checked owner metadata only. Never place secrets here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Value>,
    pub revision: i64,
}

/// Provider-specific local Git metadata preserved with the same immutable
/// account ID. It cannot grant a credential or provider permission.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommitIdentity {
    pub name: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

/// Plaintext is accepted only at the authenticated private owner boundary,
/// re-encrypted with the approved node-shared Briareus Fernet key and never
/// serialized in API replies.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImportAccount {
    pub public: AccountPublic,
    pub credential: Zeroizing<String>,
}

/// ProviderHand-local decrypted record. No Serialize/Debug/Clone by design.
pub struct RevisionedAccount {
    pub public: AccountPublic,
    pub credential: Zeroizing<String>,
}

impl AccountPublic {
    fn valid_alias(&self) -> bool {
        self.alias.len() <= 128
            && self
                .alias
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            && self.alias.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            })
    }

    fn valid_identity(&self, owner: ProviderHand) -> bool {
        self.provider == owner.provider()
            && owner.accepts(&self.auth_type)
            && Uuid::parse_str(&self.id).is_ok()
            && self.valid_alias()
    }

    pub fn typed_settings<T>(&self) -> Result<T, ProviderAccountError>
    where
        T: serde::de::DeserializeOwned + Serialize,
    {
        let input = self
            .settings
            .as_ref()
            .ok_or(ProviderAccountError::Invalid)?;
        let value: T =
            serde_json::from_value(input.clone()).map_err(|_| ProviderAccountError::Invalid)?;
        if serde_json::to_value(&value).ok().as_ref() != Some(input) {
            return Err(ProviderAccountError::Invalid);
        }
        Ok(value)
    }

    fn valid_settings(&self, owner: ProviderHand) -> bool {
        match &self.settings {
            None => true,
            Some(value) => {
                value.is_object()
                    && serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= 8192)
                    && owner
                        .extension()
                        .is_some_and(|adapter| adapter.valid_settings(self))
            }
        }
    }

    fn valid_metadata(&self) -> bool {
        self.base_url.len() <= 2048
            && self.external_id.as_deref().is_none_or(|s| s.len() <= 512)
            && self
                .ca_cert_pem
                .as_deref()
                .is_none_or(|s| s.len() <= 65_536)
            && (1..i64::MAX).contains(&self.revision)
            && DateTime::parse_from_rfc3339(&self.created_at).is_ok()
            && DateTime::parse_from_rfc3339(&self.updated_at).is_ok()
    }

    fn valid_github_endpoint(&self) -> bool {
        self.base_url == "https://api.github.com"
            && self.verify_tls
            && self.ca_cert_pem.is_none()
            && (self.auth_type != "github_app"
                || self.external_id.as_deref().is_some_and(|s| !s.is_empty()))
    }

    fn valid_waylane_endpoint(&self, url: &url::Url) -> bool {
        url.scheme() == "https"
            && self.verify_tls
            && url.path() == "/"
            && self
                .external_id
                .as_deref()
                .is_none_or(|id| Uuid::parse_str(id).is_ok())
    }

    fn safe_origin(url: &url::Url) -> bool {
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    }

    fn valid_endpoint(&self, owner: ProviderHand) -> bool {
        let Ok(url) = url::Url::parse(&self.base_url) else {
            return false;
        };
        Self::safe_origin(&url)
            && match owner {
                ProviderHand::Extension(d) => {
                    url.scheme() == "https" && self.verify_tls && d.adapter.accepts(self)
                }
                ProviderHand::Waylane => self.valid_waylane_endpoint(&url),
                ProviderHand::Github => self.valid_github_endpoint(),
                _ => true,
            }
    }

    fn valid_commit_identity(&self, owner: ProviderHand) -> bool {
        let Some(ci) = &self.commit_identity else {
            return true;
        };
        matches!(owner, ProviderHand::Github | ProviderHand::Gitlab)
            && ci.name.len() <= 256
            && ci.email.len() <= 320
            && (ci.name.is_empty() == ci.email.is_empty())
            && ci
                .account_id
                .as_deref()
                .is_none_or(|id| id == self.id.as_str())
    }

    pub fn validate(&self, owner: ProviderHand) -> Result<(), ProviderAccountError> {
        if self.valid_identity(owner)
            && self.valid_metadata()
            && self.valid_settings(owner)
            && self.valid_endpoint(owner)
            && self.valid_commit_identity(owner)
        {
            Ok(())
        } else {
            Err(ProviderAccountError::Invalid)
        }
    }

    /// A credential may be kept only when the persisted provider identity and
    /// TLS trust remain unchanged; re-enabling a disabled account needs a key.
    pub(crate) fn permits_credential_reuse_for(&self, next: &Self) -> bool {
        self.auth_type == next.auth_type
            && self.base_url == next.base_url
            && self.external_id == next.external_id
            && self.settings == next.settings
            && self.verify_tls == next.verify_tls
            && self.ca_cert_pem == next.ca_cert_pem
            && (!next.enabled || self.enabled)
    }
}

impl ImportAccount {
    pub fn validate(&self, owner: ProviderHand) -> Result<(), ProviderAccountError> {
        self.public.validate(owner)?;
        if self.credential.is_empty() || self.credential.len() > 131_072 {
            return Err(ProviderAccountError::Invalid);
        }
        Ok(())
    }
}

/// A post-handoff administrative edit. The owner performs CAS and preserves
/// the existing credential only if the authentication identity is unchanged.
/// Do not serialize a mutation or a credential in an API response.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountMutation {
    pub public: AccountPublic,
    pub expected_revision: Option<i64>,
    pub credential: Option<Zeroizing<String>>,
}
impl AccountMutation {
    pub fn validate(&self, owner: ProviderHand) -> Result<(), ProviderAccountError> {
        self.public.validate(owner)?;
        if self
            .credential
            .as_deref()
            .is_some_and(|s| s.is_empty() || s.len() > 131_072)
        {
            return Err(ProviderAccountError::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct CredentialCipher(Fernet);
impl CredentialCipher {
    pub fn new(key: &str) -> Result<Self, ProviderAccountError> {
        Fernet::new(key.trim())
            .map(Self)
            .ok_or(ProviderAccountError::Credential)
    }
    pub fn encrypt(&self, plain: &str) -> String {
        self.0.encrypt(plain.as_bytes())
    }
    pub fn decrypt(&self, ciphertext: &str) -> Result<Zeroizing<String>, ProviderAccountError> {
        let bytes = Zeroizing::new(
            self.0
                .decrypt(ciphertext)
                .map_err(|_| ProviderAccountError::Credential)?,
        );
        let text = std::str::from_utf8(&bytes).map_err(|_| ProviderAccountError::Credential)?;
        Ok(Zeroizing::new(text.to_owned()))
    }
}

#[cfg(test)]
#[path = "../tests/unit/model.rs"]
mod tests;
