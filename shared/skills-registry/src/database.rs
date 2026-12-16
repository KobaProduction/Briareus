//! Explicit database selection, no silent fallback or credential-bearing logs.
use std::{env, path::PathBuf, time::Duration};

use anyhow::{Result, anyhow, ensure};
use sqlx::{
    PgConnection, PgPool, SqliteConnection, SqlitePool,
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
        match prefixed_value(prefix, "DATABASE_BACKEND", "postgresql").as_str() {
            "sqlite" => sqlite_settings(prefix),
            "postgresql" => postgres_settings(),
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
            } => connect_postgres(host, port, username, password, database).await,
            DatabaseSettings::Sqlite(path) => connect_sqlite(path).await,
        }
    }

    /// Initialization is explicit, never a silent fresh database on startup.
    pub async fn initialize_empty(&self) -> Result<()> {
        match self {
            Self::Postgres(_) => anyhow::bail!("PostgreSQL registry is prepared by owner startup"),
            Self::Sqlite(pool) => initialize_empty_sqlite(pool).await,
        }
    }

    pub async fn require_ready(&self) -> Result<()> {
        let versions = self.schema_versions().await?;
        ensure!(
            versions.as_slice() == ["0002_current"],
            "unsupported Skills Manager schema"
        );
        self.verify_registry_tables().await
    }

    async fn schema_versions(&self) -> Result<Vec<String>> {
        let result = match self {
            Self::Postgres(pool) => {
                sqlx::query_scalar("SELECT version FROM skills_manager_schema")
                    .fetch_all(pool)
                    .await
            }
            Self::Sqlite(pool) => {
                sqlx::query_scalar("SELECT version FROM skills_manager_schema")
                    .fetch_all(pool)
                    .await
            }
        };
        result.map_err(|_| anyhow!("Skills Manager database is not initialized"))
    }

    async fn verify_registry_tables(&self) -> Result<()> {
        for query in [
            "SELECT count(*) FROM skill_sources",
            "SELECT count(*) FROM skill_sources WHERE snapshot_json IS NOT NULL",
        ] {
            self.verify_table(query).await?;
        }
        Ok(())
    }

    async fn verify_table(&self, query: &'static str) -> Result<()> {
        let result = match self {
            Self::Postgres(pool) => sqlx::query_scalar::<_, i64>(query).fetch_one(pool).await,
            Self::Sqlite(pool) => sqlx::query_scalar::<_, i64>(query).fetch_one(pool).await,
        };
        result.map_err(|_| anyhow!("Skills Manager registry schema unavailable"))?;
        Ok(())
    }

    /// Additive, locked webhook-inbox migration; no registry snapshot changes.
    pub async fn prepare_webhooks(&self) -> Result<()> {
        match self {
            Self::Postgres(pool) => prepare_postgres_webhooks(pool).await?,
            Self::Sqlite(pool) => prepare_sqlite_webhooks(pool).await?,
        }
        self.verify_webhook_deliveries().await
    }

    async fn verify_webhook_deliveries(&self) -> Result<()> {
        let query = "SELECT count(*) FROM skill_webhook_deliveries";
        let result = match self {
            Self::Postgres(pool) => sqlx::query_scalar::<_, i64>(query).fetch_one(pool).await,
            Self::Sqlite(pool) => sqlx::query_scalar::<_, i64>(query).fetch_one(pool).await,
        };
        result?;
        Ok(())
    }

    pub async fn close(&self) {
        match self {
            Self::Postgres(p) => p.close().await,
            Self::Sqlite(p) => p.close().await,
        }
    }
}

fn prefixed_value(prefix: &str, name: &str, default: &str) -> String {
    env::var(format!("{prefix}{name}")).unwrap_or_else(|_| default.into())
}

fn global_value(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

fn sqlite_settings(prefix: &str) -> Result<DatabaseSettings> {
    let path = prefixed_value(prefix, "SQLITE_PATH", "");
    ensure!(
        !path.trim().is_empty(),
        "SQLITE_PATH is required for SQLite"
    );
    Ok(DatabaseSettings::Sqlite(path.into()))
}

fn postgres_settings() -> Result<DatabaseSettings> {
    let host = global_value("POSTGRES_HOST", "postgres");
    let username = global_value("POSTGRES_USERNAME", "postgres");
    let database = global_value("POSTGRES_DATABASE", "briareus");
    let password = Zeroizing::new(global_value("POSTGRES_PASSWORD", ""));
    let port = global_value("POSTGRES_PORT", "5432")
        .parse()
        .map_err(|_| anyhow!("invalid POSTGRES_PORT"))?;
    validate_postgres_settings(&host, port, &username, &password, &database)?;
    Ok(DatabaseSettings::Postgres {
        host,
        port,
        username,
        password,
        database,
    })
}

fn validate_postgres_settings(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    database: &str,
) -> Result<()> {
    ensure!(port != 0, "invalid POSTGRES_PORT");
    ensure!(
        !host.is_empty() && !username.is_empty() && !database.is_empty() && !password.is_empty(),
        "missing PostgreSQL bootstrap settings"
    );
    Ok(())
}

async fn connect_postgres(
    host: String,
    port: u16,
    username: String,
    password: Zeroizing<String>,
    database: String,
) -> Result<Database> {
    let options = postgres_options(&host, port, &username, &password, &database);
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(10))
        .connect_with(options)
        .await
        .map_err(|_| anyhow!("PostgreSQL connection unavailable"))?;
    Ok(Database::Postgres(pool))
}

fn postgres_options(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    database: &str,
) -> PgConnectOptions {
    PgConnectOptions::new_without_pgpass()
        .host(host)
        .port(port)
        .username(username)
        .password(password)
        .database(database)
        .options([("search_path", "skills_manager")])
}

async fn connect_sqlite(path: PathBuf) -> Result<Database> {
    let memory = path.to_str() == Some(":memory:");
    let options = SqliteConnectOptions::new()
        .filename(&path)
        .in_memory(memory)
        .create_if_missing(true)
        .foreign_keys(true)
        .busy_timeout(Duration::from_secs(15));
    let pool = SqlitePoolOptions::new()
        .max_connections(if memory { 1 } else { 5 })
        .acquire_timeout(Duration::from_secs(20))
        .connect_with(options)
        .await
        .map_err(|_| anyhow!("SQLite connection unavailable"))?;
    Ok(Database::Sqlite(pool))
}

async fn initialize_empty_sqlite(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin().await?;
    require_empty_sqlite(&mut tx).await?;
    initialize_sqlite_schema(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn require_empty_sqlite(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<()> {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
    )
    .fetch_one(&mut **tx)
    .await?;
    ensure!(
        count == 0,
        "Skills Manager initialization requires an empty database"
    );
    Ok(())
}

async fn initialize_sqlite_schema(connection: &mut SqliteConnection) -> Result<()> {
    for (schema, error) in [
        (
            include_str!("schema.sql"),
            "Skills Manager schema initialization failed",
        ),
        (
            include_str!("webhook.sql"),
            "Skills Manager webhook schema initialization failed",
        ),
        (
            include_str!("polling.sql"),
            "Skills Manager polling schema initialization failed",
        ),
    ] {
        apply_sqlite_schema(connection, schema, error).await?;
    }
    Ok(())
}

async fn apply_sqlite_schema(
    connection: &mut SqliteConnection,
    schema: &'static str,
    error: &'static str,
) -> Result<()> {
    sqlx::raw_sql(schema)
        .execute(&mut *connection)
        .await
        .map_err(|_| anyhow!(error))?;
    Ok(())
}

async fn prepare_postgres_webhooks(pool: &PgPool) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736005)")
        .execute(&mut *tx)
        .await?;
    for schema in [include_str!("webhook.sql"), include_str!("polling.sql")] {
        sqlx::raw_sql(schema).execute(&mut *tx).await?;
    }
    migrate_postgres_polling(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn migrate_postgres_polling(connection: &mut PgConnection) -> Result<()> {
    sqlx::query("ALTER TABLE skill_poll_configs ADD COLUMN IF NOT EXISTS last_success_at BIGINT NOT NULL DEFAULT 0")
        .execute(&mut *connection).await?;
    sqlx::query("UPDATE skill_poll_configs SET last_success_at=last_checked_at WHERE last_success_at=0 AND last_status IN ('updated','unchanged')")
        .execute(&mut *connection).await?;
    Ok(())
}

async fn prepare_sqlite_webhooks(pool: &SqlitePool) -> Result<()> {
    for schema in [include_str!("webhook.sql"), include_str!("polling.sql")] {
        sqlx::raw_sql(schema).execute(pool).await?;
    }
    ensure_sqlite_poll_success_column(pool).await
}

async fn ensure_sqlite_poll_success_column(pool: &SqlitePool) -> Result<()> {
    if sqlite_has_poll_success_column(pool).await? {
        return Ok(());
    }
    migrate_sqlite_poll_success(pool).await
}

async fn sqlite_has_poll_success_column(pool: &SqlitePool) -> Result<bool> {
    let columns: Vec<(i64, String, String, i64, Option<String>, i64)> =
        sqlx::query_as("PRAGMA table_info(skill_poll_configs)")
            .fetch_all(pool)
            .await?;
    Ok(columns
        .iter()
        .any(|(_, name, _, _, _, _)| name == "last_success_at"))
}

async fn migrate_sqlite_poll_success(pool: &SqlitePool) -> Result<()> {
    sqlx::query(
        "ALTER TABLE skill_poll_configs ADD COLUMN last_success_at BIGINT NOT NULL DEFAULT 0",
    )
    .execute(pool)
    .await?;
    sqlx::query("UPDATE skill_poll_configs SET last_success_at=last_checked_at WHERE last_status IN ('updated','unchanged')")
        .execute(pool).await?;
    Ok(())
}
