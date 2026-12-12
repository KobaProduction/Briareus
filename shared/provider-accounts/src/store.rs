//! All operational reads use one owner-local PostgreSQL schema. This module
//! deliberately has no Panel URL, cache, external admin DB access or fallback.
use crate::model::{
    AccountMutation, AccountPublic, CredentialCipher, GitRuntimePolicy, ImportAccount,
    ProviderAccountError, ProviderHand, RevisionedAccount, SignozRuntimePolicy,
};
use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Row, Transaction, postgres::PgRow};

const ACCOUNT_ACTIVATION_QUERY: &str =
    "SELECT active,generation FROM account_ownership_state WHERE id=1";
const ACCOUNT_BY_SELECTOR_QUERY: &str = "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts WHERE id=$1 OR alias=$1";
const ORDERED_PROVIDER_ACCOUNTS_QUERY: &str = "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts ORDER BY id";

#[derive(Clone)]
pub struct ProviderAccountStore {
    pool: PgPool,
    cipher: CredentialCipher,
    owner: ProviderHand,
}

struct ProviderAccountRow {
    id: String,
    alias: String,
    revision: i64,
    enabled: bool,
    public_json: String,
    encrypted_credential: String,
}
impl<'r> FromRow<'r, PgRow> for ProviderAccountRow {
    fn from_row(row: &'r PgRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            id: row.try_get("id")?,
            alias: row.try_get("alias")?,
            revision: row.try_get("revision")?,
            enabled: row.try_get("enabled")?,
            public_json: row.try_get("public_json")?,
            encrypted_credential: row.try_get("encrypted_credential")?,
        })
    }
}
impl ProviderAccountRow {
    fn public(&self, owner: ProviderHand) -> Result<AccountPublic, ProviderAccountError> {
        let p: AccountPublic =
            serde_json::from_str(&self.public_json).map_err(|_| ProviderAccountError::Storage)?;
        if p.id != self.id
            || p.alias != self.alias
            || p.revision != self.revision
            || p.enabled != self.enabled
            || p.provider != owner.provider()
        {
            return Err(ProviderAccountError::Storage);
        }
        // Never trust stored JSON solely because its redundant ID fields match.
        // The provider, authentication type, endpoint and TLS constraints still
        // apply to records that were valid at import but later tampered with.
        p.validate(owner)
            .map_err(|_| ProviderAccountError::Storage)?;
        Ok(p)
    }
}

/// A single parameterized insert for both staged transfer and owner CAS writes.
/// The caller classifies SQL and serialization errors according to its contract.
async fn insert_account_record(
    tx: &mut Transaction<'_, Postgres>,
    public: &AccountPublic,
    public_json: &str,
    encrypted: String,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO owner_accounts(id,alias,revision,enabled,public_json,encrypted_credential) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(&public.id)
        .bind(&public.alias)
        .bind(public.revision)
        .bind(public.enabled)
        .bind(public_json)
        .bind(encrypted)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Fetch the unique account under a row lock while the owner-state lock is held.
async fn locked_account(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
) -> Result<Option<ProviderAccountRow>, ProviderAccountError> {
    sqlx::query_as(
        "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts WHERE id=$1 FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(Into::into)
}

async fn ensure_unique_selector(
    tx: &mut Transaction<'_, Postgres>,
    account: &AccountPublic,
) -> Result<(), ProviderAccountError> {
    let collision: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM owner_accounts WHERE (id=$1 OR alias=$1 OR alias=$2) AND id<>$2)",
    )
    .bind(&account.alias)
    .bind(&account.id)
    .fetch_one(&mut **tx)
    .await?;
    if collision {
        return Err(ProviderAccountError::Conflict);
    }
    Ok(())
}

/// A single locking read of the owner's activation fence for all transactions.
async fn locked_ownership_state(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(bool, i64), ProviderAccountError> {
    sqlx::query_as("SELECT active,generation FROM account_ownership_state WHERE id=1 FOR UPDATE")
        .fetch_one(&mut **tx)
        .await
        .map_err(Into::into)
}

fn provider_schema_ddl(owner: ProviderHand) -> &'static str {
    match owner {
        ProviderHand::Coolify => "CREATE SCHEMA IF NOT EXISTS coolify_hand",
        ProviderHand::Github => "CREATE SCHEMA IF NOT EXISTS github_hand",
        ProviderHand::Gitlab => "CREATE SCHEMA IF NOT EXISTS gitlab_hand",
        ProviderHand::Grafana => "CREATE SCHEMA IF NOT EXISTS grafana_hand",
        ProviderHand::Signoz => "CREATE SCHEMA IF NOT EXISTS signoz_hand",
    }
}

fn provider_schema_search_path(owner: ProviderHand) -> &'static str {
    match owner {
        ProviderHand::Coolify => "SET LOCAL search_path TO coolify_hand",
        ProviderHand::Github => "SET LOCAL search_path TO github_hand",
        ProviderHand::Gitlab => "SET LOCAL search_path TO gitlab_hand",
        ProviderHand::Grafana => "SET LOCAL search_path TO grafana_hand",
        ProviderHand::Signoz => "SET LOCAL search_path TO signoz_hand",
    }
}

/// Each closed owner identity resolves to two static schema statements.
fn schema_statements(owner: ProviderHand) -> (&'static str, &'static str) {
    (
        provider_schema_ddl(owner),
        provider_schema_search_path(owner),
    )
}

async fn validate_prepared_schema(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), ProviderAccountError> {
    let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM account_schema_version")
        .fetch_all(&mut **tx)
        .await?;
    if versions.as_slice() != [1] {
        return Err(ProviderAccountError::Storage);
    }
    let states: Vec<(bool, i64)> =
        sqlx::query_as("SELECT active,generation FROM account_ownership_state WHERE id=1")
            .fetch_all(&mut **tx)
            .await?;
    if states.len() != 1 || states[0].1 < 0 {
        return Err(ProviderAccountError::Storage);
    }
    Ok(())
}

/// A missing secret/configuration value must never select an implicit backend.
fn required_env(key: &str) -> Result<String, ProviderAccountError> {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or(ProviderAccountError::Credential)
}

fn configured_postgres_port() -> Result<u16, ProviderAccountError> {
    let port = required_env("POSTGRES_PORT")?
        .parse::<u16>()
        .map_err(|_| ProviderAccountError::Invalid)?;
    if port == 0 {
        return Err(ProviderAccountError::Invalid);
    }
    Ok(port)
}

fn owner_connect_options(
    owner: ProviderHand,
) -> Result<sqlx::postgres::PgConnectOptions, ProviderAccountError> {
    use sqlx::postgres::PgConnectOptions;
    use zeroize::Zeroizing;

    let password = Zeroizing::new(required_env("POSTGRES_PASSWORD")?);
    let username = required_env("POSTGRES_USERNAME")?;
    let database = required_env("POSTGRES_DATABASE")?;
    let host = required_env("POSTGRES_HOST")?;
    let port = configured_postgres_port()?;
    Ok(PgConnectOptions::new_without_pgpass()
        .host(&host)
        .port(port)
        .username(&username)
        .password(&password)
        .database(&database)
        .options([("search_path", owner.schema())]))
}

fn require_one_write(result: sqlx::postgres::PgQueryResult) -> Result<(), ProviderAccountError> {
    if result.rows_affected() == 1 {
        Ok(())
    } else {
        Err(ProviderAccountError::Conflict)
    }
}

async fn staged_overlap(
    tx: &mut Transaction<'_, Postgres>,
    account: &AccountPublic,
) -> Result<Option<ProviderAccountRow>, ProviderAccountError> {
    unique_match(
        sqlx::query_as::<_, ProviderAccountRow>(
            "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts WHERE id=$1 OR alias=$1 OR id=$2 OR alias=$2",
        )
        .bind(&account.id)
        .bind(&account.alias)
        .fetch_all(&mut **tx)
        .await?,
    )
}

async fn reject_ambiguous_aliases(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<(), ProviderAccountError> {
    let ambiguous: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM owner_accounts a JOIN owner_accounts b ON a.id=b.alias AND a.id<>b.id)",
    )
    .fetch_one(&mut **tx)
    .await?;
    if ambiguous {
        Err(ProviderAccountError::Conflict)
    } else {
        Ok(())
    }
}

fn require_matching_revision(
    input: &AccountMutation,
    previous: &AccountPublic,
) -> Result<(), ProviderAccountError> {
    if input.expected_revision != Some(previous.revision)
        || input.public.revision != previous.revision + 1
        || input.public.created_at != previous.created_at
    {
        return Err(ProviderAccountError::Conflict);
    }
    Ok(())
}

fn active_account_revision<'a>(
    accounts: &'a [AccountPublic],
    id: &str,
) -> Result<&'a str, ProviderAccountError> {
    accounts
        .iter()
        .find(|a| a.id == id && a.enabled)
        .map(|a| a.updated_at.as_str())
        .ok_or(ProviderAccountError::Unavailable)
}
impl ProviderAccountStore {
    /// This pool MUST have the exact search_path returned by ProviderHand::schema.
    /// No implicit schema creation or Panel fallback happens here.
    pub async fn new(
        pool: PgPool,
        owner: ProviderHand,
        encryption_key: &str,
    ) -> Result<Self, ProviderAccountError> {
        let store = Self {
            pool,
            owner,
            cipher: CredentialCipher::new(encryption_key)?,
        };
        store.ensure_schema_search_path().await?;
        store.require_schema().await?;
        Ok(store)
    }

    /// Runtime connects directly to its fixed owner-local PostgreSQL schema.
    /// Missing owner keys or schema are fatal; no Panel/SQLite fallback exists.
    pub async fn from_env(owner: ProviderHand) -> Result<Self, ProviderAccountError> {
        use sqlx::postgres::PgPoolOptions;
        use std::time::Duration;
        use zeroize::Zeroizing;

        let key = Zeroizing::new(required_env("BRIAREUS_ENCRYPTION_KEY")?);
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(8))
            .connect_with(owner_connect_options(owner)?)
            .await
            .map_err(|_| ProviderAccountError::Storage)?;
        Self::new(pool, owner, &key).await
    }

    async fn ensure_schema_search_path(&self) -> Result<(), ProviderAccountError> {
        let path: String = sqlx::query_scalar("SHOW search_path")
            .fetch_one(&self.pool)
            .await?;
        if path != self.owner.schema() {
            return Err(ProviderAccountError::Storage);
        }
        Ok(())
    }

    async fn require_schema(&self) -> Result<(), ProviderAccountError> {
        let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM account_schema_version")
            .fetch_all(&self.pool)
            .await?;
        if versions.as_slice() != [1] {
            return Err(ProviderAccountError::Storage);
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM account_ownership_state")
            .fetch_one(&self.pool)
            .await?;
        if count != 1 {
            return Err(ProviderAccountError::Storage);
        }
        let _: i64 = sqlx::query_scalar("SELECT count(*) FROM owner_accounts")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    /// Explicit, locked one-time migration preparation, never a Hand startup
    /// fallback. Only the provisioner needs schema CREATE privileges.
    pub async fn prepare_empty(
        pool: &PgPool,
        owner: ProviderHand,
    ) -> Result<(), ProviderAccountError> {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1,$2)")
            .bind(1_831_647_271i32)
            .bind(owner.lock_suffix())
            .execute(&mut *tx)
            .await?;
        let (create, use_schema) = schema_statements(owner);
        sqlx::raw_sql(create).execute(&mut *tx).await?;
        sqlx::raw_sql(use_schema).execute(&mut *tx).await?;
        sqlx::raw_sql(include_str!("schema_postgres.sql"))
            .execute(&mut *tx)
            .await?;
        validate_prepared_schema(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The closed provider identity required by the owner HTTP Host boundary.
    pub fn provider_hand(&self) -> ProviderHand {
        self.owner
    }

    /// Live GitHub/GitLab enforcement reads its own durable policy, not the
    /// optional Control Panel. No policy row means fail closed, never defaults.
    pub async fn git_policy(&self) -> Result<GitRuntimePolicy, ProviderAccountError> {
        if !matches!(self.owner, ProviderHand::Github | ProviderHand::Gitlab) {
            return Err(ProviderAccountError::Invalid);
        }
        self.require_active().await?;
        let (revision, local_first_guidance, local_git_transport_enabled, remote_source_mutations_enabled): (i64, bool, bool, bool) =
            sqlx::query_as("SELECT revision,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled FROM git_runtime_policy WHERE id=1")
                .fetch_one(&self.pool)
                .await?;
        let value = GitRuntimePolicy {
            revision,
            local_first_guidance,
            local_git_transport_enabled,
            remote_source_mutations_enabled,
        };
        value.validate()?;
        Ok(value)
    }

    async fn persist_git_policy(
        tx: &mut Transaction<'_, Postgres>,
        expected_revision: i64,
        policy: &GitRuntimePolicy,
    ) -> Result<(), ProviderAccountError> {
        let updated = sqlx::query("UPDATE git_runtime_policy SET revision=$1,local_first_guidance=$2,local_git_transport_enabled=$3,remote_source_mutations_enabled=$4 WHERE id=1 AND revision=$5")
            .bind(policy.revision)
            .bind(policy.local_first_guidance)
            .bind(policy.local_git_transport_enabled)
            .bind(policy.remote_source_mutations_enabled)
            .bind(expected_revision)
            .execute(&mut **tx)
            .await?;
        require_one_write(updated)
    }

    async fn persist_signoz_policy(
        tx: &mut Transaction<'_, Postgres>,
        expected_revision: i32,
        policy: &SignozRuntimePolicy,
        grants_json: String,
    ) -> Result<(), ProviderAccountError> {
        let updated = sqlx::query(
            "UPDATE signoz_alert_policy SET grants_json=$1,revision=$2 WHERE id=1 AND revision=$3",
        )
        .bind(grants_json)
        .bind(policy.revision)
        .bind(expected_revision)
        .execute(&mut **tx)
        .await?;
        require_one_write(updated)
    }

    /// Revision-checked mutation holds the owner activation lock until commit.
    pub async fn update_git_policy(
        &self,
        expected_revision: i64,
        new: GitRuntimePolicy,
    ) -> Result<GitRuntimePolicy, ProviderAccountError> {
        if !matches!(self.owner, ProviderHand::Github | ProviderHand::Gitlab)
            || !(1..i64::MAX).contains(&expected_revision)
            || new.revision != expected_revision + 1
        {
            return Err(ProviderAccountError::Invalid);
        }
        new.validate()?;
        let mut tx = self.pool.begin().await?;
        Self::require_active_in_tx(&mut tx).await?;
        Self::persist_git_policy(&mut tx, expected_revision, &new).await?;
        tx.commit().await?;
        Ok(new)
    }

    pub async fn signoz_policy(&self) -> Result<SignozRuntimePolicy, ProviderAccountError> {
        if self.owner != ProviderHand::Signoz {
            return Err(ProviderAccountError::Invalid);
        }
        self.require_active().await?;
        let (grants_json, revision): (String, i32) =
            sqlx::query_as("SELECT grants_json,revision FROM signoz_alert_policy WHERE id=1")
                .fetch_one(&self.pool)
                .await?;
        if grants_json.len() > 256 * 1024 {
            return Err(ProviderAccountError::Storage);
        }
        let policy = SignozRuntimePolicy {
            grants: serde_json::from_str(&grants_json)
                .map_err(|_| ProviderAccountError::Storage)?,
            revision,
        };
        policy.validate()?;
        Ok(policy)
    }

    pub async fn update_signoz_policy(
        &self,
        expected_revision: i32,
        new: SignozRuntimePolicy,
    ) -> Result<SignozRuntimePolicy, ProviderAccountError> {
        if self.owner != ProviderHand::Signoz
            || !(1..i32::MAX).contains(&expected_revision)
            || new.revision != expected_revision + 1
        {
            return Err(ProviderAccountError::Invalid);
        }
        new.validate()?;
        let grants =
            serde_json::to_string(&new.grants).map_err(|_| ProviderAccountError::Invalid)?;
        if grants.len() > 256 * 1024 {
            return Err(ProviderAccountError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        Self::require_active_in_tx(&mut tx).await?;
        Self::persist_signoz_policy(&mut tx, expected_revision, &new, grants).await?;
        tx.commit().await?;
        Ok(new)
    }

    /// Check current owner-local alert policy and active account metadata.
    /// A revoked account or stale account revision never grants a mutation.
    pub async fn signoz_grant(
        &self,
        account_id: &str,
        account_revision: &str,
    ) -> Result<(bool, bool), ProviderAccountError> {
        let policy = self.signoz_policy().await?;
        let accounts = self.list().await?;
        if active_account_revision(&accounts, account_id)? != account_revision {
            return Err(ProviderAccountError::Conflict);
        }
        let grant = policy.grants.iter().find(|grant| {
            grant.account_id == account_id && grant.account_revision == account_revision
        });
        Ok((
            grant.is_some(),
            grant.is_some_and(|g| g.test_notifications_enabled),
        ))
    }

    /// Operator inspection only: this never infers activation from whether the
    /// schema or some accounts happen to exist.
    pub async fn activation_state(&self) -> Result<(bool, i64), ProviderAccountError> {
        self.state().await
    }

    async fn state(&self) -> Result<(bool, i64), ProviderAccountError> {
        sqlx::query_as(ACCOUNT_ACTIVATION_QUERY)
            .fetch_one(&self.pool)
            .await
            .map_err(Into::into)
    }

    async fn require_active(&self) -> Result<i64, ProviderAccountError> {
        let (active, generation) = self.state().await?;
        if !active {
            return Err(ProviderAccountError::NotActive);
        }
        Ok(generation)
    }

    async fn staged_replay_matches(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        input: &ImportAccount,
    ) -> Result<bool, ProviderAccountError> {
        let Some(record) = staged_overlap(tx, &input.public).await? else {
            return Ok(false);
        };
        if record.public(self.owner)? != input.public
            || self.cipher.decrypt(&record.encrypted_credential)?.as_str()
                != input.credential.as_str()
        {
            return Err(ProviderAccountError::Conflict);
        }
        Ok(true)
    }

    async fn stage_if_absent(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        input: &ImportAccount,
    ) -> Result<(), ProviderAccountError> {
        if self.staged_replay_matches(tx, input).await? {
            return Ok(());
        }
        let public_json =
            serde_json::to_string(&input.public).map_err(|_| ProviderAccountError::Invalid)?;
        insert_account_record(
            tx,
            &input.public,
            &public_json,
            self.cipher.encrypt(&input.credential),
        )
        .await
        .map_err(|_| ProviderAccountError::Conflict)
    }

    /// Stage an account under the owner lock. Identical retries succeed;
    /// conflicting IDs, aliases or encrypted contents fail closed.
    pub async fn stage(&self, input: ImportAccount) -> Result<(), ProviderAccountError> {
        input.validate(self.owner)?;
        let mut tx = self.pool.begin().await?;
        if locked_ownership_state(&mut tx).await?.0 {
            return Err(ProviderAccountError::Conflict);
        }
        self.stage_if_absent(&mut tx, &input).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Deterministic digest of ORDERED_PROVIDER_ACCOUNTS_QUERY public account metadata, never of plaintext
    /// or encrypted secrets. Identity-only hashes would miss loss of TLS trust,
    /// authorization identity, endpoint or account enablement during migration.
    pub async fn manifest(&self) -> Result<(usize, String), ProviderAccountError> {
        let records = self.provider_account_rows().await?;
        Ok((records.len(), manifest_digest(&records, self.owner)?))
    }

    async fn activation_inventory(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<Vec<ProviderAccountRow>, ProviderAccountError> {
        let records: Vec<ProviderAccountRow> = sqlx::query_as(ORDERED_PROVIDER_ACCOUNTS_QUERY)
            .fetch_all(&mut **tx)
            .await?;
        reject_ambiguous_aliases(tx).await?;
        // Never seal ciphertext that cannot be decrypted with this owner's key.
        for record in &records {
            if self
                .cipher
                .decrypt(&record.encrypted_credential)?
                .is_empty()
            {
                return Err(ProviderAccountError::Credential);
            }
        }
        Ok(records)
    }

    async fn seal_activation(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        records: &[ProviderAccountRow],
        count: usize,
        digest: &str,
    ) -> Result<(), ProviderAccountError> {
        if records.len() != count || manifest_digest(records, self.owner)? != digest {
            return Err(ProviderAccountError::Conflict);
        }
        let updated = sqlx::query(
            "UPDATE account_ownership_state SET active=TRUE,generation=1 WHERE id=1 AND active=FALSE AND generation=0",
        )
        .execute(&mut **tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(ProviderAccountError::Conflict);
        }
        Ok(())
    }

    /// Seal only when the operator-supplied count and complete public-metadata
    /// digest match. A partially copied account set never becomes executable.
    pub async fn activate(&self, count: usize, digest: &str) -> Result<(), ProviderAccountError> {
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ProviderAccountError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        let (active, generation) = locked_ownership_state(&mut tx).await?;
        if active || generation != 0 {
            return Err(ProviderAccountError::Conflict);
        }
        let records = self.activation_inventory(&mut tx).await?;
        self.seal_activation(&mut tx, &records, count, digest)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn provider_account_rows(&self) -> Result<Vec<ProviderAccountRow>, ProviderAccountError> {
        sqlx::query_as(ORDERED_PROVIDER_ACCOUNTS_QUERY)
            .fetch_all(&self.pool)
            .await
            .map_err(Into::into)
    }

    /// An authenticated admin route may use this for state inspection. Every
    /// entry is public metadata; no encrypted or plaintext field is exposed.
    pub async fn list(&self) -> Result<Vec<AccountPublic>, ProviderAccountError> {
        self.require_active().await?;
        self.provider_account_rows()
            .await?
            .iter()
            .map(|r| r.public(self.owner))
            .collect()
    }

    pub async fn verify_account(
        &self,
        id: &str,
    ) -> Result<serde_json::Value, ProviderAccountError> {
        if uuid::Uuid::parse_str(id).is_err() {
            return Err(ProviderAccountError::Invalid);
        }
        let resolved = self.resolve(id).await?;
        crate::verify::verify(&resolved, self.owner).await
    }

    fn active_account_from_row(
        &self,
        row: ProviderAccountRow,
    ) -> Result<RevisionedAccount, ProviderAccountError> {
        let public = row.public(self.owner)?;
        if !public.enabled {
            return Err(ProviderAccountError::Unavailable);
        }
        let credential = self.cipher.decrypt(&row.encrypted_credential)?;
        if credential.is_empty() {
            return Err(ProviderAccountError::Credential);
        }
        Ok(RevisionedAccount { public, credential })
    }

    pub async fn resolve(&self, selector: &str) -> Result<RevisionedAccount, ProviderAccountError> {
        if selector.is_empty() || selector.len() > 256 {
            return Err(ProviderAccountError::Invalid);
        }
        self.require_active().await?;
        let row = unique_match(
            sqlx::query_as(ACCOUNT_BY_SELECTOR_QUERY)
                .bind(selector)
                .fetch_all(&self.pool)
                .await?,
        )?
        .ok_or(ProviderAccountError::Unavailable)?;
        self.active_account_from_row(row)
    }

    async fn persist_existing_record(
        tx: &mut Transaction<'_, Postgres>,
        public: &AccountPublic,
        encrypted: String,
        expected_revision: i64,
    ) -> Result<(), ProviderAccountError> {
        let updated = sqlx::query(
            "UPDATE owner_accounts SET alias=$1,revision=$2,enabled=$3,public_json=$4,encrypted_credential=$5 WHERE id=$6 AND revision=$7",
        )
        .bind(&public.alias)
        .bind(public.revision)
        .bind(public.enabled)
        .bind(serde_json::to_string(public).map_err(|_| ProviderAccountError::Storage)?)
        .bind(encrypted)
        .bind(&public.id)
        .bind(expected_revision)
        .execute(&mut **tx)
        .await
        .map_err(write_error)?;
        require_one_write(updated)
    }

    async fn update_existing_in_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        input: &mut AccountMutation,
        row: ProviderAccountRow,
    ) -> Result<(), ProviderAccountError> {
        let previous = row.public(self.owner)?;
        require_matching_revision(input, &previous)?;
        let encrypted = match input.credential.take() {
            Some(credential) => self.cipher.encrypt(&credential),
            None if previous.permits_credential_reuse_for(&input.public) => {
                self.cipher.decrypt(&row.encrypted_credential)?;
                row.encrypted_credential
            }
            None => return Err(ProviderAccountError::Credential),
        };
        input.public.updated_at = chrono::Utc::now().to_rfc3339();
        Self::persist_existing_record(tx, &input.public, encrypted, previous.revision).await
    }

    fn prepare_new_account(
        input: &mut AccountMutation,
    ) -> Result<zeroize::Zeroizing<String>, ProviderAccountError> {
        if input.expected_revision.is_some() || input.public.revision != 1 {
            return Err(ProviderAccountError::Conflict);
        }
        let credential = input
            .credential
            .take()
            .ok_or(ProviderAccountError::Credential)?;
        let now = chrono::Utc::now().to_rfc3339();
        input.public.created_at = now.clone();
        input.public.updated_at = now;
        Ok(credential)
    }

    async fn insert_new_in_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        input: &mut AccountMutation,
    ) -> Result<(), ProviderAccountError> {
        let credential = Self::prepare_new_account(input)?;
        let public_json =
            serde_json::to_string(&input.public).map_err(|_| ProviderAccountError::Storage)?;
        insert_account_record(
            tx,
            &input.public,
            &public_json,
            self.cipher.encrypt(&credential),
        )
        .await
        .map_err(write_error)
    }

    /// The post-cutover administrative upsert. ProviderHand-local CAS protects
    /// immutable account identity, revisions, secrets and transport changes.
    pub async fn upsert(
        &self,
        mut input: AccountMutation,
    ) -> Result<AccountPublic, ProviderAccountError> {
        input.validate(self.owner)?;
        let mut tx = self.pool.begin().await?;
        Self::require_active_in_tx(&mut tx).await?;
        // Serialize owner state before checking cross-column alias/id collision.
        ensure_unique_selector(&mut tx, &input.public).await?;
        match locked_account(&mut tx, &input.public.id).await? {
            Some(row) => self.update_existing_in_tx(&mut tx, &mut input, row).await?,
            None => self.insert_new_in_tx(&mut tx, &mut input).await?,
        }
        tx.commit().await?;
        Ok(input.public)
    }

    async fn persist_revocation(
        tx: &mut Transaction<'_, Postgres>,
        public: &AccountPublic,
        expected_revision: i64,
    ) -> Result<(), ProviderAccountError> {
        let updated = sqlx::query(
            "UPDATE owner_accounts SET revision=$1,enabled=FALSE,public_json=$2 WHERE id=$3 AND revision=$4",
        )
        .bind(public.revision)
        .bind(serde_json::to_string(public).map_err(|_| ProviderAccountError::Storage)?)
        .bind(&public.id)
        .bind(expected_revision)
        .execute(&mut **tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(ProviderAccountError::Conflict);
        }
        Ok(())
    }

    /// Revocation is an owner-committed CAS. Even a stale or concurrently
    /// replayed mutation cannot re-enable a disabled account.
    pub async fn revoke(
        &self,
        id: &str,
        expected_revision: i64,
    ) -> Result<AccountPublic, ProviderAccountError> {
        if expected_revision < 1 {
            return Err(ProviderAccountError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        Self::require_active_in_tx(&mut tx).await?;
        let row = locked_account(&mut tx, id)
            .await?
            .ok_or(ProviderAccountError::Unavailable)?;
        if row.revision != expected_revision {
            return Err(ProviderAccountError::Conflict);
        }
        let mut public = row.public(self.owner)?;
        public.enabled = false;
        public.revision += 1;
        public.updated_at = chrono::Utc::now().to_rfc3339();
        Self::persist_revocation(&mut tx, &public, expected_revision).await?;
        tx.commit().await?;
        Ok(public)
    }

    async fn require_active_in_tx(
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<(), ProviderAccountError> {
        if !locked_ownership_state(tx).await?.0 {
            return Err(ProviderAccountError::NotActive);
        }
        Ok(())
    }
}

/// Maintain the exact established MCP sources wire shape. The owner schema
/// carries additional management fields, but caller-facing discovery must not
/// leak revision/commit-identity internals or silently rename 'accounts'.
fn mcp_account_projection(a: &AccountPublic) -> serde_json::Value {
    serde_json::json!({
        "id":a.id,
        "alias":a.alias,
        "provider":a.provider,
        "auth_type":a.auth_type,
        "base_url":a.base_url,
        "external_id":a.external_id,
        "verify_tls":a.verify_tls,
        "ca_cert_pem":a.ca_cert_pem,
        "enabled":a.enabled,
        "created_at":a.created_at,
        "updated_at":a.updated_at,
    })
}

fn mcp_sources_payload(accounts: Vec<serde_json::Value>) -> serde_json::Value {
    let count = accounts.len();
    serde_json::json!({"sources":accounts,"count":count})
}

/// Existing Hands can keep their unchanged account selector and provider
/// client contracts. The DB is read on each invocation, not an authority cache.
impl AccountDirectory for ProviderAccountStore {
    fn provider(&self) -> &str {
        self.owner.provider()
    }
    async fn sources(&self) -> Result<serde_json::Value, HandError> {
        let accounts: Vec<_> = self
            .list()
            .await
            .map_err(map_hand_error)?
            .iter()
            .map(mcp_account_projection)
            .collect();
        Ok(mcp_sources_payload(accounts))
    }
    async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
        let record = ProviderAccountStore::resolve(self, selector)
            .await
            .map_err(map_hand_error)?;
        let a = record.public;
        Ok(ResolvedAccount {
            id: a.id,
            alias: a.alias,
            provider: a.provider,
            auth_type: a.auth_type,
            base_url: a.base_url,
            credential: record.credential.to_string(),
            enabled: a.enabled,
            verify_tls: a.verify_tls,
            ca_cert_pem: a.ca_cert_pem,
            created_at: a.created_at,
            updated_at: a.updated_at,
            external_id: a.external_id,
        })
    }
}

/// Treat an ID/alias cross-match exactly like the legacy Panel contract:
/// zero records are unavailable, two or more are an ambiguity, never a
/// nondeterministic credential selection.
fn unique_match(
    mut matches: Vec<ProviderAccountRow>,
) -> Result<Option<ProviderAccountRow>, ProviderAccountError> {
    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        _ => Err(ProviderAccountError::Conflict),
    }
}

/// Canonical snapshot digest over the complete validated public projection.
/// Length-prefix each value to prevent ambiguity, and use the persisted,
/// deterministic ID order. No plaintext or ciphertext is included.
fn manifest_digest(
    rows: &[ProviderAccountRow],
    owner: ProviderHand,
) -> Result<String, ProviderAccountError> {
    let mut hash = Sha256::new();
    for row in rows {
        let public = row.public(owner)?;
        let bytes = serde_json::to_vec(&public).map_err(|_| ProviderAccountError::Storage)?;
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(&bytes);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn write_error(error: sqlx::Error) -> ProviderAccountError {
    if error
        .as_database_error()
        .is_some_and(|db| db.is_unique_violation())
    {
        ProviderAccountError::Conflict
    } else {
        ProviderAccountError::Storage
    }
}

fn map_hand_error(e: ProviderAccountError) -> HandError {
    match e {
        ProviderAccountError::Unavailable => HandError::AccountUnavailable,
        ProviderAccountError::Invalid => HandError::Invalid("invalid account selector".into()),
        _ => HandError::Configuration,
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use crate::model::AccountPublic;

    fn fixture_public() -> AccountPublic {
        AccountPublic {
            id: "00000000-0000-4000-8000-000000000001".into(),
            alias: "test".into(),
            provider: "coolify".into(),
            auth_type: "coolify_api_token".into(),
            base_url: "https://coolify.example.test".into(),
            external_id: None,
            verify_tls: true,
            ca_cert_pem: None,
            enabled: true,
            created_at: "2026-12-07T01:00:00Z".into(),
            updated_at: "2026-12-07T01:00:00Z".into(),
            commit_identity: None,
            revision: 1,
        }
    }

    fn fixture_stored(p: &AccountPublic) -> ProviderAccountRow {
        ProviderAccountRow {
            id: p.id.clone(),
            alias: p.alias.clone(),
            revision: p.revision,
            enabled: p.enabled,
            public_json: serde_json::to_string(p).unwrap(),
            encrypted_credential: "never-hash-this-credential".into(),
        }
    }

    fn digest_of(p: &AccountPublic) -> String {
        manifest_digest(&[fixture_stored(p)], ProviderHand::Coolify).unwrap()
    }

    fn assert_digest_change(original: &AccountPublic, modified: &AccountPublic) {
        assert_ne!(digest_of(original), digest_of(modified));
    }

    #[test]
    fn manifest_rejects_tampered_owner_metadata() {
        let public = fixture_public();
        let mut tampered = fixture_stored(&public);
        tampered.public_json = tampered
            .public_json
            .replace("coolify_api_token", "github_token");
        assert_eq!(
            manifest_digest(&[tampered], ProviderHand::Coolify),
            Err(ProviderAccountError::Storage)
        );
    }

    #[test]
    fn manifest_ignores_ciphertext_but_never_secret_values() {
        let public = fixture_public();
        let mut row = fixture_stored(&public);
        let original_digest =
            manifest_digest(&[fixture_stored(&public)], ProviderHand::Coolify).unwrap();
        row.encrypted_credential = "different-ciphertext".into();
        assert_eq!(
            manifest_digest(&[row], ProviderHand::Coolify).unwrap(),
            original_digest
        );
    }

    #[test]
    fn manifest_detects_all_public_metadata_changes_without_exposing_credentials() {
        let original = fixture_public();
        let mut modified = original.clone();
        modified.base_url = "https://changed.example.test".into();
        assert_digest_change(&original, &modified);
        modified = original.clone();
        modified.verify_tls = false;
        assert_digest_change(&original, &modified);
        modified = original.clone();
        modified.enabled = false;
        assert_digest_change(&original, &modified);
        modified = original.clone();
        modified.updated_at = "2026-12-07T02:00:00Z".into();
        assert_digest_change(&original, &modified);
    }

    const MCP_PUBLIC_FIELDS: [&str; 11] = [
        "alias",
        "auth_type",
        "base_url",
        "ca_cert_pem",
        "created_at",
        "enabled",
        "external_id",
        "id",
        "provider",
        "updated_at",
        "verify_tls",
    ];

    #[test]
    fn mcp_account_sources_match_legacy_public_wire_exactly() {
        let mut account = fixture_public();
        account.enabled = false;
        account.revision = 3;
        let row = mcp_account_projection(&account);
        let keys: Vec<_> = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, MCP_PUBLIC_FIELDS);
        assert!(row.get("revision").is_none());
        assert!(row.get("commit_identity").is_none());
        assert!(row.get("credential").is_none());
    }

    fn selector_row(id: &str, alias: &str) -> ProviderAccountRow {
        ProviderAccountRow {
            id: id.into(),
            alias: alias.into(),
            revision: 1,
            enabled: true,
            public_json: "{}".into(),
            encrypted_credential: "no-plaintext".into(),
        }
    }

    #[test]
    fn ambiguous_id_and_alias_match_is_never_an_account_selection() {
        let a = selector_row("00000000-0000-4000-8000-000000000001", "first");
        let b = selector_row(
            "00000000-0000-4000-8000-000000000002",
            "00000000-0000-4000-8000-000000000001",
        );
        assert_eq!(
            unique_match(vec![a, b]).err(),
            Some(ProviderAccountError::Conflict)
        );
        assert!(unique_match(Vec::new()).unwrap().is_none());
        assert!(
            unique_match(vec![selector_row("one", "alias")])
                .unwrap()
                .is_some()
        );
    }
}
