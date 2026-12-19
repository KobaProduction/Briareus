//! Explicit database selection, no silent fallback or credential-bearing logs.
use std::{env, path::PathBuf, time::Duration};

use anyhow::{Result, anyhow, ensure};
use sqlx::{
    PgPool, SqlitePool,
    postgres::{PgConnectOptions, PgPoolOptions},
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use zeroize::Zeroizing;

pub use crate::workspace_admission::WorkspaceDatabase;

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

    async fn connect_sqlite(path: PathBuf) -> Result<SqlitePool> {
        // Memory SQLite is single-connection, so all requests see the same database.
        let memory = path.to_str() == Some(":memory:");
        let options = SqliteConnectOptions::new()
            .filename(path)
            .in_memory(memory)
            .create_if_missing(true)
            .busy_timeout(Duration::from_secs(15));
        SqlitePoolOptions::new()
            .max_connections(if memory { 1 } else { 5 })
            .acquire_timeout(Duration::from_secs(20))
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

    pub async fn open_workspace_admission(&self) -> Result<WorkspaceDatabase> {
        crate::workspace_admission::open_owner_db(self).await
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
