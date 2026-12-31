use super::*;

pub(super) async fn lock_initialization(
    tx: &mut Transaction<'_, Postgres>,
    owner: ProviderHand,
) -> Result<(), ProviderAccountError> {
    sqlx::query("SELECT pg_advisory_xact_lock($1,$2)")
        .bind(1_831_647_271i32)
        .bind(owner.lock_suffix())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn namespace_exists(
    tx: &mut Transaction<'_, Postgres>,
    owner: ProviderHand,
) -> Result<bool, ProviderAccountError> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_catalog.pg_namespace WHERE nspname=$1)")
            .bind(owner.schema())
            .fetch_one(&mut **tx)
            .await?,
    )
}

async fn create_namespace(
    tx: &mut Transaction<'_, Postgres>,
    owner: ProviderHand,
) -> Result<(), ProviderAccountError> {
    // Bind the trusted descriptor, then PostgreSQL quotes it as one identifier.
    sqlx::query("SELECT pg_catalog.set_config('briareus.owner_schema', $1, true)")
        .bind(owner.schema())
        .execute(&mut **tx)
        .await?;
    sqlx::raw_sql("DO $owner$ BEGIN EXECUTE pg_catalog.format('CREATE SCHEMA %I', pg_catalog.current_setting('briareus.owner_schema')); END $owner$")
        .execute(&mut **tx).await?;
    Ok(())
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
            adapter: owner.extension(),
        };
        store.ensure_schema_search_path().await?;
        store.require_schema().await?;
        store.migrate_extension().await?;
        Ok(store)
    }

    /// Only a new namespace created in this transaction may be auto-activated.
    /// Existing staged stores remain inactive, including empty handoffs.
    pub async fn initialize_fresh(
        pool: &PgPool,
        owner: ProviderHand,
    ) -> Result<(), ProviderAccountError> {
        if !matches!(owner, ProviderHand::Waylane | ProviderHand::Extension(_)) {
            return Err(ProviderAccountError::Invalid);
        }
        let mut tx = pool.begin().await?;
        lock_initialization(&mut tx, owner).await?;
        if !namespace_exists(&mut tx, owner).await? {
            Self::create_fresh(&mut tx, owner).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn create_fresh(
        tx: &mut Transaction<'_, Postgres>,
        owner: ProviderHand,
    ) -> Result<(), ProviderAccountError> {
        create_namespace(tx, owner).await?;
        Self::install_tables(tx, owner).await?;
        validate_prepared_schema(tx).await?;
        let result=sqlx::query("UPDATE account_ownership_state SET active=TRUE,generation=1 WHERE id=1 AND active=FALSE AND generation=0 AND NOT EXISTS (SELECT FROM owner_accounts)")
            .execute(&mut **tx).await?;
        if result.rows_affected() != 1 {
            return Err(ProviderAccountError::Storage);
        }
        Ok(())
    }

    pub async fn from_adapter(
        owner: ProviderHand,
        adapter: &'static dyn crate::AccountAdapter,
    ) -> Result<Self, ProviderAccountError> {
        if owner.provider() != adapter.provider() {
            return Err(ProviderAccountError::Invalid);
        }
        let mut store = Self::from_env(owner).await?;
        if owner.extension().is_none() {
            store.adapter = Some(adapter);
            store.migrate_extension().await?;
        }
        Ok(store)
    }

    /// Existing legacy owners retain explicit handoff. Validate the encryption key before DDL.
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
        if matches!(owner, ProviderHand::Waylane | ProviderHand::Extension(_)) {
            CredentialCipher::new(&key)?;
            Self::initialize_fresh(&pool, owner).await?;
        }
        Self::new(pool, owner, &key).await
    }

    /// One-time explicit provisioning for a new installation. Never
    /// activate existing staged records or silently initialize on startup.
    pub async fn provision_empty(
        owner: ProviderHand,
        adapter: &'static dyn crate::AccountAdapter,
    ) -> Result<(), ProviderAccountError> {
        if owner.provider() != adapter.provider() {
            return Err(ProviderAccountError::Invalid);
        }
        let key = zeroize::Zeroizing::new(required_env("BRIAREUS_ENCRYPTION_KEY")?);
        CredentialCipher::new(&key)?;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with(owner_connect_options(owner)?)
            .await?;
        Self::prepare_empty(&pool, owner).await?;
        let store = Self::new_with_adapter(pool, owner, &key, adapter).await?;
        let (count, digest) = store.manifest().await?;
        if count != 0 {
            return Err(ProviderAccountError::Conflict);
        }
        store.activate(0, &digest).await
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
        self.require_account_tables().await
    }

    async fn require_account_tables(&self) -> Result<(), ProviderAccountError> {
        let _: i64 = sqlx::query_scalar("SELECT count(*) FROM owner_accounts")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    async fn install_tables(
        tx: &mut Transaction<'_, Postgres>,
        owner: ProviderHand,
    ) -> Result<(), ProviderAccountError> {
        sqlx::query("SELECT pg_catalog.set_config('search_path', $1, true)")
            .bind(owner.schema())
            .execute(&mut **tx)
            .await?;
        sqlx::raw_sql(include_str!("../schema_postgres.sql"))
            .execute(&mut **tx)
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
        lock_initialization(&mut tx, owner).await?;
        if !namespace_exists(&mut tx, owner).await? {
            create_namespace(&mut tx, owner).await?;
        }
        Self::install_tables(&mut tx, owner).await?;
        validate_prepared_schema(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
