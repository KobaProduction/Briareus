use super::*;

impl Store {
    fn postgres_options(password: &str, port: u16) -> PgConnectOptions {
        PgConnectOptions::new_without_pgpass()
            .host(&setting("POSTGRES_HOST", "postgres"))
            .port(port)
            .username(&setting("POSTGRES_USERNAME", "postgres"))
            .password(password)
            .database(&setting("POSTGRES_DATABASE", "briareus"))
    }

    fn postgres_from_env() -> anyhow::Result<Self> {
        let password = setting("POSTGRES_PASSWORD", "");
        anyhow::ensure!(
            !password.is_empty(),
            "Playwright PostgreSQL password required"
        );
        let port: u16 = setting("POSTGRES_PORT", "5432").parse()?;
        // Never block Internal Chromium startup on managed policy storage.
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_lazy_with(Self::postgres_options(&password, port));
        Ok(Self::Postgres {
            pool,
            initialized: Arc::new(Mutex::new(false)),
        })
    }

    async fn sqlite_from_env() -> anyhow::Result<Self> {
        let path = setting("PLAYWRIGHT_SQLITE_PATH", "");
        anyhow::ensure!(!path.is_empty(), "explicit Playwright SQLite path required");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        sqlx::raw_sql("CREATE TABLE IF NOT EXISTS playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
            .execute(&pool).await?;
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&Configuration::default())?)
            .execute(&pool).await?;
        Ok(Self::Sqlite(pool))
    }

    pub async fn from_env() -> anyhow::Result<Self> {
        match setting("PLAYWRIGHT_DATABASE_BACKEND", "postgresql").as_str() {
            "postgresql" => Self::postgres_from_env(),
            "sqlite" => Self::sqlite_from_env().await,
            _ => anyhow::bail!("invalid Playwright database backend"),
        }
    }

    async fn sqlite_schema(pool: &SqlitePool) -> Result<(), StoreError> {
        sqlx::raw_sql("CREATE TABLE IF NOT EXISTS playwright_lease_configuration (id INTEGER PRIMARY KEY CHECK(id=1), payload TEXT NOT NULL)")
            .execute(pool).await.map_err(|_| StoreError::Unavailable)?;
        sqlx::query("INSERT INTO playwright_lease_configuration(id,payload) VALUES(1,?1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&BrowserLeasePolicy::default()).map_err(|_| StoreError::Invalid)?)
            .execute(pool).await.map_err(|_| StoreError::Unavailable)?;
        Ok(())
    }

    async fn postgres_tables(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), StoreError> {
        sqlx::raw_sql(
            "CREATE SCHEMA IF NOT EXISTS playwright_hand; CREATE TABLE IF NOT EXISTS playwright_hand.configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL); CREATE TABLE IF NOT EXISTS playwright_hand.lease_configuration (id INTEGER PRIMARY KEY CHECK(id=1), payload TEXT NOT NULL)"
        ).execute(&mut **tx).await.map_err(|_| StoreError::Unavailable)?;
        Ok(())
    }

    async fn postgres_seed_configuration(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO playwright_hand.configuration(id,revision,payload) VALUES(1,1,$1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&Configuration::default()).map_err(|_| StoreError::Invalid)?)
            .execute(&mut **tx).await.map_err(|_| StoreError::Unavailable)?;
        Ok(())
    }

    async fn postgres_seed_lease(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), StoreError> {
        sqlx::query("INSERT INTO playwright_hand.lease_configuration(id,payload) VALUES(1,$1) ON CONFLICT(id) DO NOTHING")
            .bind(serde_json::to_string(&BrowserLeasePolicy::default()).map_err(|_| StoreError::Invalid)?)
            .execute(&mut **tx).await.map_err(|_| StoreError::Unavailable)?;
        Ok(())
    }

    async fn postgres_schema(pool: &PgPool) -> Result<(), StoreError> {
        let mut tx = pool.begin().await.map_err(|_| StoreError::Unavailable)?;
        sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736005)")
            .execute(&mut *tx)
            .await
            .map_err(|_| StoreError::Unavailable)?;
        Self::postgres_tables(&mut tx).await?;
        Self::postgres_seed_configuration(&mut tx).await?;
        Self::postgres_seed_lease(&mut tx).await?;
        tx.commit().await.map_err(|_| StoreError::Unavailable)
    }

    async fn ensure_schema(&self) -> Result<(), StoreError> {
        match self {
            Self::Postgres { pool, initialized } => {
                let mut ready = initialized.lock().await;
                if !*ready {
                    // Failure rolls back and retries on a later managed operation.
                    Self::postgres_schema(pool).await?;
                    *ready = true;
                }
            }
            Self::Sqlite(pool) => Self::sqlite_schema(pool).await?,
        }
        Ok(())
    }

    async fn stored_postgres(pool: &PgPool) -> Result<StoredConfiguration, StoreError> {
        // The revision and its lease policy must come from the same MVCC snapshot.
        let (revision, payload, lease) = sqlx::query_as(
            "SELECT c.revision,c.payload,l.payload FROM playwright_hand.configuration c
             JOIN playwright_hand.lease_configuration l ON l.id=c.id WHERE c.id=1",
        )
        .fetch_one(pool)
        .await
        .map_err(|_| StoreError::Unavailable)?;
        Ok(StoredConfiguration {
            revision,
            payload,
            lease,
        })
    }

    async fn stored_sqlite(pool: &SqlitePool) -> Result<StoredConfiguration, StoreError> {
        let (revision, payload) =
            sqlx::query_as("SELECT revision,payload FROM playwright_configuration WHERE id=1")
                .fetch_one(pool)
                .await
                .map_err(|_| StoreError::Unavailable)?;
        let lease =
            sqlx::query_scalar("SELECT payload FROM playwright_lease_configuration WHERE id=1")
                .fetch_one(pool)
                .await
                .map_err(|_| StoreError::Unavailable)?;
        Ok(StoredConfiguration {
            revision,
            payload,
            lease,
        })
    }

    /// Read stored policy without triggering the one-time guidance upgrade.
    /// Decoding errors fail closed without leaking the raw policy payload.
    async fn read_stored(&self) -> Result<Configuration, StoreError> {
        self.ensure_schema().await?;
        let stored = match self {
            Self::Postgres { pool, .. } => Self::stored_postgres(pool).await?,
            Self::Sqlite(pool) => Self::stored_sqlite(pool).await?,
        };
        stored.decode()
    }

    pub async fn read(&self) -> Result<Configuration, StoreError> {
        let policy = self.read_stored().await?;
        if policy.prompt_english == PREVIOUS_BUILTIN_GUIDANCE {
            let mut upgraded = policy;
            upgraded.prompt_english = GUIDANCE.to_owned();
            // Revision-checked one-time migration: concurrent edits win rather
            // than being overwritten, and a failed write cannot claim success.
            return self.replace(upgraded).await;
        }
        Ok(policy)
    }

    pub(super) async fn prepare_replacement(
        &self,
        next: Configuration,
    ) -> Result<PreparedReplacement, StoreError> {
        next.validate()?;
        self.ensure_schema().await?;
        let old_revision = next.revision;
        let mut current = next;
        // Older management clients omit transferred policy. Preserve it.
        if current.external_runtime_policy.is_none() {
            current.external_runtime_policy = self.read_stored().await?.external_runtime_policy;
        }
        current.validate()?;
        current.revision = current.revision.checked_add(1).ok_or(StoreError::Invalid)?;
        PreparedReplacement::encode(current, old_revision)
    }

    async fn postgres_update_config(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let updated = sqlx::query(
            "UPDATE playwright_hand.configuration SET revision=$1,payload=$2 WHERE id=1 AND revision=$3"
        ).bind(data.current.revision).bind(&data.json).bind(data.old_revision)
            .execute(&mut **tx).await.map_err(|_| StoreError::Unavailable)?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    async fn postgres_update_lease(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let updated =
            sqlx::query("UPDATE playwright_hand.lease_configuration SET payload=$1 WHERE id=1")
                .bind(&data.lease_json)
                .execute(&mut **tx)
                .await
                .map_err(|_| StoreError::Unavailable)?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Unavailable);
        }
        Ok(())
    }

    pub(super) async fn postgres_replace(
        pool: &PgPool,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let mut tx = pool.begin().await.map_err(|_| StoreError::Unavailable)?;
        Self::postgres_update_config(&mut tx, data).await?;
        Self::postgres_update_lease(&mut tx, data).await?;
        tx.commit().await.map_err(|_| StoreError::Unavailable)
    }

    async fn sqlite_update_config(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let updated = sqlx::query(
            "UPDATE playwright_configuration SET revision=?1,payload=?2 WHERE id=1 AND revision=?3",
        )
        .bind(data.current.revision)
        .bind(&data.json)
        .bind(data.old_revision)
        .execute(&mut **tx)
        .await
        .map_err(|_| StoreError::Unavailable)?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Conflict);
        }
        Ok(())
    }

    async fn sqlite_update_lease(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let updated =
            sqlx::query("UPDATE playwright_lease_configuration SET payload=?1 WHERE id=1")
                .bind(&data.lease_json)
                .execute(&mut **tx)
                .await
                .map_err(|_| StoreError::Unavailable)?;
        if updated.rows_affected() != 1 {
            return Err(StoreError::Unavailable);
        }
        Ok(())
    }

    pub(super) async fn sqlite_replace(
        pool: &SqlitePool,
        data: &PreparedReplacement,
    ) -> Result<(), StoreError> {
        let mut tx = pool.begin().await.map_err(|_| StoreError::Unavailable)?;
        Self::sqlite_update_config(&mut tx, data).await?;
        Self::sqlite_update_lease(&mut tx, data).await?;
        tx.commit().await.map_err(|_| StoreError::Unavailable)
    }
}
