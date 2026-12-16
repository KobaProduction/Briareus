//! SQLx account repository and explicitly revisioned storage operations.
use super::*;
use crate::{crypto::CredentialCipher, database::Database};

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
// The only positional representation of the fixed, fourteen-column SQL projection.
// Map it into named storage fields before constructing any domain value.
struct AccountReadRow {
    id: String,
    alias: String,
    auth_type: String,
    base_url: String,
    external_id: String,
    verify_tls: bool,
    ca_cert_pem: String,
    enabled: bool,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
    encrypted: String,
    updated_text: String,
    commit_name: Option<String>,
    commit_email: Option<String>,
}

impl From<Row> for AccountReadRow {
    fn from(row: Row) -> Self {
        Self {
            id: row.0,
            alias: row.1,
            auth_type: row.2,
            base_url: row.3,
            external_id: row.4,
            verify_tls: row.5,
            ca_cert_pem: row.6,
            enabled: row.7,
            created_at: row.8,
            updated_at: row.9,
            encrypted: row.10,
            updated_text: row.11,
            commit_name: row.12,
            commit_email: row.13,
        }
    }
}

impl AccountReadRow {
    fn payload(&self, provider: Provider) -> Result<AccountPayload, AccountError> {
        Ok(AccountPayload {
            alias: self.alias.clone(),
            provider,
            auth_type: AuthType::parse(&self.auth_type)?,
            base_url: self.base_url.clone(),
            external_id: self.external_id.clone(),
            verify_tls: self.verify_tls,
            ca_cert_pem: self.ca_cert_pem.clone(),
            enabled: self.enabled,
            credential: Zeroizing::new(String::new()),
            commit_identity: provider.supports_commit_identity().then(|| CommitIdentity {
                name: self.commit_name.clone().unwrap_or_default(),
                email: self.commit_email.clone().unwrap_or_default(),
            }),
        })
    }
}

struct Stored {
    account: Account,
    encrypted: String,
    updated_text: String,
}

impl Stored {
    fn from_row(provider: Provider, row: Row) -> Result<Self, AccountError> {
        let row = AccountReadRow::from(row);
        let payload = row.payload(provider)?;
        let (account, _) = Account::normalize(payload, row.id, row.created_at, row.updated_at)?;
        Ok(Self {
            account,
            encrypted: row.encrypted,
            updated_text: row.updated_text,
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

#[derive(Clone)]
pub struct Accounts {
    db: Database,
    cipher: CredentialCipher,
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

#[derive(Clone, Copy)]
enum AccountVisibility {
    All,
    Enabled,
}

impl AccountVisibility {
    fn enabled_only(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

fn account_read_sql(provider: Provider) -> &'static str {
    match provider {
        Provider::Github => {
            "SELECT id,alias,auth_type,'https://api.github.com',app_id,TRUE,'',enabled,created_at,updated_at,encrypted_credential,CAST(updated_at AS TEXT),commit_name,commit_email FROM github_accounts WHERE ($1='' OR id=$1 OR alias=$2) AND (enabled OR NOT $3) ORDER BY alias"
        }
        Provider::Gitlab => {
            "SELECT id,alias,auth_type,base_url,'',verify_tls,ca_cert_pem,enabled,created_at,updated_at,encrypted_credential,CAST(updated_at AS TEXT),commit_name,commit_email FROM gitlab_accounts WHERE ($1='' OR id=$1 OR alias=$2) AND (enabled OR NOT $3) ORDER BY alias"
        }
        provider => external_sql!(
            provider,
            "SELECT id,alias,auth_type,base_url,'',verify_tls,ca_cert_pem,enabled,created_at,updated_at,encrypted_credential,CAST(updated_at AS TEXT),CAST(NULL AS TEXT),CAST(NULL AS TEXT) FROM ",
            " WHERE ($1='' OR id=$1 OR alias=$2) AND (enabled OR NOT $3) ORDER BY alias"
        ),
    }
}

fn commit_fields(account: &Account) -> (Option<&str>, Option<&str>) {
    let identity = account
        .commit_identity
        .as_ref()
        .filter(|i| !i.name.is_empty());
    (
        identity.map(|i| i.name.as_str()),
        identity.map(|i| i.email.as_str()),
    )
}

fn insert_external_sql(provider: Provider) -> &'static str {
    external_sql!(
        provider,
        "INSERT INTO ",
        " (id,alias,auth_type,base_url,verify_tls,ca_cert_pem,enabled,encrypted_credential,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)"
    )
}

fn update_external_sql(provider: Provider) -> &'static str {
    external_sql!(
        provider,
        "UPDATE ",
        " SET alias=$1,auth_type=$2,base_url=$3,verify_tls=$4,ca_cert_pem=$5,enabled=$6,encrypted_credential=COALESCE($7,encrypted_credential),updated_at=$8 WHERE id=$9 AND CAST(updated_at AS TEXT)=$10"
    )
}

async fn postgres_account_rows(
    pool: &sqlx::PgPool,
    sql: &'static str,
    selector: &str,
    alias: &str,
    enabled_only: bool,
) -> Result<Vec<Row>, sqlx::Error> {
    sqlx::query_as(sql)
        .bind(selector)
        .bind(alias)
        .bind(enabled_only)
        .fetch_all(pool)
        .await
}

async fn sqlite_account_rows(
    pool: &sqlx::SqlitePool,
    sql: &'static str,
    selector: &str,
    alias: &str,
    enabled_only: bool,
) -> Result<Vec<Row>, sqlx::Error> {
    sqlx::query_as(sql)
        .bind(selector)
        .bind(alias)
        .bind(enabled_only)
        .fetch_all(pool)
        .await
}

impl Accounts {
    pub fn new(db: Database, cipher: CredentialCipher) -> Self {
        Self { db, cipher }
    }

    async fn fetch_rows(
        &self,
        sql: &'static str,
        selector: &str,
        visibility: AccountVisibility,
    ) -> Result<Vec<Row>, AccountError> {
        let alias = selector.to_ascii_lowercase();
        let enabled_only = visibility.enabled_only();
        let result = match &self.db {
            Database::Postgres(pool) => {
                postgres_account_rows(pool, sql, selector, &alias, enabled_only).await
            }
            Database::Sqlite(pool) => {
                sqlite_account_rows(pool, sql, selector, &alias, enabled_only).await
            }
        };
        result.map_err(db_error)
    }

    async fn read(
        &self,
        provider: Provider,
        selector: &str,
        visibility: AccountVisibility,
    ) -> Result<Vec<Stored>, AccountError> {
        let rows = self
            .fetch_rows(account_read_sql(provider), selector, visibility)
            .await?;
        rows.into_iter()
            .map(|row| Stored::from_row(provider, row))
            .collect()
    }
    async fn get(
        &self,
        provider: Provider,
        selector: &str,
        visibility: AccountVisibility,
    ) -> Result<Stored, AccountError> {
        let selector = selector.trim();
        if selector.is_empty() {
            return Err(AccountError::Invalid("account selector is required"));
        }
        let mut rows = self.read(provider, selector, visibility).await?;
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
                    self.read(p, "", AccountVisibility::All)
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
        let stored = self
            .get(provider, selector, AccountVisibility::Enabled)
            .await?;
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
        Ok(self
            .get(provider, selector, AccountVisibility::All)
            .await?
            .account
            .public())
    }
    fn candidate_identity(
        mut payload: AccountPayload,
        existing: &Option<Stored>,
    ) -> AccountPayload {
        if payload.commit_identity.is_none() {
            payload.commit_identity = existing
                .as_ref()
                .and_then(|stored| stored.account.commit_identity.clone());
        }
        payload
    }

    fn inherited_credential(
        &self,
        account: &Account,
        existing: Stored,
    ) -> Result<Zeroizing<String>, AccountError> {
        if account.requires_replacement_credential(&existing.account) {
            return Err(AccountError::Invalid(
                "new credential required when authentication changes",
            ));
        }
        self.cipher
            .decrypt(&existing.encrypted)
            .map_err(|_| AccountError::Credential)
    }

    fn candidate_secret(
        &self,
        account: &Account,
        provided: Zeroizing<String>,
        existing: Option<Stored>,
    ) -> Result<Zeroizing<String>, AccountError> {
        let credential = if provided.trim().is_empty() {
            let existing = existing.ok_or(AccountError::Invalid(
                "credential is required for a new account",
            ))?;
            self.inherited_credential(account, existing)?
        } else {
            Zeroizing::new(provided.trim().to_owned())
        };
        if credential.is_empty() {
            return Err(AccountError::Invalid("credential is required"));
        }
        Ok(credential)
    }

    async fn existing_candidate(
        &self,
        provider: Provider,
        selector: &str,
    ) -> Result<Option<Stored>, AccountError> {
        if selector.is_empty() {
            return Ok(None);
        }
        self.get(provider, selector, AccountVisibility::All)
            .await
            .map(Some)
    }

    pub async fn candidate(
        &self,
        payload: AccountPayload,
        selector: &str,
    ) -> Result<ResolvedAccount, AccountError> {
        let existing = self.existing_candidate(payload.provider, selector).await?;
        let id = existing
            .as_ref()
            .map(|s| s.account.id.clone())
            .unwrap_or_else(|| Uuid::new_v4().to_string());
        let payload = Self::candidate_identity(payload, &existing);
        let now = now();
        let (account, provided) = Account::normalize(payload, id, now, now)?;
        let credential = self.candidate_secret(&account, provided, existing)?;
        Ok(ResolvedAccount {
            account: account.public(),
            credential,
        })
    }

    async fn insert_github(&self, account: &Account, encrypted: &str) -> Result<(), AccountError> {
        let (name, email) = commit_fields(account);
        execute!(
            &self.db,
            "INSERT INTO github_accounts (id,alias,auth_type,app_id,enabled,encrypted_credential,created_at,updated_at,commit_name,commit_email) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            &account.id,
            &account.alias,
            account.auth_type.as_str(),
            &account.external_id,
            account.enabled,
            encrypted,
            account.created_at,
            account.updated_at,
            name,
            email
        )?;
        Ok(())
    }

    async fn insert_gitlab(&self, account: &Account, encrypted: &str) -> Result<(), AccountError> {
        let (name, email) = commit_fields(account);
        execute!(
            &self.db,
            "INSERT INTO gitlab_accounts (id,alias,auth_type,base_url,verify_tls,ca_cert_pem,enabled,encrypted_credential,created_at,updated_at,commit_name,commit_email) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
            &account.id,
            &account.alias,
            account.auth_type.as_str(),
            &account.base_url,
            account.verify_tls,
            &account.ca_cert_pem,
            account.enabled,
            encrypted,
            account.created_at,
            account.updated_at,
            name,
            email
        )?;
        Ok(())
    }

    async fn insert_external(
        &self,
        account: &Account,
        encrypted: &str,
    ) -> Result<(), AccountError> {
        let sql = insert_external_sql(account.provider);
        execute!(
            &self.db,
            sql,
            &account.id,
            &account.alias,
            account.auth_type.as_str(),
            &account.base_url,
            account.verify_tls,
            &account.ca_cert_pem,
            account.enabled,
            encrypted,
            account.created_at,
            account.updated_at
        )?;
        Ok(())
    }

    async fn persist_create(&self, account: &Account, encrypted: &str) -> Result<(), AccountError> {
        match account.provider {
            Provider::Github => self.insert_github(account, encrypted).await,
            Provider::Gitlab => self.insert_gitlab(account, encrypted).await,
            Provider::Signoz | Provider::Coolify | Provider::Grafana => {
                self.insert_external(account, encrypted).await
            }
        }
    }

    pub async fn create(&self, payload: AccountPayload) -> Result<AccountPublic, AccountError> {
        let now = now();
        let (account, secret) = Account::normalize(payload, Uuid::new_v4().to_string(), now, now)?;
        if secret.trim().is_empty() {
            return Err(AccountError::Invalid("credential is required"));
        }
        let encrypted = self.cipher.encrypt(secret.trim());
        self.persist_create(&account, &encrypted).await?;
        Ok(account.public())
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
        let sql = update_external_sql(provider);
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
        let prior = self.get(provider, selector, AccountVisibility::All).await?;
        if expected.is_some_and(|value| value != prior.account.updated_at) {
            return Err(AccountError::Conflict);
        }
        let (account, secret) = normalize_account_update(payload, &prior)?;
        let encrypted = (!secret.trim().is_empty()).then(|| self.cipher.encrypt(secret.trim()));
        let write = AccountUpdateWrite::new(&account, &prior.updated_text, encrypted.as_deref());
        self.persist_update(provider, &write).await?;
        Ok(account.public())
    }
    async fn existing_authenticated_github(&self) -> Result<Option<Stored>, AccountError> {
        let existing = match self
            .get(Provider::Github, "authenticated", AccountVisibility::All)
            .await
        {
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
        Ok(existing)
    }

    pub async fn sync_authenticated_github(
        &self,
        token: Zeroizing<String>,
    ) -> Result<AccountPublic, AccountError> {
        if token.trim().is_empty() {
            return Err(AccountError::Invalid("credential is required"));
        }
        let existing = self.existing_authenticated_github().await?;
        let payload = AccountPayload::authenticated_github(token);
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
        let prior = self.get(provider, selector, AccountVisibility::All).await?;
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
