//! Typed Control Panel account contracts; runtime provider authority remains with Hands.
mod owner_mutation;
#[cfg(test)]
mod owner_mutation_tests;
pub(crate) use owner_mutation::provider_account_mutation;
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
    Waylane,
    Github,
    Gitlab,
    Grafana,
    Signoz,
}

impl Provider {
    pub fn supports_commit_identity(self) -> bool {
        matches!(self, Self::Github | Self::Gitlab)
    }

    pub const ALL: [Self; 6] = [
        Self::Coolify,
        Self::Waylane,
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
    WaylaneApiKey,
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
            Self::WaylaneApiKey => "waylane_api_key",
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
            Self::WaylaneApiKey,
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
        "waylane" => Ok(Provider::Waylane),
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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unavailable_providers: Vec<Provider>,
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
        Provider::Waylane => auth_type == AuthType::WaylaneApiKey,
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

fn set_waylane_fields(
    fields: &mut NormalizedProviderFields,
    external_id: &str,
) -> Result<(), AccountError> {
    let url = url::Url::parse(&fields.base_url)
        .map_err(|_| AccountError::Invalid("invalid WayLane origin"))?;
    if !fields.verify_tls || url.scheme() != "https" || url.path() != "/" {
        return Err(AccountError::Invalid(
            "WayLane requires an HTTPS origin and TLS verification",
        ));
    }
    if !external_id.is_empty() {
        fields.external_id = Uuid::parse_str(external_id)
            .map_err(|_| AccountError::Invalid("invalid WayLane subscription UUID"))?
            .to_string();
    }
    Ok(())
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
        return github_provider_fields(payload.auth_type, external_id);
    }
    let mut fields =
        external_provider_fields(payload.provider, base_url, payload.verify_tls, ca_cert_pem)?;
    if payload.provider == Provider::Waylane {
        set_waylane_fields(&mut fields, &external_id)?;
    }
    Ok(fields)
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

fn now() -> NaiveDateTime {
    let now = Utc::now();
    DateTime::from_timestamp_micros(now.timestamp_micros())
        .expect("valid current time")
        .naive_utc()
}
