//! Hand-owned policies reuse the account transaction, credential binding and cipher.
use super::*;
use crate::ProviderAccountError as Error;
use zeroize::Zeroizing;
type Tx<'a> = Transaction<'a, Postgres>;

const HISTORY: &str = "CREATE TABLE IF NOT EXISTS account_extension_migrations (
    revision INTEGER PRIMARY KEY CHECK (revision>0), checksum TEXT NOT NULL)";
const INSERT: &str = "INSERT INTO account_extension_migrations(revision,checksum) VALUES ($1,$2)";

async fn install_migrations(tx: &mut Tx<'_>, scripts: &[&'static str]) -> Result<(), Error> {
    sqlx::query(HISTORY).execute(&mut **tx).await?;
    let applied: Vec<(i32, String)> = sqlx::query_as(
        "SELECT revision,checksum FROM account_extension_migrations ORDER BY revision",
    )
    .fetch_all(&mut **tx)
    .await?;
    if applied.len() > scripts.len() {
        return Err(Error::Storage);
    }
    for (index, script) in scripts.iter().enumerate() {
        apply_migration(tx, index, script, applied.get(index)).await?;
    }
    Ok(())
}

async fn apply_migration(
    tx: &mut Tx<'_>,
    index: usize,
    script: &'static str,
    previous: Option<&(i32, String)>,
) -> Result<(), Error> {
    let version = i32::try_from(index + 1).map_err(|_| Error::Invalid)?;
    let hash = format!("{:x}", Sha256::digest(script.as_bytes()));
    if let Some((revision, prev)) = previous {
        if *revision != version || prev != &hash {
            return Err(Error::Storage);
        }
    } else {
        sqlx::raw_sql(script).execute(&mut **tx).await?;
        sqlx::query(INSERT)
            .bind(version)
            .bind(hash)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

async fn select_schema(tx: &mut Tx<'_>, owner: ProviderHand) -> Result<(), Error> {
    sqlx::query("SELECT pg_catalog.set_config('search_path',$1,true)")
        .bind(owner.schema())
        .execute(&mut **tx)
        .await?;

    Ok(())
}

fn matches_resolved(account: &AccountPublic, resolved: &ResolvedAccount) -> bool {
    account.id == resolved.id
        && account.enabled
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

    pub async fn new_with_adapter(
        pool: PgPool,
        owner: ProviderHand,
        key: &str,
        adapter: &'static dyn crate::AccountAdapter,
    ) -> Result<Self, Error> {
        if owner.provider() != adapter.provider() {
            return Err(Error::Invalid);
        }
        let mut store = Self::new(pool, owner, key).await?;
        if owner.extension().is_none() {
            store.adapter = Some(adapter);
            store.migrate_extension().await?;
        }
        Ok(store)
    }

    pub(super) async fn migrate_extension(&self) -> Result<(), Error> {
        let Some(adapter) = self.adapter else {
            return Ok(());
        };
        let scripts = adapter.migrations();
        if scripts.is_empty() && adapter.schema_probe().is_none() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        super::schema::lock_initialization(&mut tx, self.owner).await?;
        select_schema(&mut tx, self.owner).await?;
        install_migrations(&mut tx, scripts).await?;
        if let Some(probe) = adapter.schema_probe() {
            sqlx::query(probe).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn begin_policy(
        &self,
        owner: ProviderHand,
        id: &str,
        runtime: Option<&ResolvedAccount>,
    ) -> Result<(Tx<'static>, AccountPublic), Error> {
        if self.owner != owner || uuid::Uuid::parse_str(id).is_err() {
            return Err(Error::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        Self::require_active_in_tx(&mut tx).await?;
        let row = locked_account(&mut tx, id)
            .await?
            .ok_or(Error::Unavailable)?;
        let account = row.public(self.owner)?;
        if let Some(resolved) = runtime {
            self.require_resolved(&account, resolved, &row.encrypted_credential)?;
        }
        Ok((tx, account))
    }

    pub fn seal_policy<T: serde::Serialize>(
        &self,
        account: &AccountPublic,
        value: &T,
    ) -> Result<String, Error> {
        account.validate(self.owner)?;
        let plain = Zeroizing::new(
            serde_json::to_string(&(&account.id, account.revision, value))
                .map_err(|_| Error::Invalid)?,
        );
        if plain.len() > 256 * 1024 {
            return Err(Error::Invalid);
        }
        Ok(self.cipher.encrypt(&plain))
    }

    pub fn open_policy<T: serde::de::DeserializeOwned>(
        &self,
        account: &AccountPublic,
        ciphertext: &str,
    ) -> Result<T, Error> {
        account.validate(self.owner)?;
        let plain = self.cipher.decrypt(ciphertext)?;
        let (id, revision, value): (String, i64, T) =
            serde_json::from_str(&plain).map_err(|_| Error::Storage)?;
        if id != account.id || revision != account.revision {
            return Err(Error::Storage);
        }
        Ok(value)
    }
}
