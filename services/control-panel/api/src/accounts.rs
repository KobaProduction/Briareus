//! Typed provider accounts and credentials. Only the API owns this repository.
use briareus_provider_accounts::{
    AccountMutation as ProviderAccountMutation, AccountPublic as ProviderAccountPublic,
    CommitIdentity as ProviderAccountCommitIdentity,
};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{crypto::CredentialCipher, database::Database, policies::CommitIdentity};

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
fn db_error(error: sqlx::Error) -> AccountError {
    if error
        .as_database_error()
        .is_some_and(|e| e.is_unique_violation())
    {
        AccountError::Conflict
    } else {
        AccountError::Storage
    }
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
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || base_url.contains('@') && parsed.authority().contains('@')
    {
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

impl Account {
    fn normalize(
        payload: AccountPayload,
        id: String,
        created_at: NaiveDateTime,
        updated_at: NaiveDateTime,
    ) -> Result<(Self, Zeroizing<String>), AccountError> {
        let alias = normalize_alias(&payload.alias)?;
        let fields = normalize_provider_fields(&payload)?;
        let commit_identity = normalize_commit_identity(payload.provider, payload.commit_identity)?;
        Ok((
            Self {
                id,
                alias,
                provider: payload.provider,
                auth_type: payload.auth_type,
                base_url: fields.base_url,
                external_id: fields.external_id,
                verify_tls: fields.verify_tls,
                ca_cert_pem: fields.ca_cert_pem,
                enabled: payload.enabled,
                created_at,
                updated_at,
                commit_identity,
            },
            payload.credential,
        ))
    }

    fn requires_replacement_credential(&self, prior: &Self) -> bool {
        self.auth_type != prior.auth_type
            || (self.auth_type == AuthType::GithubApp && self.external_id != prior.external_id)
    }

    fn public(&self) -> AccountPublic {
        fn ts(value: NaiveDateTime) -> String {
            let time = value.and_utc();
            time.to_rfc3339_opts(
                if time.timestamp_subsec_micros() == 0 {
                    SecondsFormat::Secs
                } else {
                    SecondsFormat::Micros
                },
                false,
            )
        }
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
            created_at: ts(self.created_at),
            updated_at: ts(self.updated_at),
            commit_identity: self.commit_identity.clone(),
        }
    }
}

type Row = (
    String,
    String,
    String,
    String,
    String,
    bool,
    String,
    bool,
    NaiveDateTime,
    NaiveDateTime,
    String,
    String,
    Option<String>,
    Option<String>,
);
struct Stored {
    account: Account,
    encrypted: String,
    updated_text: String,
}
impl Stored {
    fn from_row(provider: Provider, row: Row) -> Result<Self, AccountError> {
        let (
            id,
            alias,
            auth,
            base_url,
            external_id,
            verify_tls,
            ca_cert_pem,
            enabled,
            created_at,
            updated_at,
            encrypted,
            updated_text,
            commit_name,
            commit_email,
        ) = row;
        let payload = AccountPayload {
            alias,
            provider,
            auth_type: AuthType::parse(&auth)?,
            base_url,
            external_id,
            verify_tls,
            ca_cert_pem,
            enabled,
            credential: Zeroizing::new(String::new()),
            commit_identity: provider.supports_commit_identity().then(|| CommitIdentity {
                name: commit_name.unwrap_or_default(),
                email: commit_email.unwrap_or_default(),
            }),
        };
        let (account, _) = Account::normalize(payload, id, created_at, updated_at)?;
        Ok(Self {
            account,
            encrypted,
            updated_text,
        })
    }
}

// SQL fragments are all compile-time literals. Provider is a closed enum.
// $NNN placeholders are accepted by both SQLx PostgreSQL and SQLite.
macro_rules! external_sql {
    ($provider:expr, $before:literal, $after:literal) => {
        match $provider {
            Provider::Gitlab => concat!($before, "gitlab_accounts", $after),
            Provider::Grafana => concat!($before, "grafana_accounts", $after),
            Provider::Coolify => concat!($before, "coolify_accounts", $after),
            Provider::Signoz => concat!($before, "signoz_accounts", $after),
            Provider::Github => unreachable!("GitHub has distinct columns"),
        }
    };
}
macro_rules! execute {
    ($db:expr,$sql:expr,$($arg:expr),*$(,)?) => {{
        match $db {
            Database::Postgres(p)=>sqlx::query($sql)$(.bind($arg))*.execute(p).await.map(|r|r.rows_affected()),
            Database::Sqlite(p)=>sqlx::query($sql)$(.bind($arg))*.execute(p).await.map(|r|r.rows_affected()),
        }.map_err(db_error)
    }}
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

#[derive(Clone)]
pub struct Accounts {
    db: Database,
    cipher: CredentialCipher,
}
fn now() -> NaiveDateTime {
    let now = Utc::now();
    DateTime::from_timestamp_micros(now.timestamp_micros())
        .expect("valid current time")
        .naive_utc()
}
fn normalize_account_update(
    mut payload: AccountPayload,
    prior: &Stored,
) -> Result<(Account, Zeroizing<String>), AccountError> {
    if payload.commit_identity.is_none() {
        payload.commit_identity = prior.account.commit_identity.clone();
    }
    let updated = now().max(prior.account.updated_at + chrono::Duration::microseconds(1));
    let (account, secret) = Account::normalize(
        payload,
        prior.account.id.clone(),
        prior.account.created_at,
        updated,
    )?;
    if secret.trim().is_empty() && account.requires_replacement_credential(&prior.account) {
        return Err(AccountError::Invalid(
            "new credential required when authentication changes",
        ));
    }
    Ok((account, secret))
}

struct AccountUpdateWrite<'a> {
    account: &'a Account,
    prior_text: &'a str,
    encrypted: Option<&'a str>,
    commit_name: Option<&'a str>,
    commit_email: Option<&'a str>,
}

impl<'a> AccountUpdateWrite<'a> {
    fn new(account: &'a Account, prior_text: &'a str, encrypted: Option<&'a str>) -> Self {
        let identity = account.commit_identity.as_ref();
        Self {
            account,
            prior_text,
            encrypted,
            commit_name: identity
                .filter(|value| !value.name.is_empty())
                .map(|value| value.name.as_str()),
            commit_email: identity
                .filter(|value| !value.email.is_empty())
                .map(|value| value.email.as_str()),
        }
    }
}

impl Accounts {
    pub fn new(db: Database, cipher: CredentialCipher) -> Self {
        Self { db, cipher }
    }

    async fn read(
        &self,
        provider: Provider,
        selector: &str,
        enabled_only: bool,
    ) -> Result<Vec<Stored>, AccountError> {
        let sql = match provider {
            Provider::Github => {
                "SELECT id,alias,auth_type,'https://api.github.com',app_id,TRUE,'',enabled,created_at,updated_at,encrypted_credential,CAST(updated_at AS TEXT),commit_name,commit_email FROM github_accounts WHERE ($1='' OR id=$1 OR alias=$2) AND (enabled OR NOT $3) ORDER BY alias"
            }
            Provider::Gitlab => {
                "SELECT id,alias,auth_type,base_url,'',verify_tls,ca_cert_pem,enabled,created_at,updated_at,encrypted_credential,CAST(updated_at AS TEXT),commit_name,commit_email FROM gitlab_accounts WHERE ($1='' OR id=$1 OR alias=$2) AND (enabled OR NOT $3) ORDER BY alias"
            }
            p => external_sql!(
                p,
                "SELECT id,alias,auth_type,base_url,'',verify_tls,ca_cert_pem,enabled,created_at,updated_at,encrypted_credential,CAST(updated_at AS TEXT),CAST(NULL AS TEXT),CAST(NULL AS TEXT) FROM ",
                " WHERE ($1='' OR id=$1 OR alias=$2) AND (enabled OR NOT $3) ORDER BY alias"
            ),
        };
        let alias = selector.to_ascii_lowercase();
        let rows: Vec<Row> = match &self.db {
            Database::Postgres(p) => {
                sqlx::query_as(sql)
                    .bind(selector)
                    .bind(&alias)
                    .bind(enabled_only)
                    .fetch_all(p)
                    .await
            }
            Database::Sqlite(p) => {
                sqlx::query_as(sql)
                    .bind(selector)
                    .bind(&alias)
                    .bind(enabled_only)
                    .fetch_all(p)
                    .await
            }
        }
        .map_err(db_error)?;
        rows.into_iter()
            .map(|r| Stored::from_row(provider, r))
            .collect()
    }
    async fn get(
        &self,
        provider: Provider,
        selector: &str,
        enabled_only: bool,
    ) -> Result<Stored, AccountError> {
        let selector = selector.trim();
        if selector.is_empty() {
            return Err(AccountError::Invalid("account selector is required"));
        }
        let mut rows = self.read(provider, selector, enabled_only).await?;
        // Never resolve an ambiguous ID/alias collision.
        if rows.len() != 1 {
            return Err(if rows.is_empty() {
                AccountError::NotFound
            } else {
                AccountError::Conflict
            });
        }
        Ok(rows.remove(0))
    }
    pub async fn list(&self, provider: Option<Provider>) -> Result<AccountList, AccountError> {
        let mut accounts = vec![];
        for p in Provider::ALL {
            if provider.is_none_or(|v| v == p) {
                accounts.extend(
                    self.read(p, "", false)
                        .await?
                        .into_iter()
                        .map(|s| s.account.public()),
                );
            }
        }
        Ok(AccountList {
            count: accounts.len(),
            accounts,
        })
    }
    pub async fn resolve(
        &self,
        provider: Provider,
        selector: &str,
    ) -> Result<ResolvedAccount, AccountError> {
        let stored = self.get(provider, selector, true).await?;
        if stored.encrypted.is_empty() {
            return Err(AccountError::NotFound);
        }
        let credential = self
            .cipher
            .decrypt(&stored.encrypted)
            .map_err(|_| AccountError::Credential)?;
        if credential.is_empty() {
            return Err(AccountError::NotFound);
        }
        Ok(ResolvedAccount {
            account: stored.account.public(),
            credential,
        })
    }
    pub async fn public(
        &self,
        provider: Provider,
        selector: &str,
    ) -> Result<AccountPublic, AccountError> {
        Ok(self.get(provider, selector, false).await?.account.public())
    }
    pub async fn candidate(
        &self,
        mut payload: AccountPayload,
        selector: &str,
    ) -> Result<ResolvedAccount, AccountError> {
        let existing = if selector.is_empty() {
            None
        } else {
            Some(self.get(payload.provider, selector, false).await?)
        };
        let now = now();
        let id = existing
            .as_ref()
            .map(|s| s.account.id.clone())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        if payload.commit_identity.is_none() {
            payload.commit_identity = existing
                .as_ref()
                .and_then(|s| s.account.commit_identity.clone());
        }
        let (account, secret) = Account::normalize(payload, id, now, now)?;
        let credential = if secret.trim().is_empty() {
            let existing = existing.ok_or(AccountError::Invalid(
                "credential is required for a new account",
            ))?;
            if account.requires_replacement_credential(&existing.account) {
                return Err(AccountError::Invalid(
                    "new credential required when authentication changes",
                ));
            }
            self.cipher
                .decrypt(&existing.encrypted)
                .map_err(|_| AccountError::Credential)?
        } else {
            Zeroizing::new(secret.trim().to_owned())
        };
        if credential.is_empty() {
            return Err(AccountError::Invalid("credential is required"));
        }
        Ok(ResolvedAccount {
            account: account.public(),
            credential,
        })
    }

    pub async fn create(&self, payload: AccountPayload) -> Result<AccountPublic, AccountError> {
        let now = now();
        let (a, secret) = Account::normalize(payload, Uuid::new_v4().to_string(), now, now)?;
        let secret = secret.trim();
        if secret.is_empty() {
            return Err(AccountError::Invalid("credential is required"));
        }
        let encrypted = self.cipher.encrypt(secret);
        let identity = a.commit_identity.as_ref();
        let name = identity
            .filter(|i| !i.name.is_empty())
            .map(|i| i.name.as_str());
        let email = identity
            .filter(|i| !i.email.is_empty())
            .map(|i| i.email.as_str());
        if a.provider == Provider::Github {
            execute!(
                &self.db,
                "INSERT INTO github_accounts (id,alias,auth_type,app_id,enabled,encrypted_credential,created_at,updated_at,commit_name,commit_email) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
                &a.id,
                &a.alias,
                a.auth_type.as_str(),
                &a.external_id,
                a.enabled,
                &encrypted,
                a.created_at,
                a.updated_at,
                name,
                email
            )?;
        } else if a.provider == Provider::Gitlab {
            execute!(
                &self.db,
                "INSERT INTO gitlab_accounts (id,alias,auth_type,base_url,verify_tls,ca_cert_pem,enabled,encrypted_credential,created_at,updated_at,commit_name,commit_email) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
                &a.id,
                &a.alias,
                a.auth_type.as_str(),
                &a.base_url,
                a.verify_tls,
                &a.ca_cert_pem,
                a.enabled,
                &encrypted,
                a.created_at,
                a.updated_at,
                name,
                email
            )?;
        } else {
            let sql = external_sql!(
                a.provider,
                "INSERT INTO ",
                " (id,alias,auth_type,base_url,verify_tls,ca_cert_pem,enabled,encrypted_credential,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)"
            );
            execute!(
                &self.db,
                sql,
                &a.id,
                &a.alias,
                a.auth_type.as_str(),
                &a.base_url,
                a.verify_tls,
                &a.ca_cert_pem,
                a.enabled,
                &encrypted,
                a.created_at,
                a.updated_at
            )?;
        }
        Ok(a.public())
    }
    async fn update_github_row(&self, write: &AccountUpdateWrite<'_>) -> Result<u64, AccountError> {
        let account = write.account;
        execute!(
            &self.db,
            "UPDATE github_accounts SET alias=$1,auth_type=$2,app_id=$3,enabled=$4,encrypted_credential=COALESCE($5,encrypted_credential),updated_at=$6,commit_name=$9,commit_email=$10 WHERE id=$7 AND CAST(updated_at AS TEXT)=$8",
            &account.alias,
            account.auth_type.as_str(),
            &account.external_id,
            account.enabled,
            write.encrypted,
            account.updated_at,
            &account.id,
            write.prior_text,
            write.commit_name,
            write.commit_email
        )
    }

    async fn update_gitlab_row(&self, write: &AccountUpdateWrite<'_>) -> Result<u64, AccountError> {
        let account = write.account;
        execute!(
            &self.db,
            "UPDATE gitlab_accounts SET alias=$1,auth_type=$2,base_url=$3,verify_tls=$4,ca_cert_pem=$5,enabled=$6,encrypted_credential=COALESCE($7,encrypted_credential),updated_at=$8,commit_name=$11,commit_email=$12 WHERE id=$9 AND CAST(updated_at AS TEXT)=$10",
            &account.alias,
            account.auth_type.as_str(),
            &account.base_url,
            account.verify_tls,
            &account.ca_cert_pem,
            account.enabled,
            write.encrypted,
            account.updated_at,
            &account.id,
            write.prior_text,
            write.commit_name,
            write.commit_email
        )
    }

    async fn update_external_row(
        &self,
        provider: Provider,
        write: &AccountUpdateWrite<'_>,
    ) -> Result<u64, AccountError> {
        let account = write.account;
        let sql = external_sql!(
            provider,
            "UPDATE ",
            " SET alias=$1,auth_type=$2,base_url=$3,verify_tls=$4,ca_cert_pem=$5,enabled=$6,encrypted_credential=COALESCE($7,encrypted_credential),updated_at=$8 WHERE id=$9 AND CAST(updated_at AS TEXT)=$10"
        );
        execute!(
            &self.db,
            sql,
            &account.alias,
            account.auth_type.as_str(),
            &account.base_url,
            account.verify_tls,
            &account.ca_cert_pem,
            account.enabled,
            write.encrypted,
            account.updated_at,
            &account.id,
            write.prior_text
        )
    }

    async fn persist_update(
        &self,
        provider: Provider,
        write: &AccountUpdateWrite<'_>,
    ) -> Result<(), AccountError> {
        let changed = match provider {
            Provider::Github => self.update_github_row(write).await?,
            Provider::Gitlab => self.update_gitlab_row(write).await?,
            Provider::Signoz | Provider::Coolify | Provider::Grafana => {
                self.update_external_row(provider, write).await?
            }
        };
        if changed != 1 {
            return Err(AccountError::Conflict);
        }
        Ok(())
    }

    pub async fn update(
        &self,
        provider: Provider,
        selector: &str,
        payload: AccountPayload,
        expected: Option<NaiveDateTime>,
    ) -> Result<AccountPublic, AccountError> {
        if payload.provider != provider {
            return Err(AccountError::Invalid("provider cannot be changed"));
        }
        let prior = self.get(provider, selector, false).await?;
        if expected.is_some_and(|value| value != prior.account.updated_at) {
            return Err(AccountError::Conflict);
        }
        let (account, secret) = normalize_account_update(payload, &prior)?;
        let encrypted = (!secret.trim().is_empty()).then(|| self.cipher.encrypt(secret.trim()));
        let write = AccountUpdateWrite::new(&account, &prior.updated_text, encrypted.as_deref());
        self.persist_update(provider, &write).await?;
        Ok(account.public())
    }
    pub async fn sync_authenticated_github(
        &self,
        token: Zeroizing<String>,
    ) -> Result<AccountPublic, AccountError> {
        if token.trim().is_empty() {
            return Err(AccountError::Invalid("credential is required"));
        }
        let existing = match self.get(Provider::Github, "authenticated", false).await {
            Ok(value) => Some(value),
            Err(AccountError::NotFound) => None,
            Err(error) => return Err(error),
        };
        if existing
            .as_ref()
            .is_some_and(|s| s.account.auth_type != AuthType::GithubToken)
        {
            return Err(AccountError::Conflict);
        }
        let payload = AccountPayload {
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
        };
        match existing {
            Some(value) => {
                self.update(
                    Provider::Github,
                    &value.account.id,
                    payload,
                    Some(value.account.updated_at),
                )
                .await
            }
            None => self.create(payload).await,
        }
    }

    pub async fn delete(&self, provider: Provider, selector: &str) -> Result<String, AccountError> {
        let prior = self.get(provider, selector, false).await?;
        let sql = if provider == Provider::Github {
            "DELETE FROM github_accounts WHERE id=$1 AND CAST(updated_at AS TEXT)=$2"
        } else {
            external_sql!(
                provider,
                "DELETE FROM ",
                " WHERE id=$1 AND CAST(updated_at AS TEXT)=$2"
            )
        };
        let count = execute!(&self.db, sql, &prior.account.id, &prior.updated_text)?;
        if count != 1 {
            return Err(AccountError::Conflict);
        }
        Ok(prior.account.id)
    }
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

    #[test]
    fn owner_updates_preserve_immutable_identity_and_require_credential_on_auth_change() {
        let created = provider_account_mutation(github("fixture-token"), None).unwrap();
        assert_eq!(created.public.revision, 1);
        assert!(created.expected_revision.is_none());
        assert_eq!(created.public.base_url, "https://api.github.com");
        assert_eq!(
            created.credential.as_deref().map(String::as_str),
            Some("fixture-token")
        );

        let existing = ProviderAccountPublic {
            updated_at: "2026-12-05T05:28:09.054428Z".into(),
            created_at: "2026-12-05T05:26:33.617033Z".into(),
            revision: 1,
            commit_identity: Some(ProviderAccountCommitIdentity {
                name: "Fixture User".into(),
                email: "fixture@example.test".into(),
                account_id: Some(created.public.id.clone()),
            }),
            ..created.public
        };

        let unchanged = provider_account_mutation(github(""), Some(&existing)).unwrap();
        assert_eq!(unchanged.expected_revision, Some(1));
        assert_eq!(unchanged.public.revision, 2);
        assert_eq!(unchanged.public.id, existing.id);
        assert_eq!(unchanged.public.created_at, existing.created_at);
        assert!(unchanged.credential.is_none());
        assert_eq!(
            unchanged
                .public
                .commit_identity
                .as_ref()
                .map(|x| x.name.as_str()),
            Some("Fixture User")
        );
        assert_eq!(
            unchanged
                .public
                .commit_identity
                .as_ref()
                .and_then(|x| x.account_id.as_deref()),
            Some(existing.id.as_str())
        );

        let mut changed = github("");
        changed.auth_type = AuthType::GithubApp;
        changed.external_id = "123".into();
        assert!(matches!(
            provider_account_mutation(changed, Some(&existing)),
            Err(AccountError::Invalid(_))
        ));
    }
}
