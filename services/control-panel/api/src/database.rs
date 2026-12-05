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
    pub fn from_env() -> Result<Self> {
        let value = |name: &str, default: &str| env::var(name).unwrap_or_else(|_| default.into());
        match value("CONTROL_PANEL_DATABASE_BACKEND", "postgresql").as_str() {
            "sqlite" => {
                let path = value("CONTROL_PANEL_SQLITE_PATH", "");
                ensure!(
                    !path.trim().is_empty(),
                    "CONTROL_PANEL_SQLITE_PATH is required for SQLite"
                );
                Ok(Self::Sqlite(path.into()))
            }
            "postgresql" => {
                let host = value("POSTGRES_HOST", "postgres");
                let username = value("POSTGRES_USERNAME", "postgres");
                let database = value("POSTGRES_DATABASE", "briareus");
                let password = Zeroizing::new(value("POSTGRES_PASSWORD", ""));
                let port: u16 = value("POSTGRES_PORT", "5432")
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
                    .database(&database);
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

    pub async fn migrate(&self) -> Result<()> {
        crate::migrations::run(self).await
    }

    pub async fn close(&self) {
        match self {
            Self::Postgres(p) => p.close().await,
            Self::Sqlite(p) => p.close().await,
        }
    }
}
