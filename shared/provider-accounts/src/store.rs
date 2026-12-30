//! All operational reads use one owner-local PostgreSQL schema. This module
//! deliberately has no Panel URL, cache, external admin DB access or fallback.
mod extension;
mod mutations;
mod policies;
mod schema;
mod staging;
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
    adapter: Option<&'static dyn crate::AccountAdapter>,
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

fn require_one_write(result: sqlx::postgres::PgQueryResult) -> Result<(), ProviderAccountError> {
    if result.rows_affected() == 1 {
        Ok(())
    } else {
        Err(ProviderAccountError::Conflict)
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

impl ProviderAccountStore {
    /// The closed provider identity required by the owner HTTP Host boundary.
    pub fn provider_hand(&self) -> ProviderHand {
        self.owner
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
        crate::verify::verify(&resolved, self.owner, self.adapter).await
    }

    pub async fn verify_candidate(
        &self,
        candidate: ImportAccount,
    ) -> Result<serde_json::Value, ProviderAccountError> {
        self.require_active().await?;
        crate::verify::verify_candidate(candidate, self.owner, self.adapter).await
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
#[path = "../tests/unit/store.rs"]
mod manifest_tests;
