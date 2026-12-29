//! Account and policy writers take the same owner fence, then the account
//! row. A policy references both the account revision and its public timestamp.
use super::{ProviderAccountStore, locked_account};
use crate::{
    AccountPublic, ProviderAccountError as Error, ProviderHand, WaylanePolicy, WaylanePolicyUpdate,
    WaylaneRuntimePolicy,
};
use briareus_hand_core::ResolvedAccount;
use sqlx::{Postgres, Transaction};
use zeroize::Zeroizing;

pub(super) const CREATE_POLICY: &str = "
    CREATE TABLE IF NOT EXISTS waylane_account_policy (
        account_id VARCHAR(36) PRIMARY KEY REFERENCES owner_accounts(id),
        account_revision BIGINT NOT NULL CHECK (account_revision > 0),
        revision INTEGER NOT NULL CHECK (revision > 0),
        encrypted_payload TEXT NOT NULL CHECK (length(encrypted_payload) > 0)
    )";

type Tx<'a> = Transaction<'a, Postgres>;

fn matches_resolved(account: &AccountPublic, resolved: &ResolvedAccount) -> bool {
    account.enabled
        && resolved.enabled
        && account.provider == resolved.provider
        && account.updated_at == resolved.updated_at
        && account.base_url == resolved.base_url
        && account.external_id == resolved.external_id
        && account.ca_cert_pem == resolved.ca_cert_pem
        && account.verify_tls == resolved.verify_tls
}

impl ProviderAccountStore {
    fn require_resolved(
        &self,
        account: &AccountPublic,
        resolved: &ResolvedAccount,
        encrypted: &str,
    ) -> Result<(), Error> {
        if !matches_resolved(account, resolved)
            || self.cipher.decrypt(encrypted)?.as_str() != resolved.credential
        {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    async fn policy_account(
        &self,
        tx: &mut Tx<'_>,
        id: &str,
        runtime: Option<&ResolvedAccount>,
    ) -> Result<AccountPublic, Error> {
        if self.owner != ProviderHand::Waylane || uuid::Uuid::parse_str(id).is_err() {
            return Err(Error::Invalid);
        }
        Self::require_active_in_tx(tx).await?;
        let row = locked_account(tx, id).await?.ok_or(Error::Unavailable)?;
        let account = row.public(self.owner)?;
        if let Some(resolved) = runtime {
            self.require_resolved(&account, resolved, &row.encrypted_credential)?;
        }
        Ok(account)
    }

    async fn load_waylane(
        &self,
        tx: &mut Tx<'_>,
        account: &AccountPublic,
    ) -> Result<WaylaneRuntimePolicy, Error> {
        let row: Option<(i64, i32, String)> = sqlx::query_as(
            "SELECT account_revision, revision, encrypted_payload FROM waylane_account_policy WHERE account_id=$1",
        ).bind(&account.id).fetch_optional(&mut **tx).await?;
        let mut empty = WaylaneRuntimePolicy {
            updated_at: account.updated_at.clone(),
            ..Default::default()
        };
        let Some((account_revision, revision, encrypted)) = row else {
            return Ok(empty);
        };
        if !account.enabled || account_revision != account.revision {
            // Previous credentials can never inherit a grant. Keep CAS monotonic.
            empty.revision = revision;
            return Ok(empty);
        }
        self.decode_waylane(account, revision, &encrypted, empty)
    }

    fn decode_waylane(
        &self,
        account: &AccountPublic,
        revision: i32,
        encrypted: &str,
        mut empty: WaylaneRuntimePolicy,
    ) -> Result<WaylaneRuntimePolicy, Error> {
        let plaintext = self.cipher.decrypt(encrypted)?;
        let (bound_id, bound_revision, update): (String, i64, WaylanePolicyUpdate) =
            serde_json::from_str(&plaintext).map_err(|_| Error::Storage)?;
        if bound_id != account.id
            || bound_revision != account.revision
            || update.expected_revision.checked_add(1) != Some(revision)
        {
            return Err(Error::Storage);
        }
        empty.revision = update.expected_revision;
        update
            .resolve(&empty, account.external_id.as_deref())
            .map_err(|_| Error::Storage)
    }

    /// The caller must reload and compare the selected policy revision
    /// immediately before a mutation or a request that can register a device.
    pub async fn waylane_runtime(
        &self,
        account: &ResolvedAccount,
    ) -> Result<WaylaneRuntimePolicy, Error> {
        let mut tx = self.pool.begin().await?;
        let public = self
            .policy_account(&mut tx, &account.id, Some(account))
            .await?;
        let policy = self.load_waylane(&mut tx, &public).await?;
        tx.commit().await?;
        Ok(policy)
    }

    pub async fn waylane_policy(&self, id: &str) -> Result<WaylanePolicy, Error> {
        let mut tx = self.pool.begin().await?;
        let account = self.policy_account(&mut tx, id, None).await?;
        let policy = self.load_waylane(&mut tx, &account).await?;
        tx.commit().await?;
        Ok(policy.public())
    }

    fn encrypt_waylane(
        &self,
        account: &AccountPublic,
        input: &WaylanePolicyUpdate,
    ) -> Result<String, Error> {
        let plaintext = Zeroizing::new(
            serde_json::to_string(&(&account.id, account.revision, input))
                .map_err(|_| Error::Invalid)?,
        );
        if plaintext.len() > 256 * 1024 {
            return Err(Error::Invalid);
        }
        Ok(self.cipher.encrypt(&plaintext))
    }

    async fn persist_waylane(
        &self,
        tx: &mut Tx<'_>,
        account: &AccountPublic,
        input: &WaylanePolicyUpdate,
        revision: i32,
    ) -> Result<(), Error> {
        let encrypted = self.encrypt_waylane(account, input)?;
        let result = sqlx::query(
            "INSERT INTO waylane_account_policy(account_id,account_revision,revision,encrypted_payload)
             VALUES ($1,$2,$3,$4) ON CONFLICT (account_id) DO UPDATE SET
             account_revision=EXCLUDED.account_revision, revision=EXCLUDED.revision,
             encrypted_payload=EXCLUDED.encrypted_payload WHERE waylane_account_policy.revision=$5"
        ).bind(&account.id).bind(account.revision).bind(revision)
            .bind(encrypted).bind(input.expected_revision).execute(&mut **tx).await?;
        super::require_one_write(result)
    }

    pub async fn update_waylane_policy(
        &self,
        id: &str,
        mut input: WaylanePolicyUpdate,
    ) -> Result<WaylanePolicy, Error> {
        let mut tx = self.pool.begin().await?;
        let account = self.policy_account(&mut tx, id, None).await?;
        if !account.enabled {
            return Err(Error::Unavailable);
        }
        let old = self.load_waylane(&mut tx, &account).await?;
        let policy = input.resolve(&old, account.external_id.as_deref())?;
        // Never persist a "keep current" instruction: the encrypted snapshot
        // must be complete without requiring access to historical rows.
        input.materialize_hwids(&policy)?;
        self.persist_waylane(&mut tx, &account, &input, policy.revision)
            .await?;
        tx.commit().await?;
        Ok(policy.public())
    }
}
