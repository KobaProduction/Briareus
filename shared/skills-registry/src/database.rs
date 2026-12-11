//! Explicit database selection, no silent fallback or credential-bearing logs.
use std::{env, path::PathBuf, time::Duration};

use anyhow::{Result, anyhow, ensure};
use sqlx::{
    PgPool, SqlitePool,
    postgres::{PgConnectOptions, PgPoolOptions},
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use zeroize::Zeroizing;

pub enum DatabaseSettings {
    Postgres {
        host: String,
        port: u16,
        username: String,
        password: Zeroizing<String>,
        database: String,
    },
    Sqlite(PathBuf),
}

impl DatabaseSettings {
    pub fn from_env(prefix: &str) -> Result<Self> {
        let value = |name: &str, default: &str| {
            env::var(format!("{prefix}{name}")).unwrap_or_else(|_| default.into())
        };
        match value("DATABASE_BACKEND", "postgresql").as_str() {
            "sqlite" => {
                let path = value("SQLITE_PATH", "");
                ensure!(
                    !path.trim().is_empty(),
                    "SQLITE_PATH is required for SQLite"
                );
                Ok(Self::Sqlite(path.into()))
            }
            "postgresql" => {
                let common =
                    |name: &str, default: &str| env::var(name).unwrap_or_else(|_| default.into());
                let host = common("POSTGRES_HOST", "postgres");
                let username = common("POSTGRES_USERNAME", "postgres");
                let database = common("POSTGRES_DATABASE", "briareus");
                let password = Zeroizing::new(common("POSTGRES_PASSWORD", ""));
                let port: u16 = common("POSTGRES_PORT", "5432")
                    .parse()
                    .map_err(|_| anyhow!("invalid POSTGRES_PORT"))?;
                ensure!(port != 0, "invalid POSTGRES_PORT");
                ensure!(
                    !host.is_empty()
                        && !username.is_empty()
                        && !database.is_empty()
                        && !password.is_empty(),
                    "missing PostgreSQL bootstrap settings"
                );
                Ok(Self::Postgres {
                    host,
                    port,
                    username,
                    password,
                    database,
                })
            }
            _ => Err(anyhow!("invalid DATABASE_BACKEND")),
        }
    }
}

#[derive(Clone)]
pub enum Database {
    Postgres(PgPool),
    Sqlite(SqlitePool),
}

impl Database {
    pub async fn connect(settings: DatabaseSettings) -> Result<Self> {
        match settings {
            DatabaseSettings::Postgres {
                host,
                port,
                username,
                password,
                database,
            } => {
                let options = PgConnectOptions::new_without_pgpass()
                    .host(&host)
                    .port(port)
                    .username(&username)
                    .password(&password)
                    .database(&database)
                    .options([("search_path", "skills_manager")]);
                Ok(Self::Postgres(
                    PgPoolOptions::new()
                        .max_connections(10)
                        .acquire_timeout(Duration::from_secs(10))
                        .connect_with(options)
                        .await
                        .map_err(|_| anyhow!("PostgreSQL connection unavailable"))?,
                ))
            }
            DatabaseSettings::Sqlite(path) => {
                // Memory SQLite is single-connection, so all requests see the same database.
                let memory = path.to_str() == Some(":memory:");
                let options = SqliteConnectOptions::new()
                    .filename(path)
                    .in_memory(memory)
                    .create_if_missing(true)
                    .foreign_keys(true)
                    .busy_timeout(Duration::from_secs(15));
                Ok(Self::Sqlite(
                    SqlitePoolOptions::new()
                        .max_connections(if memory { 1 } else { 5 })
                        .acquire_timeout(Duration::from_secs(20))
                        .connect_with(options)
                        .await
                        .map_err(|_| anyhow!("SQLite connection unavailable"))?,
                ))
            }
        }
    }

    /// Initialization is explicit, never a silent fresh database on startup.
    pub async fn initialize_empty(&self) -> Result<()> {
        macro_rules! init {
            ($p:expr, $query:expr) => {{
                let mut tx = $p.begin().await?;
                let count: i64 = sqlx::query_scalar($query).fetch_one(&mut *tx).await?;
                ensure!(
                    count == 0,
                    "Skills Manager initialization requires an empty database"
                );
                sqlx::raw_sql(include_str!("schema.sql"))
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| anyhow!("Skills Manager schema initialization failed"))?;
                sqlx::raw_sql(include_str!("webhook.sql"))
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| anyhow!("Skills Manager webhook schema initialization failed"))?;
                sqlx::raw_sql(include_str!("polling.sql"))
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| anyhow!("Skills Manager polling schema initialization failed"))?;
                tx.commit().await?;
            }};
        }
        match self {
            Self::Postgres(_) => anyhow::bail!("PostgreSQL registry is prepared by owner startup"),
            Self::Sqlite(p) => init!(
                p,
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'"
            ),
        }
        Ok(())
    }

    pub async fn require_ready(&self) -> Result<()> {
        const QUERY: &str = "SELECT version FROM skills_manager_schema";
        let result: Vec<String> = match self {
            Self::Postgres(p) => sqlx::query_scalar(QUERY).fetch_all(p).await,
            Self::Sqlite(p) => sqlx::query_scalar(QUERY).fetch_all(p).await,
        }
        .map_err(|_| anyhow!("Skills Manager database is not initialized"))?;
        ensure!(
            result.as_slice() == ["0001_registry"],
            "unsupported Skills Manager schema"
        );
        // Verify both owned tables are accessible; never start on a missing table.
        for query in [
            "SELECT count(*) FROM skill_sources",
            "SELECT count(*) FROM skill_revisions",
        ] {
            let _: i64 = match self {
                Self::Postgres(p) => sqlx::query_scalar(query).fetch_one(p).await,
                Self::Sqlite(p) => sqlx::query_scalar(query).fetch_one(p).await,
            }
            .map_err(|_| anyhow!("Skills Manager registry schema unavailable"))?;
        }
        Ok(())
    }

    /// Additive, locked webhook-inbox migration; no registry snapshot changes.
    pub async fn prepare_webhooks(&self) -> Result<()> {
        match self {
            Self::Postgres(pool) => {
                let mut tx = pool.begin().await?;
                sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736005)")
                    .execute(&mut *tx)
                    .await?;
                sqlx::raw_sql(include_str!("webhook.sql"))
                    .execute(&mut *tx)
                    .await?;
                sqlx::raw_sql(include_str!("polling.sql"))
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
            }
            Self::Sqlite(pool) => {
                sqlx::raw_sql(include_str!("webhook.sql"))
                    .execute(pool)
                    .await?;
                sqlx::raw_sql(include_str!("polling.sql"))
                    .execute(pool)
                    .await?;
            }
        }
        let query = "SELECT count(*) FROM skill_webhook_deliveries";
        let _: i64 = match self {
            Self::Postgres(pool) => sqlx::query_scalar(query).fetch_one(pool).await?,
            Self::Sqlite(pool) => sqlx::query_scalar(query).fetch_one(pool).await?,
        };
        Ok(())
    }

    /// Additive extension, atomically initialized once. Existing grants are
    /// never reset when a table or row is malformed or missing.
    pub async fn prepare_delegation(&self) -> Result<()> {
        macro_rules! prepare {
            ($pool:expr, $exists:expr, $lock:expr) => {{
                let mut tx = $pool.begin().await?;
                if let Some(command) = $lock {
                    sqlx::raw_sql(command).execute(&mut *tx).await?;
                }
                let exists: bool = sqlx::query_scalar($exists).fetch_one(&mut *tx).await?;
                if !exists {
                    sqlx::raw_sql(include_str!("delegation.sql"))
                        .execute(&mut *tx)
                        .await?;
                }
                let rows: Vec<(i64, String)> = sqlx::query_as(
                    "SELECT CAST(version AS BIGINT),state_json FROM skill_delegation WHERE id=1",
                )
                .fetch_all(&mut *tx)
                .await?;
                ensure!(
                    rows.len() == 1
                        && rows[0].0 == 1
                        && crate::delegation::decode(&rows[0].1).is_ok(),
                    "invalid Skills Manager delegation storage"
                );
                tx.commit().await?;
            }};
        }
        match self {
            Self::Postgres(pool) => prepare!(
                pool,
                "SELECT to_regclass('skill_delegation') IS NOT NULL",
                Some("SELECT pg_advisory_xact_lock(1831647271, 736002)")
            ),
            Self::Sqlite(pool) => prepare!(
                pool,
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='skill_delegation')",
                None::<&str>
            ),
        }
        Ok(())
    }

    pub async fn close(&self) {
        match self {
            Self::Postgres(p) => p.close().await,
            Self::Sqlite(p) => p.close().await,
        }
    }
}
