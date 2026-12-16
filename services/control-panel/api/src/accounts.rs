//! Typed Control Panel account contracts; runtime provider authority remains with Hands.
mod store;
use briareus_provider_accounts::{
    AccountMutation as ProviderAccountMutation, AccountPublic as ProviderAccountPublic,
    CommitIdentity as ProviderAccountCommitIdentity,
};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
pub use store::Accounts;
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::policies::CommitIdentity;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    Coolify,
    Github,
    Gitlab,
    Grafana,
    Signoz,
}

impl Provider {
    pub fn supports_commit_identity(self) -> bool {
        matches!(self, Self::Github | Self::Gitlab)
    }

    pub const ALL: [Self; 5] = [
        Self::Coolify,
        Self::Github,
        Self::Gitlab,
        Self::Grafana,
        Self::Signoz,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthType {
    GithubApp,
    GithubToken,
    PrivateToken,
    Bearer,
    JobToken,
    SignozApiKey,
    CoolifyApiToken,
    GrafanaServiceToken,
}

impl AuthType {
    fn as_str(self) -> &'static str {
        match self {
            Self::GithubApp => "github_app",
            Self::GithubToken => "github_token",
            Self::PrivateToken => "private_token",
            Self::Bearer => "bearer",
            Self::JobToken => "job_token",
            Self::SignozApiKey => "signoz_api_key",
            Self::CoolifyApiToken => "coolify_api_token",
            Self::GrafanaServiceToken => "grafana_service_token",
        }
    }
    fn parse(value: &str) -> Result<Self, AccountError> {
        [
            Self::GithubApp,
            Self::GithubToken,
            Self::PrivateToken,
            Self::Bearer,
            Self::JobToken,
            Self::SignozApiKey,
            Self::CoolifyApiToken,
            Self::GrafanaServiceToken,
        ]
        .into_iter()
        .find(|a| a.as_str() == value)
        .ok_or(AccountError::Storage)
    }
}

#[derive(Debug, Error)]
pub enum AccountError {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("account not found")]
    NotFound,
    #[error("account changed since it was loaded")]
    Conflict,
    #[error("account persistence unavailable")]
    Storage,
    #[error("stored credential cannot be decrypted with current key")]
    Credential,
}
fn enabled() -> bool {
    true
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountPayload {
    pub alias: String,
    pub provider: Provider,
    pub auth_type: AuthType,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub external_id: String,
    #[serde(default = "enabled")]
    pub verify_tls: bool,
    #[serde(default)]
    pub ca_cert_pem: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub credential: Zeroizing<String>,
    #[serde(default)]
    pub commit_identity: Option<CommitIdentity>,
}
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AccountPublic {
    pub id: String,
    pub alias: String,
    pub provider: Provider,
    pub auth_type: AuthType,
    pub base_url: String,
    pub external_id: Option<String>,
    pub verify_tls: bool,
    pub ca_cert_pem: Option<String>,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_identity: Option<CommitIdentity>,
}

fn provider_from_name(name: &str) -> Result<Provider, AccountError> {
    match name {
        "coolify" => Ok(Provider::Coolify),
        "github" => Ok(Provider::Github),
        "gitlab" => Ok(Provider::Gitlab),
        "grafana" => Ok(Provider::Grafana),
        "signoz" => Ok(Provider::Signoz),
        _ => Err(AccountError::Storage),
    }
}

impl From<ProviderAccountCommitIdentity> for CommitIdentity {
    fn from(identity: ProviderAccountCommitIdentity) -> Self {
        Self {
            name: identity.name,
            email: identity.email,
        }
    }
}

impl TryFrom<ProviderAccountPublic> for AccountPublic {
    type Error = AccountError;

    fn try_from(owner: ProviderAccountPublic) -> Result<Self, Self::Error> {
        let provider = provider_from_name(&owner.provider)?;
        let auth_type = AuthType::parse(&owner.auth_type)?;
        let commit_identity = owner.commit_identity.map(CommitIdentity::from);
        Ok(Self {
            id: owner.id,
            alias: owner.alias,
            provider,
            auth_type,
            base_url: owner.base_url,
            external_id: owner.external_id,
            verify_tls: owner.verify_tls,
            ca_cert_pem: owner.ca_cert_pem,
            enabled: owner.enabled,
            created_at: owner.created_at,
            updated_at: owner.updated_at,
            commit_identity,
        })
    }
}
#[derive(Serialize)]
pub struct ResolvedAccount {
    #[serde(flatten)]
    pub account: AccountPublic,
    pub credential: Zeroizing<String>,
}
#[derive(Serialize)]
pub struct AccountList {
    pub accounts: Vec<AccountPublic>,
    pub count: usize,
}

#[derive(Clone)]
struct Account {
    id: String,
    alias: String,
    provider: Provider,
    auth_type: AuthType,
    base_url: String,
    external_id: String,
    verify_tls: bool,
    ca_cert_pem: String,
    enabled: bool,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
    commit_identity: Option<CommitIdentity>,
}
struct NormalizedProviderFields {
    base_url: String,
    external_id: String,
    verify_tls: bool,
    ca_cert_pem: String,
}

fn normalize_alias(value: &str) -> Result<String, AccountError> {
    let alias = value.trim().to_ascii_lowercase();
    let valid = alias.len() <= 128
        && alias
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && alias
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid {
        return Err(AccountError::Invalid("invalid account alias"));
    }
    Ok(alias)
}

fn auth_type_matches_provider(provider: Provider, auth_type: AuthType) -> bool {
    match provider {
        Provider::Github => matches!(auth_type, AuthType::GithubApp | AuthType::GithubToken),
        Provider::Gitlab => matches!(
            auth_type,
            AuthType::PrivateToken | AuthType::Bearer | AuthType::JobToken
        ),
        Provider::Signoz => auth_type == AuthType::SignozApiKey,
        Provider::Coolify => auth_type == AuthType::CoolifyApiToken,
        Provider::Grafana => auth_type == AuthType::GrafanaServiceToken,
    }
}

fn validate_provider_field_lengths(
    base_url: &str,
    external_id: &str,
    ca_cert_pem: &str,
) -> Result<(), AccountError> {
    if base_url.len() > 2048 || external_id.len() > 512 || ca_cert_pem.len() > 65536 {
        return Err(AccountError::Invalid(
            "account field exceeds maximum length",
        ));
    }
    Ok(())
}

fn github_provider_fields(
    auth_type: AuthType,
    mut external_id: String,
) -> Result<NormalizedProviderFields, AccountError> {
    if auth_type == AuthType::GithubApp && external_id.is_empty() {
        return Err(AccountError::Invalid(
            "GitHub App accounts require external_id=APP_ID",
        ));
    }
    if auth_type == AuthType::GithubToken {
        external_id.clear();
    }
    Ok(NormalizedProviderFields {
        base_url: "https://api.github.com".into(),
        external_id,
        verify_tls: true,
        ca_cert_pem: String::new(),
    })
}

fn valid_provider_base_url(parsed: &url::Url, base_url: &str) -> bool {
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.query().is_none()
        && parsed.fragment().is_none()
        && !(base_url.contains('@') && parsed.authority().contains('@'))
}

fn external_provider_fields(
    provider: Provider,
    mut base_url: String,
    verify_tls: bool,
    ca_cert_pem: String,
) -> Result<NormalizedProviderFields, AccountError> {
    if base_url.is_empty() && provider == Provider::Gitlab {
        base_url = "https://gitlab.com".into();
    }
    let parsed = url::Url::parse(&base_url)
        .map_err(|_| AccountError::Invalid("invalid provider base_url"))?;
    if !valid_provider_base_url(&parsed, &base_url) {
        return Err(AccountError::Invalid(
            "provider base_url must be an http(s) URL without credentials/query",
        ));
    }
    Ok(NormalizedProviderFields {
        base_url,
        external_id: String::new(),
        verify_tls,
        ca_cert_pem,
    })
}

fn normalize_provider_fields(
    payload: &AccountPayload,
) -> Result<NormalizedProviderFields, AccountError> {
    let base_url = payload.base_url.trim().trim_end_matches('/').to_owned();
    let external_id = payload.external_id.trim().to_owned();
    let ca_cert_pem = payload.ca_cert_pem.trim().to_owned();
    validate_provider_field_lengths(&base_url, &external_id, &ca_cert_pem)?;
    if !auth_type_matches_provider(payload.provider, payload.auth_type) {
        return Err(AccountError::Invalid("invalid auth_type for provider"));
    }
    if payload.provider == Provider::Github {
        github_provider_fields(payload.auth_type, external_id)
    } else {
        external_provider_fields(payload.provider, base_url, payload.verify_tls, ca_cert_pem)
    }
}

fn normalize_commit_identity(
    provider: Provider,
    identity: Option<CommitIdentity>,
) -> Result<Option<CommitIdentity>, AccountError> {
    if provider.supports_commit_identity() {
        let identity = identity.unwrap_or_default().normalized().map_err(|_| {
            AccountError::Invalid(
                "commit identity requires both a valid name and email, or two empty fields",
            )
        })?;
        return Ok(Some(identity));
    }
    if identity.is_some() {
        return Err(AccountError::Invalid(
            "commit identity is only supported for GitHub and GitLab",
        ));
    }
    Ok(None)
}

struct ValidatedAccountProfile {
    alias: String,
    fields: NormalizedProviderFields,
    commit_identity: Option<CommitIdentity>,
}

impl ValidatedAccountProfile {
    fn new(payload: &AccountPayload) -> Result<Self, AccountError> {
        Ok(Self {
            alias: normalize_alias(&payload.alias)?,
            fields: normalize_provider_fields(payload)?,
            commit_identity: normalize_commit_identity(
                payload.provider,
                payload.commit_identity.clone(),
            )?,
        })
    }
}

fn public_timestamp(value: NaiveDateTime) -> String {
    let time = value.and_utc();
    let precision = if time.timestamp_subsec_micros() == 0 {
        SecondsFormat::Secs
    } else {
        SecondsFormat::Micros
    };
    time.to_rfc3339_opts(precision, false)
}

impl AccountPayload {
    fn authenticated_github(token: Zeroizing<String>) -> Self {
        Self {
            alias: "authenticated".into(),
            provider: Provider::Github,
            auth_type: AuthType::GithubToken,
            base_url: String::new(),
            external_id: String::new(),
            verify_tls: true,
            ca_cert_pem: String::new(),
            enabled: true,
            credential: token,
            commit_identity: None,
        }
    }
}

impl Account {
    fn normalize(
        payload: AccountPayload,
        id: String,
        created_at: NaiveDateTime,
        updated_at: NaiveDateTime,
    ) -> Result<(Self, Zeroizing<String>), AccountError> {
        let profile = ValidatedAccountProfile::new(&payload)?;
        let account = Self::from_profile(&payload, id, created_at, updated_at, profile);
        Ok((account, payload.credential))
    }

    fn from_profile(
        payload: &AccountPayload,
        id: String,
        created_at: NaiveDateTime,
        updated_at: NaiveDateTime,
        profile: ValidatedAccountProfile,
    ) -> Self {
        Self {
            id,
            alias: profile.alias,
            provider: payload.provider,
            auth_type: payload.auth_type,
            base_url: profile.fields.base_url,
            external_id: profile.fields.external_id,
            verify_tls: profile.fields.verify_tls,
            ca_cert_pem: profile.fields.ca_cert_pem,
            enabled: payload.enabled,
            created_at,
            updated_at,
            commit_identity: profile.commit_identity,
        }
    }

    fn requires_replacement_credential(&self, prior: &Self) -> bool {
        self.auth_type != prior.auth_type
            || (self.auth_type == AuthType::GithubApp && self.external_id != prior.external_id)
    }

    fn public(&self) -> AccountPublic {
        AccountPublic {
            id: self.id.clone(),
            alias: self.alias.clone(),
            provider: self.provider,
            auth_type: self.auth_type,
            base_url: self.base_url.clone(),
            external_id: (!self.external_id.is_empty()).then(|| self.external_id.clone()),
            verify_tls: self.verify_tls,
            ca_cert_pem: (!self.ca_cert_pem.is_empty()).then(|| self.ca_cert_pem.clone()),
            enabled: self.enabled,
            created_at: public_timestamp(self.created_at),
            updated_at: public_timestamp(self.updated_at),
            commit_identity: self.commit_identity.clone(),
        }
    }
}

/// A handoff may inherit only metadata for the same provider identity.
fn inherit_provider_account_identity(
    payload: &mut AccountPayload,
    previous: Option<&ProviderAccountPublic>,
) -> Result<(), AccountError> {
    let Some(old) = previous else {
        return Ok(());
    };
    let provider = serde_json::to_value(payload.provider)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned));
    if provider != Some(old.provider.clone()) {
        return Err(AccountError::Invalid("provider cannot be changed"));
    }
    if payload.commit_identity.is_none() {
        payload.commit_identity = old.commit_identity.as_ref().map(|ci| CommitIdentity {
            name: ci.name.clone(),
            email: ci.email.clone(),
        });
    }
    Ok(())
}

fn stored_timestamp(value: &str) -> Result<NaiveDateTime, AccountError> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.naive_utc())
        .map_err(|_| AccountError::Storage)
}

fn provider_account_timestamps(
    previous: Option<&ProviderAccountPublic>,
) -> Result<(NaiveDateTime, NaiveDateTime), AccountError> {
    let created = previous
        .map(|p| stored_timestamp(&p.created_at))
        .transpose()?
        .unwrap_or_else(now);
    let last_updated = previous
        .map(|p| stored_timestamp(&p.updated_at))
        .transpose()?;
    let updated = last_updated.map_or_else(now, |old| {
        now().max(old + chrono::Duration::microseconds(1))
    });
    Ok((created, updated))
}

fn normalized_provider_account(
    payload: AccountPayload,
    previous: Option<&ProviderAccountPublic>,
) -> Result<(Account, Zeroizing<String>), AccountError> {
    let id = previous
        .map(|p| p.id.clone())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let (created, updated) = provider_account_timestamps(previous)?;
    Account::normalize(payload, id, created, updated)
}

fn sensitive_provider_settings_changed(
    account: &Account,
    previous: &ProviderAccountPublic,
) -> bool {
    account.auth_type.as_str() != previous.auth_type
        || account.base_url != previous.base_url
        || (!account.external_id.is_empty()
            && Some(account.external_id.as_str()) != previous.external_id.as_deref())
        || account.verify_tls != previous.verify_tls
        || (!account.ca_cert_pem.is_empty()
            && Some(account.ca_cert_pem.as_str()) != previous.ca_cert_pem.as_deref())
}

fn require_account_credential(
    account: &Account,
    secret: &str,
    previous: Option<&ProviderAccountPublic>,
) -> Result<(), AccountError> {
    if secret.is_empty() && previous.is_none() {
        return Err(AccountError::Invalid("credential is required"));
    }
    if let Some(old) = previous
        && secret.is_empty()
        && sensitive_provider_settings_changed(account, old)
    {
        return Err(AccountError::Invalid(
            "new credential required when authentication changes",
        ));
    }
    Ok(())
}

fn projected_commit_identity(public: &AccountPublic) -> Option<ProviderAccountCommitIdentity> {
    public.commit_identity.as_ref().and_then(|ci| {
        (!ci.name.is_empty()).then(|| ProviderAccountCommitIdentity {
            name: ci.name.clone(),
            email: ci.email.clone(),
            account_id: Some(public.id.clone()),
        })
    })
}

fn provider_account_name(provider: Provider) -> Result<String, AccountError> {
    serde_json::to_value(provider)
        .map_err(|_| AccountError::Storage)?
        .as_str()
        .map(str::to_owned)
        .ok_or(AccountError::Storage)
}

fn provider_account_projection(
    account: &Account,
    public: AccountPublic,
    previous: Option<&ProviderAccountPublic>,
) -> Result<ProviderAccountPublic, AccountError> {
    let provider = provider_account_name(public.provider)?;
    let commit_identity = projected_commit_identity(&public);
    Ok(ProviderAccountPublic {
        id: public.id,
        alias: public.alias,
        provider,
        auth_type: account.auth_type.as_str().to_owned(),
        base_url: public.base_url,
        external_id: public.external_id,
        verify_tls: public.verify_tls,
        ca_cert_pem: public.ca_cert_pem,
        enabled: public.enabled,
        created_at: previous.map_or(public.created_at.clone(), |p| p.created_at.clone()),
        updated_at: public.updated_at,
        commit_identity,
        revision: previous.map_or(1, |p| p.revision + 1),
    })
}

/// Normalize provider account changes without writing legacy Panel tables.
/// The owning Hand performs the final authoritative compare-and-swap.
pub(crate) fn provider_account_mutation(
    mut payload: AccountPayload,
    previous: Option<&ProviderAccountPublic>,
) -> Result<ProviderAccountMutation, AccountError> {
    inherit_provider_account_identity(&mut payload, previous)?;
    let (account, secret) = normalized_provider_account(payload, previous)?;
    let secret = secret.trim();
    require_account_credential(&account, secret, previous)?;
    let public = provider_account_projection(&account, account.public(), previous)?;
    Ok(ProviderAccountMutation {
        public,
        expected_revision: previous.map(|p| p.revision),
        credential: (!secret.is_empty()).then(|| Zeroizing::new(secret.to_owned())),
    })
}

fn now() -> NaiveDateTime {
    let now = Utc::now();
    DateTime::from_timestamp_micros(now.timestamp_micros())
        .expect("valid current time")
        .naive_utc()
}
#[cfg(test)]
mod owner_mutation_tests {
    use super::*;

    fn github(credential: &str) -> AccountPayload {
        AccountPayload {
            alias: "Fixture".into(),
            provider: Provider::Github,
            auth_type: AuthType::GithubToken,
            base_url: String::new(),
            external_id: String::new(),
            verify_tls: true,
            ca_cert_pem: String::new(),
            enabled: true,
            credential: Zeroizing::new(credential.into()),
            commit_identity: None,
        }
    }

    fn created_owner_account() -> briareus_provider_accounts::AccountMutation {
        let created = provider_account_mutation(github("fixture-token"), None).unwrap();
        assert_eq!(created.public.revision, 1);
        assert!(created.expected_revision.is_none());
        assert_eq!(created.public.base_url, "https://api.github.com");
        assert_eq!(
            created.credential.as_deref().map(String::as_str),
            Some("fixture-token")
        );
        created
    }

    fn owner_account_fixture() -> ProviderAccountPublic {
        let created = created_owner_account();
        ProviderAccountPublic {
            updated_at: "2026-12-05T05:28:09.054428Z".into(),
            created_at: "2026-12-05T05:26:33.617033Z".into(),
            revision: 1,
            commit_identity: Some(ProviderAccountCommitIdentity {
                name: "Fixture User".into(),
                email: "fixture@example.test".into(),
                account_id: Some(created.public.id.clone()),
            }),
            ..created.public
        }
    }

    fn assert_preserved_commit_identity(
        existing: &ProviderAccountPublic,
        changed: &ProviderAccountPublic,
    ) {
        assert_eq!(
            changed
                .commit_identity
                .as_ref()
                .map(|value| value.name.as_str()),
            Some("Fixture User")
        );
        assert_eq!(
            changed
                .commit_identity
                .as_ref()
                .and_then(|value| value.account_id.as_deref()),
            Some(existing.id.as_str())
        );
    }

    fn assert_unchanged_account_identity(existing: &ProviderAccountPublic) {
        let unchanged = provider_account_mutation(github(""), Some(existing)).unwrap();
        assert_eq!(unchanged.expected_revision, Some(1));
        assert_eq!(unchanged.public.revision, 2);
        assert_eq!(unchanged.public.id, existing.id);
        assert_eq!(unchanged.public.created_at, existing.created_at);
        assert!(unchanged.credential.is_none());
        assert_preserved_commit_identity(existing, &unchanged.public);
    }

    fn assert_replacement_credential_required(existing: &ProviderAccountPublic) {
        let mut changed = github("");
        changed.auth_type = AuthType::GithubApp;
        changed.external_id = "123".into();
        assert!(matches!(
            provider_account_mutation(changed, Some(existing)),
            Err(AccountError::Invalid(_))
        ));
    }

    #[test]
    fn owner_updates_preserve_immutable_identity_and_require_credential_on_auth_change() {
        let existing = owner_account_fixture();
        assert_unchanged_account_identity(&existing);
        assert_replacement_credential_required(&existing);
    }

    #[test]
    fn owner_account_projection_preserves_public_fields_without_private_revision() {
        let owner = owner_account_fixture();
        let id = owner.id.clone();
        let view = AccountPublic::try_from(owner).unwrap();
        assert_eq!(view.id, id);
        assert_eq!(view.provider, Provider::Github);
        assert_eq!(view.auth_type, AuthType::GithubToken);
        assert_eq!(
            view.commit_identity.as_ref().map(|ci| ci.name.as_str()),
            Some("Fixture User")
        );
        let public_json = serde_json::to_value(view).unwrap();
        assert!(public_json.get("revision").is_none());
        assert!(public_json["commit_identity"].get("account_id").is_none());
    }

    #[test]
    fn owner_account_projection_rejects_unknown_provider_and_auth_type() {
        let mut wrong_provider = owner_account_fixture();
        wrong_provider.provider = "unsupported".into();
        assert!(matches!(
            AccountPublic::try_from(wrong_provider),
            Err(AccountError::Storage)
        ));
        let mut wrong_auth = owner_account_fixture();
        wrong_auth.auth_type = "unsupported".into();
        assert!(matches!(
            AccountPublic::try_from(wrong_auth),
            Err(AccountError::Storage)
        ));
    }

    #[test]
    fn owner_account_projection_covers_each_public_provider_name() {
        for provider in Provider::ALL {
            let serialized = serde_json::to_value(provider).unwrap();
            let name = serialized.as_str().unwrap();
            assert_eq!(provider_from_name(name).unwrap(), provider);
        }
    }
}
