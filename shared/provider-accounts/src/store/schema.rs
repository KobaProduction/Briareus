use super::*;

fn provider_schema_ddl(owner: ProviderHand) -> &'static str {
    match owner {
        ProviderHand::Coolify => "CREATE SCHEMA IF NOT EXISTS coolify_hand",
        ProviderHand::Waylane => "CREATE SCHEMA IF NOT EXISTS waylane_hand",
        ProviderHand::Github => "CREATE SCHEMA IF NOT EXISTS github_hand",
        ProviderHand::Gitlab => "CREATE SCHEMA IF NOT EXISTS gitlab_hand",
        ProviderHand::Grafana => "CREATE SCHEMA IF NOT EXISTS grafana_hand",
        ProviderHand::Signoz => "CREATE SCHEMA IF NOT EXISTS signoz_hand",
    }
}

fn provider_schema_search_path(owner: ProviderHand) -> &'static str {
    match owner {
        ProviderHand::Coolify => "SET LOCAL search_path TO coolify_hand",
        ProviderHand::Waylane => "SET LOCAL search_path TO waylane_hand",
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

    /// One-time explicit provisioning for a new WayLane installation. Never
    /// activate existing staged records or silently initialize on startup.
    pub async fn provision_waylane() -> Result<(), ProviderAccountError> {
        let owner = ProviderHand::Waylane;
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect_with(owner_connect_options(owner)?)
            .await?;
        Self::prepare_empty(&pool, owner).await?;
        let key = zeroize::Zeroizing::new(required_env("BRIAREUS_ENCRYPTION_KEY")?);
        let store = Self::new(pool, owner, &key).await?;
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
        if self.owner == ProviderHand::Waylane {
            sqlx::query("SELECT account_id,account_revision,revision,encrypted_payload FROM waylane_account_policy LIMIT 0")
                .execute(&self.pool).await?;
        }
        let _: i64 = sqlx::query_scalar("SELECT count(*) FROM owner_accounts")
            .fetch_one(&self.pool)
            .await?;
        Ok(())
    }

    async fn initialize_schema(
        tx: &mut Transaction<'_, Postgres>,
        owner: ProviderHand,
    ) -> Result<(), ProviderAccountError> {
        let (create, use_schema) = schema_statements(owner);
        sqlx::raw_sql(create).execute(&mut **tx).await?;
        sqlx::raw_sql(use_schema).execute(&mut **tx).await?;
        sqlx::raw_sql(include_str!("../schema_postgres.sql"))
            .execute(&mut **tx)
            .await?;
        if owner == ProviderHand::Waylane {
            sqlx::raw_sql(waylane::CREATE_POLICY)
                .execute(&mut **tx)
                .await?;
        }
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
        Self::initialize_schema(&mut tx, owner).await?;
        validate_prepared_schema(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }
}
