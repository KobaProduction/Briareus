use chrono::DateTime;
use fernet::Fernet;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderHand {
    Coolify,
    Github,
    Gitlab,
    Grafana,
    Signoz,
}
impl ProviderHand {
    pub const ALL: [Self; 5] = [
        Self::Coolify,
        Self::Github,
        Self::Gitlab,
        Self::Grafana,
        Self::Signoz,
    ];
    pub const fn provider(self) -> &'static str {
        match self {
            Self::Coolify => "coolify",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Grafana => "grafana",
            Self::Signoz => "signoz",
        }
    }
    /// Closed schema names, never provided by an API caller or SQL input.
    pub const fn schema(self) -> &'static str {
        match self {
            Self::Coolify => "coolify_hand",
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
            Self::Coolify => "coolify-mcp-hand",
            Self::Github => "github-mcp-hand",
            Self::Gitlab => "gitlab-mcp-hand",
            Self::Grafana => "grafana-mcp-hand",
            Self::Signoz => "signoz-mcp-hand",
        }
    }
    pub const fn lock_suffix(self) -> i32 {
        match self {
            Self::Coolify => 736011,
            Self::Github => 736012,
            Self::Gitlab => 736013,
            Self::Grafana => 736014,
            Self::Signoz => 736015,
        }
    }
    fn accepts(self, auth: &str) -> bool {
        match self {
            Self::Coolify => auth == "coolify_api_token",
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

    fn valid_endpoint(&self, owner: ProviderHand) -> bool {
        let Ok(url) = url::Url::parse(&self.base_url) else {
            return false;
        };
        let safe_origin = matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none();
        safe_origin && (owner != ProviderHand::Github || self.valid_github_endpoint())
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
mod tests {
    use super::*;

    fn fixture_auth_type(owner: ProviderHand) -> &'static str {
        match owner {
            ProviderHand::Coolify => "coolify_api_token",
            ProviderHand::Github => "github_token",
            ProviderHand::Gitlab => "private_token",
            ProviderHand::Grafana => "grafana_service_token",
            ProviderHand::Signoz => "signoz_api_key",
        }
    }

    fn account(owner: ProviderHand) -> ImportAccount {
        ImportAccount {
            public: AccountPublic {
                id: Uuid::new_v4().to_string(),
                alias: "test-owner".into(),
                provider: owner.provider().into(),
                auth_type: fixture_auth_type(owner).into(),
                base_url: "https://api.github.com".into(),
                external_id: None,
                verify_tls: true,
                ca_cert_pem: None,
                enabled: true,
                created_at: "2026-12-07T01:00:00Z".into(),
                updated_at: "2026-12-07T01:00:00Z".into(),
                commit_identity: None,
                revision: 1,
            },
            credential: Zeroizing::new("example-credential".to_string()),
        }
    }

    fn assert_invalid_public(owner: ProviderHand, change: impl FnOnce(&mut AccountPublic)) {
        let mut public = account(owner).public;
        change(&mut public);
        assert_eq!(public.validate(owner), Err(ProviderAccountError::Invalid));
    }

    #[test]
    fn malformed_identity_and_metadata_are_rejected() {
        for alias in ["", "UPPER", ".leading", "../path"] {
            assert_invalid_public(ProviderHand::Gitlab, |p| p.alias = alias.into());
        }
        assert_invalid_public(ProviderHand::Github, |p| p.alias = "a".repeat(129));
        assert_invalid_public(ProviderHand::Github, |p| p.id = "not-a-uuid".into());
        assert_invalid_public(ProviderHand::Github, |p| p.revision = 0);
        assert_invalid_public(ProviderHand::Github, |p| p.revision = i64::MAX);
        assert_invalid_public(ProviderHand::Github, |p| p.created_at = "yesterday".into());
        assert_invalid_public(ProviderHand::Github, |p| p.updated_at = "tomorrow".into());
        assert_invalid_public(ProviderHand::Github, |p| {
            p.external_id = Some("x".repeat(513))
        });
        assert_invalid_public(ProviderHand::Github, |p| {
            p.ca_cert_pem = Some("x".repeat(65_537))
        });
    }

    #[test]
    fn provider_urls_reject_unsafe_authority_and_query_parts() {
        for url in [
            "file:///tmp/token",
            "https://operator:password@provider.test/",
            "https://provider.test/?token=hidden",
            "https://provider.test/#secret",
            "https://",
        ] {
            assert_invalid_public(ProviderHand::Gitlab, |p| p.base_url = url.into());
        }
        let mut public = account(ProviderHand::Gitlab).public;
        public.base_url = "http://gitlab.test.local/".into();
        assert_eq!(public.validate(ProviderHand::Gitlab), Ok(()));
    }

    #[test]
    fn github_origin_tls_and_app_installation_are_mandatory() {
        assert_invalid_public(ProviderHand::Github, |p| {
            p.base_url = "https://api.github.com/v3".into()
        });
        assert_invalid_public(ProviderHand::Github, |p| p.verify_tls = false);
        assert_invalid_public(ProviderHand::Github, |p| {
            p.ca_cert_pem = Some("custom".into())
        });
        assert_invalid_public(ProviderHand::Github, |p| p.auth_type = "github_app".into());
        let mut public = account(ProviderHand::Github).public;
        public.auth_type = "github_app".into();
        public.external_id = Some("12345".into());
        assert_eq!(public.validate(ProviderHand::Github), Ok(()));
    }

    fn set_commit_identity(public: &mut AccountPublic, name: String, email: String) {
        public.commit_identity = Some(CommitIdentity {
            name,
            email,
            account_id: None,
        });
    }

    #[test]
    fn commit_identity_enforces_lengths_and_matching_name_email() {
        assert_invalid_public(ProviderHand::Gitlab, |p| {
            set_commit_identity(p, String::new(), "agent@example.test".into());
        });
        assert_invalid_public(ProviderHand::Gitlab, |p| {
            set_commit_identity(p, "x".repeat(257), "agent@example.test".into());
        });
        assert_invalid_public(ProviderHand::Gitlab, |p| {
            set_commit_identity(p, "Agent".into(), "x".repeat(321));
        });
    }

    #[test]
    fn credential_reuse_requires_unchanged_transport_and_no_reenable() {
        let mut previous = account(ProviderHand::Github).public;
        let mut next = previous.clone();
        assert!(previous.permits_credential_reuse_for(&next));
        next.ca_cert_pem = Some("modified-root".into());
        assert!(!previous.permits_credential_reuse_for(&next));
        next = previous.clone();
        previous.enabled = false;
        assert!(!previous.permits_credential_reuse_for(&next));
        next.enabled = false;
        assert!(previous.permits_credential_reuse_for(&next));
    }
    #[test]
    fn all_five_owner_identities_have_distinct_fixed_schemas_and_valid_wire() {
        let mut schemas = std::collections::BTreeSet::new();
        for owner in ProviderHand::ALL {
            assert!(schemas.insert(owner.schema()));
            assert!(account(owner).validate(owner).is_ok());
            let mut invalid = account(owner);
            invalid.public.provider = "different".into();
            assert_eq!(invalid.validate(owner), Err(ProviderAccountError::Invalid));
            invalid.public.provider = owner.provider().into();
            invalid.public.alias = "../injection".into();
            assert_eq!(invalid.validate(owner), Err(ProviderAccountError::Invalid));
        }
    }
    #[test]
    fn cipher_is_randomized_and_never_uses_another_owner_key() {
        let a = CredentialCipher::new(&Fernet::generate_key()).unwrap();
        let b = CredentialCipher::new(&Fernet::generate_key()).unwrap();
        let first = a.encrypt("пример secret");
        let second = a.encrypt("пример secret");
        assert_ne!(first, second);
        assert_eq!(a.decrypt(&first).unwrap().as_str(), "пример secret");
        assert_eq!(
            b.decrypt(&first).err(),
            Some(ProviderAccountError::Credential)
        );
        assert_eq!(
            a.decrypt("invalid").err(),
            Some(ProviderAccountError::Credential)
        );
        assert_eq!(
            CredentialCipher::new("invalid").err(),
            Some(ProviderAccountError::Credential)
        );
    }
    #[test]
    fn plaintext_is_not_serializable_via_public_projection() {
        let a = account(ProviderHand::Coolify);
        let s = serde_json::to_string(&a.public).unwrap();
        assert!(!s.contains("example-credential"));
        assert!(!s.contains("credential"));
    }

    #[test]
    fn typed_handoff_never_serializes_credentials_in_a_public_record() {
        let input = account(ProviderHand::Coolify);
        let wire = serde_json::json!({
            "public": input.public,
            "credential": "private value"
        });
        let saved: ImportAccount = serde_json::from_value(wire).unwrap();
        assert_eq!(saved.validate(ProviderHand::Coolify), Ok(()));
        assert_eq!(saved.credential.as_str(), "private value");
        let projected = serde_json::to_string(&saved.public).unwrap();
        assert!(!projected.contains("private value"));
        assert!(!projected.contains("credential"));

        let malformed = serde_json::json!({
            "public": saved.public,
            "credential": "x",
            "source": "other-owner"
        });
        assert!(serde_json::from_value::<ImportAccount>(malformed).is_err());
    }

    fn github_with_mismatched_commit_identity() -> ImportAccount {
        let mut account = account(ProviderHand::Github);
        account.public.commit_identity = Some(CommitIdentity {
            name: "Agent".into(),
            email: "agent@example.test".into(),
            account_id: Some(Uuid::new_v4().to_string()),
        });
        account
    }

    #[test]
    fn github_account_rejects_foreign_authentication_type() {
        let mut account = github_with_mismatched_commit_identity();
        account.public.commit_identity.as_mut().unwrap().account_id =
            Some(account.public.id.clone());
        account.public.auth_type = "private_token".into();
        assert_eq!(
            account.validate(ProviderHand::Github),
            Err(ProviderAccountError::Invalid)
        );
    }

    #[test]
    fn non_git_provider_rejects_commit_identity_or_empty_secret() {
        let mut account = account(ProviderHand::Coolify);
        account.public.commit_identity = github_with_mismatched_commit_identity()
            .public
            .commit_identity;
        assert_eq!(
            account.validate(ProviderHand::Coolify),
            Err(ProviderAccountError::Invalid)
        );
        account.public.commit_identity = None;
        account.credential = Zeroizing::new(String::new());
        assert_eq!(
            account.validate(ProviderHand::Coolify),
            Err(ProviderAccountError::Invalid)
        );
    }

    #[test]
    fn commit_identity_and_auth_changes_require_exact_owner_and_account() {
        let mut account = github_with_mismatched_commit_identity();
        assert_eq!(
            account.validate(ProviderHand::Github),
            Err(ProviderAccountError::Invalid)
        );
        account.public.commit_identity.as_mut().unwrap().account_id =
            Some(account.public.id.clone());
        assert_eq!(account.validate(ProviderHand::Github), Ok(()));
    }

    #[test]
    fn mutation_wire_is_explicit_and_never_uses_an_implicit_credential() {
        let a = account(ProviderHand::Coolify);
        let request = serde_json::json!({
            "public": a.public,
            "expected_revision": 5
        });
        let parsed: AccountMutation = serde_json::from_value(request).unwrap();
        assert_eq!(parsed.validate(ProviderHand::Coolify), Ok(()));
        assert!(parsed.credential.is_none());
        let serialized_public = serde_json::to_value(&parsed.public).unwrap();
        assert!(serialized_public.get("credential").is_none());
    }
}
