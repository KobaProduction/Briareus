use chrono::DateTime;
use fernet::Fernet;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Owner {
    Coolify,
    Github,
    Gitlab,
    Grafana,
    Signoz,
}
impl Owner {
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
pub enum OwnerError {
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
impl From<sqlx::Error> for OwnerError {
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
    pub fn validate(&self) -> Result<(), OwnerError> {
        if !(1..i64::MAX).contains(&self.revision) {
            return Err(OwnerError::Invalid);
        }
        Ok(())
    }
}

/// Owner-local SigNoz grant, bound to the exact account metadata revision.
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
    pub fn validate(&self) -> Result<(), OwnerError> {
        if self.revision < 1 || self.revision == i32::MAX || self.grants.len() > 256 {
            return Err(OwnerError::Invalid);
        }
        if self.grants.iter().any(|g| {
            g.account_id.is_empty()
                || g.account_id.len() > 256
                || g.account_revision.is_empty()
                || g.account_revision.len() > 128
        }) {
            return Err(OwnerError::Invalid);
        }
        let mut ids = std::collections::BTreeSet::new();
        if self.grants.iter().any(|g| !ids.insert(&g.account_id)) {
            return Err(OwnerError::Invalid);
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

/// Owner-local decrypted record. No Serialize/Debug/Clone by design.
pub struct RevisionedAccount {
    pub public: AccountPublic,
    pub credential: Zeroizing<String>,
}

impl AccountPublic {
    pub fn validate(&self, owner: Owner) -> Result<(), OwnerError> {
        let p = self;
        if p.provider != owner.provider()
            || !owner.accepts(&p.auth_type)
            || Uuid::parse_str(&p.id).is_err()
            || p.alias.is_empty()
            || p.alias.len() > 128
            || !p
                .alias
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric())
            || !p.alias.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
            })
            || p.base_url.len() > 2048
            || p.external_id.as_deref().is_some_and(|s| s.len() > 512)
            || p.ca_cert_pem.as_deref().is_some_and(|s| s.len() > 65_536)
            || p.revision < 1
            || p.revision == i64::MAX
            || DateTime::parse_from_rfc3339(&p.created_at).is_err()
            || DateTime::parse_from_rfc3339(&p.updated_at).is_err()
        {
            return Err(OwnerError::Invalid);
        }
        let url = url::Url::parse(&p.base_url).map_err(|_| OwnerError::Invalid)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || (owner == Owner::Github && p.base_url != "https://api.github.com")
            || (owner == Owner::Github && (!p.verify_tls || p.ca_cert_pem.is_some()))
            || (owner == Owner::Github
                && p.auth_type == "github_app"
                && p.external_id.as_deref().is_none_or(str::is_empty))
            || (!matches!(owner, Owner::Github | Owner::Gitlab) && p.commit_identity.is_some())
        {
            return Err(OwnerError::Invalid);
        }
        if let Some(ci) = &p.commit_identity
            && (ci.name.len() > 256
                || ci.email.len() > 320
                || (ci.name.is_empty() != ci.email.is_empty())
                || ci.account_id.as_deref().is_some_and(|id| id != p.id))
        {
            return Err(OwnerError::Invalid);
        }
        Ok(())
    }
}

impl ImportAccount {
    pub fn validate(&self, owner: Owner) -> Result<(), OwnerError> {
        self.public.validate(owner)?;
        if self.credential.is_empty() || self.credential.len() > 131_072 {
            return Err(OwnerError::Invalid);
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
    pub fn validate(&self, owner: Owner) -> Result<(), OwnerError> {
        self.public.validate(owner)?;
        if self
            .credential
            .as_deref()
            .is_some_and(|s| s.is_empty() || s.len() > 131_072)
        {
            return Err(OwnerError::Invalid);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct CredentialCipher(Fernet);
impl CredentialCipher {
    pub fn new(key: &str) -> Result<Self, OwnerError> {
        Fernet::new(key.trim())
            .map(Self)
            .ok_or(OwnerError::Credential)
    }
    pub fn encrypt(&self, plain: &str) -> String {
        self.0.encrypt(plain.as_bytes())
    }
    pub fn decrypt(&self, ciphertext: &str) -> Result<Zeroizing<String>, OwnerError> {
        let bytes = Zeroizing::new(
            self.0
                .decrypt(ciphertext)
                .map_err(|_| OwnerError::Credential)?,
        );
        let text = std::str::from_utf8(&bytes).map_err(|_| OwnerError::Credential)?;
        Ok(Zeroizing::new(text.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn account(owner: Owner) -> ImportAccount {
        ImportAccount {
            public: AccountPublic {
                id: Uuid::new_v4().to_string(),
                alias: "test-owner".into(),
                provider: owner.provider().into(),
                auth_type: match owner {
                    Owner::Coolify => "coolify_api_token",
                    Owner::Github => "github_token",
                    Owner::Gitlab => "private_token",
                    Owner::Grafana => "grafana_service_token",
                    Owner::Signoz => "signoz_api_key",
                }
                .into(),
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
    #[test]
    fn all_five_owner_identities_have_distinct_fixed_schemas_and_valid_wire() {
        let mut schemas = std::collections::BTreeSet::new();
        for owner in Owner::ALL {
            assert!(schemas.insert(owner.schema()));
            assert!(account(owner).validate(owner).is_ok());
            let mut invalid = account(owner);
            invalid.public.provider = "different".into();
            assert_eq!(invalid.validate(owner), Err(OwnerError::Invalid));
            invalid.public.provider = owner.provider().into();
            invalid.public.alias = "../injection".into();
            assert_eq!(invalid.validate(owner), Err(OwnerError::Invalid));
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
        assert_eq!(b.decrypt(&first).err(), Some(OwnerError::Credential));
        assert_eq!(a.decrypt("invalid").err(), Some(OwnerError::Credential));
        assert_eq!(
            CredentialCipher::new("invalid").err(),
            Some(OwnerError::Credential)
        );
    }
    #[test]
    fn plaintext_is_not_serializable_via_public_projection() {
        let a = account(Owner::Coolify);
        let s = serde_json::to_string(&a.public).unwrap();
        assert!(!s.contains("example-credential"));
        assert!(!s.contains("credential"));
    }

    #[test]
    fn typed_handoff_never_serializes_credentials_in_a_public_record() {
        let input = account(Owner::Coolify);
        let wire = serde_json::json!({
            "public": input.public,
            "credential": "private value"
        });
        let saved: ImportAccount = serde_json::from_value(wire).unwrap();
        assert_eq!(saved.validate(Owner::Coolify), Ok(()));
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

    #[test]
    fn commit_identity_and_auth_changes_require_exact_owner_and_account() {
        let mut a = account(Owner::Github);
        a.public.commit_identity = Some(CommitIdentity {
            name: "Agent".into(),
            email: "agent@example.test".into(),
            account_id: Some(Uuid::new_v4().to_string()),
        });
        assert_eq!(a.validate(Owner::Github), Err(OwnerError::Invalid));
        a.public.commit_identity.as_mut().unwrap().account_id = Some(a.public.id.clone());
        assert_eq!(a.validate(Owner::Github), Ok(()));
        a.public.auth_type = "private_token".into();
        assert_eq!(a.validate(Owner::Github), Err(OwnerError::Invalid));

        let mut coolify = account(Owner::Coolify);
        coolify.public.commit_identity = a.public.commit_identity;
        assert_eq!(coolify.validate(Owner::Coolify), Err(OwnerError::Invalid));
        coolify.public.commit_identity = None;
        coolify.credential = Zeroizing::new(String::new());
        assert_eq!(coolify.validate(Owner::Coolify), Err(OwnerError::Invalid));
    }

    #[test]
    fn mutation_wire_is_explicit_and_never_uses_an_implicit_credential() {
        let a = account(Owner::Coolify);
        let request = serde_json::json!({
            "public": a.public,
            "expected_revision": 5
        });
        let parsed: AccountMutation = serde_json::from_value(request).unwrap();
        assert_eq!(parsed.validate(Owner::Coolify), Ok(()));
        assert!(parsed.credential.is_none());
        let serialized_public = serde_json::to_value(&parsed.public).unwrap();
        assert!(serialized_public.get("credential").is_none());
    }
}
