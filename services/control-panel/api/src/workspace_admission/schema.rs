//! Dedicated owner storage. Never adds a table/marker to the strict Panel schema.
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use sqlx::{PgPool, SqlitePool};

use crate::database::{Database, DatabaseSettings};

const SCHEMA: &str = "control_panel_workspace";
const TABLE: &str = "workspace_admission";
const OWNER_LOCK: i64 = 7_109_453_619_241;
const PG_DDL: &str = "
    CREATE SCHEMA IF NOT EXISTS control_panel_workspace;
    CREATE TABLE IF NOT EXISTS control_panel_workspace.workspace_admission (
        node_id TEXT NOT NULL PRIMARY KEY, revision TEXT NOT NULL, state TEXT NOT NULL
    );
";
const SQLITE_DDL: &str = "
    CREATE TABLE IF NOT EXISTS workspace_admission (
        node_id TEXT NOT NULL PRIMARY KEY, revision TEXT NOT NULL, state TEXT NOT NULL
    );
";
const EXPECTED_COLUMNS: [(&str, &str, bool); 3] = [
    ("node_id", "text", true),
    ("revision", "text", true),
    ("state", "text", true),
];

#[derive(Clone)]
pub struct WorkspaceDatabase(pub(crate) Database);

pub(crate) async fn open(core: &Database) -> Result<WorkspaceDatabase> {
    match core {
        Database::Postgres(pool) => {
            init_pg(pool).await?;
            Ok(WorkspaceDatabase(Database::Postgres(pool.clone())))
        }
        Database::Sqlite(pool) => open_sqlite(workspace_sqlite_path(pool)).await,
    }
}

fn workspace_sqlite_path(pool: &SqlitePool) -> PathBuf {
    let options = pool.connect_options();
    let original = options.get_filename();
    if original == Path::new(":memory:") {
        return original.into();
    }
    let mut companion = original.as_os_str().to_os_string();
    companion.push(".workspace-admission.sqlite3");
    companion.into()
}

async fn open_sqlite(path: PathBuf) -> Result<WorkspaceDatabase> {
    let owner = Database::connect(DatabaseSettings::Sqlite(path)).await?;
    let Database::Sqlite(pool) = &owner else {
        unreachable!("explicit SQLite workspace backend");
    };
    init_sqlite(pool).await?;
    Ok(WorkspaceDatabase(owner))
}

fn verify_shape(
    tables: Vec<String>,
    columns: Vec<(String, String, bool)>,
    keys: Vec<String>,
) -> Result<()> {
    ensure!(tables == [TABLE], "workspace owner table inventory differs");
    let actual = columns
        .iter()
        .map(|(name, kind, required)| (name.as_str(), kind.as_str(), *required))
        .collect::<Vec<_>>();
    ensure!(actual == EXPECTED_COLUMNS, "workspace owner columns differ");
    ensure!(keys == ["node_id"], "workspace owner primary key differs");
    Ok(())
}

async fn init_pg(pool: &PgPool) -> Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(OWNER_LOCK)
        .execute(&mut *tx)
        .await?;
    let legacy_schema = current_schema(&mut tx).await?;
    initialize_missing_pg_schema(&mut tx).await?;
    ensure!(
        legacy_schema != SCHEMA && current_schema(&mut tx).await? == legacy_schema,
        "workspace namespace would shadow the legacy Panel schema"
    );
    verify_pg(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn initialize_missing_pg_schema(conn: &mut sqlx::PgConnection) -> Result<()> {
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname=$1)")
            .bind(SCHEMA)
            .fetch_one(&mut *conn)
            .await?;
    if !exists {
        sqlx::raw_sql(PG_DDL).execute(conn).await?;
    }
    Ok(())
}

async fn current_schema(conn: &mut sqlx::PgConnection) -> Result<String> {
    Ok(sqlx::query_scalar("SELECT current_schema()::text")
        .fetch_one(conn)
        .await?)
}

async fn verify_pg(conn: &mut sqlx::PgConnection) -> Result<()> {
    let tables = sqlx::query_scalar(
        "SELECT tablename::text FROM pg_catalog.pg_tables WHERE schemaname=$1 ORDER BY tablename",
    )
    .bind(SCHEMA)
    .fetch_all(&mut *conn)
    .await?;
    let columns = pg_columns(conn).await?;
    let keys = pg_keys(conn).await?;
    verify_shape(tables, columns, keys)
}

async fn pg_columns(conn: &mut sqlx::PgConnection) -> Result<Vec<(String, String, bool)>> {
    Ok(sqlx::query_as(
        "SELECT column_name::text,data_type::text,is_nullable='NO'
         FROM information_schema.columns WHERE table_schema=$1 AND table_name=$2 ORDER BY ordinal_position",
    )
    .bind(SCHEMA)
    .bind(TABLE)
    .fetch_all(conn)
    .await?)
}

async fn pg_keys(conn: &mut sqlx::PgConnection) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(
        "SELECT k.column_name::text FROM information_schema.table_constraints c
         JOIN information_schema.key_column_usage k USING
           (constraint_catalog,constraint_schema,constraint_name,table_schema,table_name)
         WHERE c.table_schema=$1 AND c.table_name=$2 AND c.constraint_type='PRIMARY KEY'
         ORDER BY k.ordinal_position",
    )
    .bind(SCHEMA)
    .bind(TABLE)
    .fetch_all(conn)
    .await?)
}

async fn init_sqlite(pool: &SqlitePool) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::raw_sql(SQLITE_DDL).execute(&mut *tx).await?;
    verify_sqlite(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn verify_sqlite(conn: &mut sqlx::SqliteConnection) -> Result<()> {
    let tables = sqlx::query_scalar(
        "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )
    .fetch_all(&mut *conn)
    .await?;
    let columns = sqlx::query_as(
        r#"SELECT name,lower(type),"notnull" FROM pragma_table_info('workspace_admission') ORDER BY cid"#,
    )
    .fetch_all(&mut *conn)
    .await?;
    let keys = sqlx::query_scalar(
        "SELECT name FROM pragma_table_info('workspace_admission') WHERE pk>0 ORDER BY pk",
    )
    .fetch_all(conn)
    .await?;
    verify_shape(tables, columns, keys)
}
