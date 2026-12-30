//! Explicit database selection, no silent fallback or credential-bearing logs.
use std::{env, path::PathBuf, time::Duration};

use anyhow::{Result, anyhow, ensure};
use sqlx::{
    PgPool, SqlitePool,
    postgres::{PgConnectOptions, PgPoolOptions},
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use zeroize::Zeroizing;

pub struct PostgresSettings {
    host: String,
    port: u16,
    username: String,
    password: Zeroizing<String>,
    database: String,
}

fn env_value(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

impl PostgresSettings {
    fn from_env() -> Result<Self> {
        let settings = Self {
            host: env_value("POSTGRES_HOST", "postgres"),
            port: env_value("POSTGRES_PORT", "5432")
                .parse()
                .map_err(|_| anyhow!("invalid POSTGRES_PORT"))?,
            username: env_value("POSTGRES_USERNAME", "postgres"),
            password: Zeroizing::new(env_value("POSTGRES_PASSWORD", "")),
            database: env_value("POSTGRES_DATABASE", "briareus"),
        };
        ensure!(settings.port != 0, "invalid POSTGRES_PORT");
        ensure!(
            !settings.host.is_empty()
                && !settings.username.is_empty()
                && !settings.database.is_empty()
                && !settings.password.is_empty(),
            "missing PostgreSQL bootstrap settings"
        );
        Ok(settings)
    }

    fn connect_options(&self) -> PgConnectOptions {
        PgConnectOptions::new_without_pgpass()
            .host(&self.host)
            .port(self.port)
            .username(&self.username)
            .password(&self.password)
            .database(&self.database)
    }
}

pub enum DatabaseSettings {
    Postgres(PostgresSettings),
    Sqlite(PathBuf),
}

impl DatabaseSettings {
    fn sqlite_from_env() -> Result<Self> {
        let path = env_value("CONTROL_PANEL_SQLITE_PATH", "");
        ensure!(
            !path.trim().is_empty(),
            "CONTROL_PANEL_SQLITE_PATH is required for SQLite"
        );
        Ok(Self::Sqlite(path.into()))
    }

    pub fn from_env() -> Result<Self> {
        match env_value("CONTROL_PANEL_DATABASE_BACKEND", "postgresql").as_str() {
            "sqlite" => Self::sqlite_from_env(),
            "postgresql" => Ok(Self::Postgres(PostgresSettings::from_env()?)),
            _ => Err(anyhow!("invalid CONTROL_PANEL_DATABASE_BACKEND")),
        }
    }
}

#[derive(Clone)]
pub enum Database {
    Postgres(PgPool),
    Sqlite(SqlitePool),
}

impl Database {
    async fn connect_postgres(settings: PostgresSettings) -> Result<PgPool> {
        PgPoolOptions::new()
            .max_connections(10)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(settings.connect_options())
            .await
            .map_err(|_| anyhow!("PostgreSQL connection unavailable"))
    }

    fn sqlite_pool(memory: bool) -> SqlitePoolOptions {
        let pool = SqlitePoolOptions::new().acquire_timeout(Duration::from_secs(20));
        if memory {
            // Recycling the only connection drops the entire in-memory schema.
            // Avoid an async ping that could also lose it on a cancelled acquire.
            pool.max_connections(1)
                .idle_timeout(None)
                .max_lifetime(None)
                .test_before_acquire(false)
        } else {
            pool.max_connections(5)
        }
    }

    async fn connect_sqlite(path: PathBuf) -> Result<SqlitePool> {
        // Memory SQLite is single-connection, so all requests see the same database.
        let memory = path.to_str() == Some(":memory:");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .in_memory(memory)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(15));
        Self::sqlite_pool(memory)
            .connect_with(options)
            .await
            .map_err(|_| anyhow!("SQLite connection unavailable"))
    }

    pub async fn connect(settings: DatabaseSettings) -> Result<Self> {
        match settings {
            DatabaseSettings::Postgres(config) => {
                Ok(Self::Postgres(Self::connect_postgres(config).await?))
            }
            DatabaseSettings::Sqlite(path) => Ok(Self::Sqlite(Self::connect_sqlite(path).await?)),
        }
    }

    pub async fn migrate(&self) -> Result<()> {
        crate::migrations::run(self).await
    }

    pub async fn close(&self) {
        match self {
            Self::Postgres(pool) => pool.close().await,
            Self::Sqlite(pool) => pool.close().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_sqlite_keeps_the_schema_between_requests() -> Result<()> {
        let pool = Database::connect_sqlite(":memory:".into()).await?;
        let options = pool.options();
        assert_eq!(options.get_max_connections(), 1);
        assert_eq!(options.get_idle_timeout(), None);
        assert_eq!(options.get_max_lifetime(), None);
        assert!(!options.get_test_before_acquire());
        sqlx::query("CREATE TABLE probe (id INTEGER)")
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO probe VALUES (1)")
            .execute(&pool)
            .await?;
        let id: i64 = sqlx::query_scalar("SELECT id FROM probe")
            .fetch_one(&pool)
            .await?;
        assert_eq!(id, 1);
        pool.close().await;
        Ok(())
    }
}
