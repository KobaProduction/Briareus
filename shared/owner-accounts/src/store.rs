//! All operational reads use one owner-local PostgreSQL schema. This module
//! deliberately has no Panel URL, cache, external admin DB access or fallback.
use crate::model::{
    AccountMutation, AccountPublic, CredentialCipher, GitRuntimePolicy, ImportAccount, Owner,
    OwnerError, RevisionedAccount, SignozRuntimePolicy,
};
use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool, Postgres, Row, Transaction, postgres::PgRow};

const STATE: &str = "SELECT active,generation FROM account_ownership_state WHERE id=1";
const ROW: &str = "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts WHERE id=$1 OR alias=$1";
const ALL: &str = "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts ORDER BY id";

#[derive(Clone)]
pub struct OwnerStore {
    pool: PgPool,
    cipher: CredentialCipher,
    owner: Owner,
}

struct Stored {
    id: String,
    alias: String,
    revision: i64,
    enabled: bool,
    public_json: String,
    encrypted_credential: String,
}
impl<'r> FromRow<'r, PgRow> for Stored {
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
impl Stored {
    fn public(&self, owner: Owner) -> Result<AccountPublic, OwnerError> {
        let p: AccountPublic =
            serde_json::from_str(&self.public_json).map_err(|_| OwnerError::Storage)?;
        if p.id != self.id
            || p.alias != self.alias
            || p.revision != self.revision
            || p.enabled != self.enabled
            || p.provider != owner.provider()
        {
            return Err(OwnerError::Storage);
        }
        // Never trust stored JSON solely because its redundant ID fields match.
        // The provider, authentication type, endpoint and TLS constraints still
        // apply to records that were valid at import but later tampered with.
        p.validate(owner).map_err(|_| OwnerError::Storage)?;
        Ok(p)
    }
}

impl OwnerStore {
    /// This pool MUST have the exact search_path returned by Owner::schema.
    /// No implicit schema creation or Panel fallback happens here.
    pub async fn new(pool: PgPool, owner: Owner, encryption_key: &str) -> Result<Self, OwnerError> {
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
    /// No Control Panel URI or credential is consumed; a missing owner key or
    /// absent schema is fatal rather than triggering fallback.
    pub async fn from_env(owner: Owner) -> Result<Self, OwnerError> {
        use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
        use std::{env, time::Duration};
        use zeroize::Zeroizing;

        let required = |key| -> Result<String, OwnerError> {
            env::var(key)
                .ok()
                .filter(|v| !v.is_empty())
                .ok_or(OwnerError::Credential)
        };
        let key = Zeroizing::new(required("BRIAREUS_ENCRYPTION_KEY")?);
        let password = Zeroizing::new(required("POSTGRES_PASSWORD")?);
        let user = required("POSTGRES_USERNAME")?;
        let database = required("POSTGRES_DATABASE")?;
        let host = required("POSTGRES_HOST")?;
        let port = required("POSTGRES_PORT")?
            .parse::<u16>()
            .map_err(|_| OwnerError::Invalid)?;
        if port == 0 {
            return Err(OwnerError::Invalid);
        }
        let options = PgConnectOptions::new_without_pgpass()
            .host(&host)
            .port(port)
            .username(&user)
            .password(&password)
            .database(&database)
            .options([("search_path", owner.schema())]);
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(8))
            .connect_with(options)
            .await
            .map_err(|_| OwnerError::Storage)?;
        Self::new(pool, owner, &key).await
    }

    async fn ensure_schema_search_path(&self) -> Result<(), OwnerError> {
        let path: String = sqlx::query_scalar("SHOW search_path")
            .fetch_one(&self.pool)
            .await?;
        if path != self.owner.schema() {
            return Err(OwnerError::Storage);
        }
        Ok(())
    }

    async fn require_schema(&self) -> Result<(), OwnerError> {
        let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM account_schema_version")
            .fetch_all(&self.pool)
            .await?;
        if versions.as_slice() != [1] {
            return Err(OwnerError::Storage);
        }
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM account_ownership_state")
            .fetch_one(&self.pool)
            .await?;
        if count != 1 {
            return Err(OwnerError::Storage);
        }
        let _: i64 = sqlx::query_scalar("SELECT count(*) FROM owner_accounts")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    /// An explicit one-time migration preparation, never called at Hand
    /// startup. The old Panel remains authoritative until the handoff is
    /// frozen, staged, verified and sealed by a separate administrative step.
    /// Only the provisioner needs CREATE privilege; the running Hand does not.
    pub async fn prepare_empty(pool: &PgPool, owner: Owner) -> Result<(), OwnerError> {
        let mut tx = pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1,$2)")
            .bind(1_831_647_271i32)
            .bind(owner.lock_suffix())
            .execute(&mut *tx)
            .await?;
        // Static SQL literals preserve SQLx's injection-safety boundary.
        // The schema is a closed owner enum, not a caller-supplied identifier.
        let (create, use_schema) = match owner {
            Owner::Coolify => (
                "CREATE SCHEMA IF NOT EXISTS coolify_hand",
                "SET LOCAL search_path TO coolify_hand",
            ),
            Owner::Github => (
                "CREATE SCHEMA IF NOT EXISTS github_hand",
                "SET LOCAL search_path TO github_hand",
            ),
            Owner::Gitlab => (
                "CREATE SCHEMA IF NOT EXISTS gitlab_hand",
                "SET LOCAL search_path TO gitlab_hand",
            ),
            Owner::Grafana => (
                "CREATE SCHEMA IF NOT EXISTS grafana_hand",
                "SET LOCAL search_path TO grafana_hand",
            ),
            Owner::Signoz => (
                "CREATE SCHEMA IF NOT EXISTS signoz_hand",
                "SET LOCAL search_path TO signoz_hand",
            ),
        };
        sqlx::raw_sql(create).execute(&mut *tx).await?;
        sqlx::raw_sql(use_schema).execute(&mut *tx).await?;
        sqlx::raw_sql(include_str!("schema_postgres.sql"))
            .execute(&mut *tx)
            .await?;
        let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM account_schema_version")
            .fetch_all(&mut *tx)
            .await?;
        if versions.as_slice() != [1] {
            return Err(OwnerError::Storage);
        }
        let states: Vec<(bool, i64)> =
            sqlx::query_as("SELECT active,generation FROM account_ownership_state WHERE id=1")
                .fetch_all(&mut *tx)
                .await?;
        if states.len() != 1 || states[0].1 < 0 {
            return Err(OwnerError::Storage);
        }
        tx.commit().await?;
        Ok(())
    }

    /// The closed provider identity required by the owner HTTP Host boundary.
    pub fn owner(&self) -> Owner {
        self.owner
    }

    /// Live GitHub/GitLab enforcement reads its own durable policy, not the
    /// optional Control Panel. No policy row means fail closed, never defaults.
    pub async fn git_policy(&self) -> Result<GitRuntimePolicy, OwnerError> {
        if !matches!(self.owner, Owner::Github | Owner::Gitlab) {
            return Err(OwnerError::Invalid);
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

    /// Administrative revision-checked policy mutation, serialized with the
    /// owner's activation state. A stale write never replaces current policy.
    pub async fn update_git_policy(
        &self,
        expected_revision: i64,
        new: GitRuntimePolicy,
    ) -> Result<GitRuntimePolicy, OwnerError> {
        if !matches!(self.owner, Owner::Github | Owner::Gitlab)
            || !(1..i64::MAX).contains(&expected_revision)
            || new.revision != expected_revision + 1
        {
            return Err(OwnerError::Invalid);
        }
        new.validate()?;
        let mut tx = self.pool.begin().await?;
        let (active, _): (bool, i64) = sqlx::query_as(
            "SELECT active,generation FROM account_ownership_state WHERE id=1 FOR UPDATE",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !active {
            return Err(OwnerError::NotActive);
        }
        let updated = sqlx::query("UPDATE git_runtime_policy SET revision=$1,local_first_guidance=$2,local_git_transport_enabled=$3,remote_source_mutations_enabled=$4 WHERE id=1 AND revision=$5")
            .bind(new.revision)
            .bind(new.local_first_guidance)
            .bind(new.local_git_transport_enabled)
            .bind(new.remote_source_mutations_enabled)
            .bind(expected_revision)
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() != 1 {
            return Err(OwnerError::Conflict);
        }
        tx.commit().await?;
        Ok(new)
    }

    pub async fn signoz_policy(&self) -> Result<SignozRuntimePolicy, OwnerError> {
        if self.owner != Owner::Signoz {
            return Err(OwnerError::Invalid);
        }
        self.require_active().await?;
        let (grants_json, revision): (String, i32) =
            sqlx::query_as("SELECT grants_json,revision FROM signoz_alert_policy WHERE id=1")
                .fetch_one(&self.pool)
                .await?;
        if grants_json.len() > 256 * 1024 {
            return Err(OwnerError::Storage);
        }
        let policy = SignozRuntimePolicy {
            grants: serde_json::from_str(&grants_json).map_err(|_| OwnerError::Storage)?,
            revision,
        };
        policy.validate()?;
        Ok(policy)
    }

    pub async fn update_signoz_policy(
        &self,
        expected_revision: i32,
        new: SignozRuntimePolicy,
    ) -> Result<SignozRuntimePolicy, OwnerError> {
        if self.owner != Owner::Signoz
            || expected_revision < 1
            || new.revision != expected_revision + 1
        {
            return Err(OwnerError::Invalid);
        }
        new.validate()?;
        let grants = serde_json::to_string(&new.grants).map_err(|_| OwnerError::Invalid)?;
        if grants.len() > 256 * 1024 {
            return Err(OwnerError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        let (active, _): (bool, i64) = sqlx::query_as(
            "SELECT active,generation FROM account_ownership_state WHERE id=1 FOR UPDATE",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !active {
            return Err(OwnerError::NotActive);
        }
        let updated = sqlx::query(
            "UPDATE signoz_alert_policy SET grants_json=$1,revision=$2 WHERE id=1 AND revision=$3",
        )
        .bind(grants)
        .bind(new.revision)
        .bind(expected_revision)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(OwnerError::Conflict);
        }
        tx.commit().await?;
        Ok(new)
    }

    /// Execute grant validation against the owner-local policy and active,
    /// unrevoked account metadata. A stale grant cannot authorize a mutation.
    pub async fn signoz_grant(
        &self,
        account_id: &str,
        account_revision: &str,
    ) -> Result<(bool, bool), OwnerError> {
        let policy = self.signoz_policy().await?;
        let accounts = self.list().await?;
        let account = accounts
            .iter()
            .find(|a| a.id == account_id && a.enabled)
            .ok_or(OwnerError::Unavailable)?;
        if account.updated_at != account_revision {
            return Err(OwnerError::Conflict);
        }
        let grant = policy
            .grants
            .iter()
            .find(|g| g.account_id == account_id && g.account_revision == account_revision);
        Ok((
            grant.is_some(),
            grant.is_some_and(|g| g.test_notifications_enabled),
        ))
    }

    /// Operator inspection only: this never infers activation from whether the
    /// schema or some accounts happen to exist.
    pub async fn ownership_state(&self) -> Result<(bool, i64), OwnerError> {
        self.state().await
    }

    async fn state(&self) -> Result<(bool, i64), OwnerError> {
        sqlx::query_as(STATE)
            .fetch_one(&self.pool)
            .await
            .map_err(Into::into)
    }

    async fn require_active(&self) -> Result<i64, OwnerError> {
        let (active, generation) = self.state().await?;
        if !active {
            return Err(OwnerError::NotActive);
        }
        Ok(generation)
    }

    /// Stage a single saved account while the Panel is write-fenced. An
    /// identical retry succeeds; a conflicting second write never overwrites
    /// encrypted state. The secret never enters the public JSON payload.
    pub async fn stage(&self, input: ImportAccount) -> Result<(), OwnerError> {
        input.validate(self.owner)?;
        let mut tx = self.pool.begin().await?;
        let (active, _): (bool, i64) = sqlx::query_as(
            "SELECT active,generation FROM account_ownership_state WHERE id=1 FOR UPDATE",
        )
        .fetch_one(&mut *tx)
        .await?;
        if active {
            return Err(OwnerError::Conflict);
        }
        // Match both incoming ID and alias against both stored keys. A
        // cross-column collision must not silently resolve to a different
        // credential on a later MCP call.
        let existing = unique_match(
            sqlx::query_as::<_, Stored>(
                "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts WHERE id=$1 OR alias=$1 OR id=$2 OR alias=$2",
            )
            .bind(&input.public.id)
            .bind(&input.public.alias)
            .fetch_all(&mut *tx)
            .await?,
        )?;
        if let Some(record) = existing {
            if record.public(self.owner)? != input.public
                || self.cipher.decrypt(&record.encrypted_credential)?.as_str()
                    != input.credential.as_str()
            {
                return Err(OwnerError::Conflict);
            }
            tx.commit().await?;
            return Ok(());
        }
        sqlx::query("INSERT INTO owner_accounts(id,alias,revision,enabled,public_json,encrypted_credential) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(&input.public.id)
            .bind(&input.public.alias)
            .bind(input.public.revision)
            .bind(input.public.enabled)
            .bind(serde_json::to_string(&input.public).map_err(|_| OwnerError::Invalid)?)
            .bind(self.cipher.encrypt(&input.credential))
            .execute(&mut *tx)
            .await
            .map_err(|_| OwnerError::Conflict)?;
        tx.commit().await?;
        Ok(())
    }

    /// Deterministic digest of ALL public account metadata, never of plaintext
    /// or encrypted secrets. Identity-only hashes would miss loss of TLS trust,
    /// authorization identity, endpoint or account enablement during migration.
    pub async fn manifest(&self) -> Result<(usize, String), OwnerError> {
        let records = self.owned_rows().await?;
        Ok((records.len(), manifest_digest(&records, self.owner)?))
    }

    /// Seal only when the operator-supplied count and complete public-metadata digest
    /// match. A partially copied account set never becomes executable.
    pub async fn activate(&self, count: usize, digest: &str) -> Result<(), OwnerError> {
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(OwnerError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        let (active, generation): (bool, i64) = sqlx::query_as(
            "SELECT active,generation FROM account_ownership_state WHERE id=1 FOR UPDATE",
        )
        .fetch_one(&mut *tx)
        .await?;
        if active || generation != 0 {
            return Err(OwnerError::Conflict);
        }
        let records: Vec<Stored> = sqlx::query_as(ALL).fetch_all(&mut *tx).await?;
        let ambiguous: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM owner_accounts a JOIN owner_accounts b ON a.id=b.alias AND a.id<>b.id)",
        )
        .fetch_one(&mut *tx)
        .await?;
        if ambiguous {
            return Err(OwnerError::Conflict);
        }
        for row in &records {
            // Refuse to seal any ciphertext that cannot be decrypted. This
            // prevents a rotated/wrong owner key from activating corrupt state.
            if self.cipher.decrypt(&row.encrypted_credential)?.is_empty() {
                return Err(OwnerError::Credential);
            }
        }
        if records.len() != count || manifest_digest(&records, self.owner)? != digest {
            return Err(OwnerError::Conflict);
        }
        let result = sqlx::query(
            "UPDATE account_ownership_state SET active=TRUE,generation=1 WHERE id=1 AND active=FALSE AND generation=0",
        )
        .execute(&mut *tx)
        .await?;
        if result.rows_affected() != 1 {
            return Err(OwnerError::Conflict);
        }
        tx.commit().await?;
        Ok(())
    }

    async fn owned_rows(&self) -> Result<Vec<Stored>, OwnerError> {
        sqlx::query_as(ALL)
            .fetch_all(&self.pool)
            .await
            .map_err(Into::into)
    }

    /// An authenticated admin route may use this for state inspection. Every
    /// entry is public metadata; no encrypted or plaintext field is exposed.
    pub async fn list(&self) -> Result<Vec<AccountPublic>, OwnerError> {
        self.require_active().await?;
        self.owned_rows()
            .await?
            .iter()
            .map(|r| r.public(self.owner))
            .collect()
    }

    pub async fn verify_account(&self, id: &str) -> Result<serde_json::Value, OwnerError> {
        if uuid::Uuid::parse_str(id).is_err() {
            return Err(OwnerError::Invalid);
        }
        let resolved = self.resolve(id).await?;
        crate::verify::verify(&resolved, self.owner).await
    }

    pub async fn resolve(&self, selector: &str) -> Result<RevisionedAccount, OwnerError> {
        if selector.is_empty() || selector.len() > 256 {
            return Err(OwnerError::Invalid);
        }
        self.require_active().await?;
        let row = unique_match(
            sqlx::query_as(ROW)
                .bind(selector)
                .fetch_all(&self.pool)
                .await?,
        )?
        .ok_or(OwnerError::Unavailable)?;
        let public = row.public(self.owner)?;
        if !public.enabled {
            return Err(OwnerError::Unavailable);
        }
        let credential = self.cipher.decrypt(&row.encrypted_credential)?;
        if credential.is_empty() {
            return Err(OwnerError::Credential);
        }
        Ok(RevisionedAccount { public, credential })
    }

    /// The post-cutover administrative upsert. Owner-local CAS protects
    /// immutable account identity, revisions, secrets and transport changes.
    pub async fn upsert(&self, input: AccountMutation) -> Result<AccountPublic, OwnerError> {
        input.validate(self.owner)?;
        let mut public = input.public;
        let mut tx = self.pool.begin().await?;
        self.require_active_in_tx(&mut tx).await?;
        // Serial owner-state row lock prevents another admin mutation from
        // concurrently creating a shadow ID/alias selector.
        let collision: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM owner_accounts WHERE (id=$1 OR alias=$1 OR alias=$2) AND id<>$2)",
        )
        .bind(&public.alias)
        .bind(&public.id)
        .fetch_one(&mut *tx)
        .await?;
        if collision {
            return Err(OwnerError::Conflict);
        }

        let existing: Option<Stored> = sqlx::query_as(
            "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts WHERE id=$1 FOR UPDATE",
        )
        .bind(&public.id)
        .fetch_optional(&mut *tx)
        .await?;

        match existing {
            Some(row) => {
                let previous = row.public(self.owner)?;
                if input.expected_revision != Some(previous.revision)
                    || public.revision != previous.revision + 1
                    || public.created_at != previous.created_at
                {
                    return Err(OwnerError::Conflict);
                }
                let identity_unchanged = previous.auth_type == public.auth_type
                    && previous.base_url == public.base_url
                    && previous.external_id == public.external_id
                    && previous.verify_tls == public.verify_tls
                    && previous.ca_cert_pem == public.ca_cert_pem
                    && (!public.enabled || previous.enabled);
                let encrypted = match input.credential {
                    Some(credential) => self.cipher.encrypt(&credential),
                    None if identity_unchanged => {
                        self.cipher.decrypt(&row.encrypted_credential)?;
                        row.encrypted_credential
                    }
                    None => return Err(OwnerError::Credential),
                };
                public.updated_at = chrono::Utc::now().to_rfc3339();
                let changed = sqlx::query(
                    "UPDATE owner_accounts SET alias=$1,revision=$2,enabled=$3,public_json=$4,encrypted_credential=$5 WHERE id=$6 AND revision=$7",
                )
                .bind(&public.alias)
                .bind(public.revision)
                .bind(public.enabled)
                .bind(serde_json::to_string(&public).map_err(|_| OwnerError::Storage)?)
                .bind(encrypted)
                .bind(&public.id)
                .bind(previous.revision)
                .execute(&mut *tx)
                .await
                .map_err(write_error)?;
                if changed.rows_affected() != 1 {
                    return Err(OwnerError::Conflict);
                }
            }
            None => {
                if input.expected_revision.is_some() || public.revision != 1 {
                    return Err(OwnerError::Conflict);
                }
                let credential = input.credential.ok_or(OwnerError::Credential)?;
                let now = chrono::Utc::now().to_rfc3339();
                public.created_at = now.clone();
                public.updated_at = now;
                sqlx::query("INSERT INTO owner_accounts(id,alias,revision,enabled,public_json,encrypted_credential) VALUES($1,$2,$3,$4,$5,$6)")
                    .bind(&public.id)
                    .bind(&public.alias)
                    .bind(public.revision)
                    .bind(public.enabled)
                    .bind(serde_json::to_string(&public).map_err(|_| OwnerError::Storage)?)
                    .bind(self.cipher.encrypt(&credential))
                    .execute(&mut *tx)
                    .await
                    .map_err(write_error)?;
            }
        }
        tx.commit().await?;
        Ok(public)
    }

    /// Revocation is an owner-committed CAS. Even a stale or concurrently
    /// replayed mutation cannot re-enable a disabled account.
    pub async fn revoke(
        &self,
        id: &str,
        expected_revision: i64,
    ) -> Result<AccountPublic, OwnerError> {
        if expected_revision < 1 {
            return Err(OwnerError::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        self.require_active_in_tx(&mut tx).await?;
        let row: Stored = sqlx::query_as(
            "SELECT id,alias,revision,enabled,public_json,encrypted_credential FROM owner_accounts WHERE id=$1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(OwnerError::Unavailable)?;
        if row.revision != expected_revision {
            return Err(OwnerError::Conflict);
        }
        let mut public = row.public(self.owner)?;
        public.enabled = false;
        public.revision += 1;
        public.updated_at = chrono::Utc::now().to_rfc3339();
        let updated = sqlx::query(
            "UPDATE owner_accounts SET revision=$1,enabled=FALSE,public_json=$2 WHERE id=$3 AND revision=$4",
        )
        .bind(public.revision)
        .bind(serde_json::to_string(&public).map_err(|_| OwnerError::Storage)?)
        .bind(id)
        .bind(expected_revision)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(OwnerError::Conflict);
        }
        tx.commit().await?;
        Ok(public)
    }

    async fn require_active_in_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<(), OwnerError> {
        let (active, _): (bool, i64) = sqlx::query_as(
            "SELECT active,generation FROM account_ownership_state WHERE id=1 FOR UPDATE",
        )
        .fetch_one(&mut **tx)
        .await?;
        if !active {
            return Err(OwnerError::NotActive);
        }
        Ok(())
    }
}

/// Maintain the exact established MCP sources wire shape. The owner schema
/// carries additional management fields, but caller-facing discovery must not
/// leak revision/commit-identity internals or silently rename 'accounts'.
fn source_projection(a: &AccountPublic) -> serde_json::Value {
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

fn source_list(accounts: Vec<serde_json::Value>) -> serde_json::Value {
    let count = accounts.len();
    serde_json::json!({"sources":accounts,"count":count})
}

/// Existing Hands can keep their unchanged account selector and provider
/// client contracts. The DB is read on each invocation, not an authority cache.
impl AccountDirectory for OwnerStore {
    fn provider(&self) -> &str {
        self.owner.provider()
    }
    async fn sources(&self) -> Result<serde_json::Value, HandError> {
        let accounts: Vec<_> = self
            .list()
            .await
            .map_err(map_hand_error)?
            .iter()
            .map(source_projection)
            .collect();
        Ok(source_list(accounts))
    }
    async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
        let record = OwnerStore::resolve(self, selector)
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
fn unique_match(mut matches: Vec<Stored>) -> Result<Option<Stored>, OwnerError> {
    match matches.len() {
        0 => Ok(None),
        1 => Ok(matches.pop()),
        _ => Err(OwnerError::Conflict),
    }
}

/// Canonical snapshot digest over the complete validated public projection.
/// Length-prefix each value to prevent ambiguity, and use the persisted,
/// deterministic ID order. No plaintext or ciphertext is included.
fn manifest_digest(rows: &[Stored], owner: Owner) -> Result<String, OwnerError> {
    let mut hash = Sha256::new();
    for row in rows {
        let public = row.public(owner)?;
        let bytes = serde_json::to_vec(&public).map_err(|_| OwnerError::Storage)?;
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(&bytes);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn write_error(error: sqlx::Error) -> OwnerError {
    if error
        .as_database_error()
        .is_some_and(|db| db.is_unique_violation())
    {
        OwnerError::Conflict
    } else {
        OwnerError::Storage
    }
}

fn map_hand_error(e: OwnerError) -> HandError {
    match e {
        OwnerError::Unavailable => HandError::AccountUnavailable,
        OwnerError::Invalid => HandError::Invalid("invalid account selector".into()),
        _ => HandError::Configuration,
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use crate::model::AccountPublic;

    #[test]
    fn manifest_detects_all_public_metadata_changes_without_exposing_credentials() {
        let public = AccountPublic {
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
        };
        let row = |p: &AccountPublic| Stored {
            id: p.id.clone(),
            alias: p.alias.clone(),
            revision: p.revision,
            enabled: p.enabled,
            public_json: serde_json::to_string(p).unwrap(),
            encrypted_credential: "never-hash-this-credential".into(),
        };
        let digest = manifest_digest(&[row(&public)], Owner::Coolify).unwrap();

        let mut modified = public.clone();
        modified.base_url = "https://changed.example.test".into();
        assert_ne!(
            digest,
            manifest_digest(&[row(&modified)], Owner::Coolify).unwrap()
        );
        modified = public.clone();
        modified.verify_tls = false;
        assert_ne!(
            digest,
            manifest_digest(&[row(&modified)], Owner::Coolify).unwrap()
        );
        modified = public.clone();
        modified.enabled = false;
        assert_ne!(
            digest,
            manifest_digest(&[row(&modified)], Owner::Coolify).unwrap()
        );
        modified = public.clone();
        modified.updated_at = "2026-12-07T02:00:00Z".into();
        assert_ne!(
            digest,
            manifest_digest(&[row(&modified)], Owner::Coolify).unwrap()
        );

        let mut tampered = row(&public);
        tampered.public_json = tampered
            .public_json
            .replace("coolify_api_token", "github_token");
        assert_eq!(
            manifest_digest(&[tampered], Owner::Coolify),
            Err(OwnerError::Storage)
        );

        let mut ciphertext_only = row(&public);
        ciphertext_only.encrypted_credential = "different-ciphertext".into();
        assert_eq!(
            digest,
            manifest_digest(&[ciphertext_only], Owner::Coolify).unwrap()
        );
    }

    #[test]
    fn mcp_account_sources_match_legacy_public_wire_exactly() {
        let account = AccountPublic {
            id: "00000000-0000-4000-8000-000000000001".into(),
            alias: "test".into(),
            provider: "coolify".into(),
            auth_type: "coolify_api_token".into(),
            base_url: "https://coolify.example.test".into(),
            external_id: None,
            verify_tls: true,
            ca_cert_pem: None,
            enabled: false,
            created_at: "2026-12-07T01:00:00Z".into(),
            updated_at: "2026-12-07T01:00:00Z".into(),
            commit_identity: None,
            revision: 3,
        };
        let row = source_projection(&account);
        let keys: Vec<_> = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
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
            ],
        );
        assert!(row.get("revision").is_none());
        assert!(row.get("commit_identity").is_none());
        assert!(row.get("credential").is_none());
    }

    #[test]
    fn ambiguous_id_and_alias_match_is_never_an_account_selection() {
        let row = |id: &str, alias: &str| Stored {
            id: id.into(),
            alias: alias.into(),
            revision: 1,
            enabled: true,
            public_json: "{}".into(),
            encrypted_credential: "no-plaintext".into(),
        };
        let a = row("00000000-0000-4000-8000-000000000001", "first");
        let b = row(
            "00000000-0000-4000-8000-000000000002",
            "00000000-0000-4000-8000-000000000001",
        );
        assert_eq!(unique_match(vec![a, b]).err(), Some(OwnerError::Conflict));
        assert!(unique_match(Vec::new()).unwrap().is_none());
        assert!(unique_match(vec![row("one", "alias")]).unwrap().is_some());
    }
}
