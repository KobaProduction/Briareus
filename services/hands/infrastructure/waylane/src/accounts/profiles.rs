//! Policy storage and authorization belong to WayLane.
use super::profile::{ResolvePolicy, WaylaneRuntimePolicy};
use briareus_hand_core::ResolvedAccount;
use briareus_provider_accounts::{
    AccountPublic, ProviderAccountError as Error, ProviderAccountStore, ProviderHand,
};
use briareus_waylane_contracts::{WaylanePolicy, WaylanePolicyUpdate};
use sqlx::{Postgres, Transaction};

pub(super) const CREATE_POLICY: &str = "
    CREATE TABLE IF NOT EXISTS waylane_account_policy (
        account_id VARCHAR(36) PRIMARY KEY REFERENCES owner_accounts(id),
        account_revision BIGINT NOT NULL CHECK (account_revision > 0),
        revision INTEGER NOT NULL CHECK (revision > 0),
        encrypted_payload TEXT NOT NULL CHECK (length(encrypted_payload) > 0)
    )";

type Tx<'a> = Transaction<'a, Postgres>;

pub(crate) struct Profiles<'a>(pub &'a ProviderAccountStore);
impl Profiles<'_> {
    async fn begin(
        &self,
        id: &str,
        resolved: Option<&ResolvedAccount>,
    ) -> Result<(Tx<'static>, AccountPublic), Error> {
        self.0
            .begin_policy(ProviderHand::Waylane, id, resolved)
            .await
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
        let update: WaylanePolicyUpdate = self.0.open_policy(account, encrypted)?;
        if update.expected_revision.checked_add(1) != Some(revision) {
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
        let (mut tx, public) = self.begin(&account.id, Some(account)).await?;
        let policy = self.load_waylane(&mut tx, &public).await?;
        tx.commit().await?;
        Ok(policy)
    }

    pub async fn waylane_policy(&self, id: &str) -> Result<WaylanePolicy, Error> {
        let (mut tx, account) = self.begin(id, None).await?;
        let policy = self.load_waylane(&mut tx, &account).await?;
        tx.commit().await?;
        Ok(policy.public())
    }

    async fn persist_waylane(
        &self,
        tx: &mut Tx<'_>,
        account: &AccountPublic,
        input: &WaylanePolicyUpdate,
        revision: i32,
    ) -> Result<(), Error> {
        let encrypted = self.0.seal_policy(account, input)?;
        let result = sqlx::query(
            "INSERT INTO waylane_account_policy(account_id,account_revision,revision,encrypted_payload)
             VALUES ($1,$2,$3,$4) ON CONFLICT (account_id) DO UPDATE SET
             account_revision=EXCLUDED.account_revision, revision=EXCLUDED.revision,
             encrypted_payload=EXCLUDED.encrypted_payload WHERE waylane_account_policy.revision=$5"
        ).bind(&account.id).bind(account.revision).bind(revision)
            .bind(encrypted).bind(input.expected_revision).execute(&mut **tx).await?;
        if result.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub async fn update_waylane_policy(
        &self,
        id: &str,
        mut input: WaylanePolicyUpdate,
    ) -> Result<WaylanePolicy, Error> {
        let (mut tx, account) = self.begin(id, None).await?;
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
