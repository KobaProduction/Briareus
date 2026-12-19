use crate::{admin::ApiError, database::Database};
use sqlx::{PgPool, SqlitePool};

pub(super) enum DatabaseSide {
    Pg(PgPool),
    Lite(SqlitePool),
}

macro_rules! table {
    ($name:literal) => {concat!("CREATE TABLE IF NOT EXISTS ", $name,
        " (node TEXT NOT NULL, target TEXT NOT NULL, revision INTEGER NOT NULL CHECK (revision > 0),",
        " limits TEXT NOT NULL, actor TEXT NOT NULL, at_seconds BIGINT NOT NULL, PRIMARY KEY(node,target,revision))")};
}
macro_rules! read {
    ($name:literal) => {
        concat!(
            "SELECT revision,limits FROM ",
            $name,
            " WHERE node=$1 AND target=$2 ORDER BY revision DESC LIMIT 1"
        )
    };
}
macro_rules! save {
    ($name:literal) => {
        concat!(
            "INSERT INTO ",
            $name,
            " (node,target,revision,limits,actor,at_seconds)",
            " SELECT $1,$2,$3,$4,$5,$6 WHERE (SELECT COALESCE(MAX(revision),0) FROM ",
            $name,
            " WHERE node=$1 AND target=$2)=$3-1 ON CONFLICT (node,target,revision) DO NOTHING"
        )
    };
}
pub(super) const SQL_GET_PG: &str = read!("control_panel_resources.drafts");
pub(super) const SQL_GET_LITE: &str = read!("drafts");
pub(super) const SQL_SAVE_PG: &str = save!("control_panel_resources.drafts");
pub(super) const SQL_SAVE_LITE: &str = save!("drafts");

impl DatabaseSide {
    pub(super) async fn postgres(pool: &PgPool) -> Result<Self, ApiError> {
        let mut tx = pool.begin().await.map_err(|_| ApiError::unavailable())?;
        sqlx::query("SELECT pg_advisory_xact_lock(29379100591247)")
            .execute(&mut *tx)
            .await
            .map_err(|_| ApiError::unavailable())?;
        let before = schema_name(&mut tx).await?;
        sqlx::query("CREATE SCHEMA IF NOT EXISTS control_panel_resources")
            .execute(&mut *tx)
            .await
            .map_err(|_| ApiError::unavailable())?;
        sqlx::query(table!("control_panel_resources.drafts"))
            .execute(&mut *tx)
            .await
            .map_err(|_| ApiError::unavailable())?;
        verify_schema(&mut tx, before.as_deref()).await?;
        tx.commit().await.map_err(|_| ApiError::unavailable())?;
        Ok(Self::Pg(pool.clone()))
    }
    pub(super) async fn sqlite(db: Database) -> Result<Self, ApiError> {
        let Database::Sqlite(pool) = db else {
            return Err(ApiError::unavailable());
        };
        sqlx::query(table!("drafts"))
            .execute(&pool)
            .await
            .map_err(|_| ApiError::unavailable())?;
        Ok(Self::Lite(pool))
    }
}

async fn schema_name(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<Option<String>, ApiError> {
    sqlx::query_scalar("SELECT current_schema()::text")
        .fetch_one(&mut **tx)
        .await
        .map_err(|_| ApiError::unavailable())
}

async fn verify_schema(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    before: Option<&str>,
) -> Result<(), ApiError> {
    let after = schema_name(tx).await?;
    if before != after.as_deref() || after.as_deref() == Some("control_panel_resources") {
        return Err(ApiError::unavailable());
    }
    Ok(())
}
