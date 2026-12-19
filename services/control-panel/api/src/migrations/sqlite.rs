use anyhow::{Result, ensure};
use sqlx::{Row, SqliteConnection, SqlitePool};

use super::{
    plan::{DatabaseOrigin, MigrationPlan, MigrationRevision, classify},
    schema::{
        ADD_ACCOUNT_COMMIT_IDENTITY, ADD_COMMIT_IDENTITY, BASELINE, CREATE_MARKER,
        CREATE_SIGNOZ_POLICY, CREATE_SKILLS, CREATE_WORKSPACE_ADMISSION, HEAD, Index,
        REMOVE_MCP_TIMEOUT, RENAME_ANALYZER_R, RETIRE_AUDIT, RETIRE_COMPAT, SchemaStates, Table,
        mismatch, validate_table_names,
    },
};

const SQLITE_SQL: &str = include_str!("../../migrations/sqlite/0001_initial.sql");
const SQLITE_TABLES: &str =
    "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name";

pub(super) async fn run(pool: &SqlitePool, states: &SchemaStates) -> Result<()> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    let tables = table_names(&mut transaction).await?;
    let plan = resolve_plan(&mut transaction, &tables).await?;
    prepare_source(&mut transaction, &plan, states).await?;
    apply_plan(&mut transaction, &plan, states).await?;
    transaction.commit().await?;
    Ok(())
}

async fn table_names(conn: &mut SqliteConnection) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(SQLITE_TABLES).fetch_all(conn).await?)
}

async fn resolve_plan(conn: &mut SqliteConnection, tables: &[String]) -> Result<MigrationPlan> {
    let origin = classify(tables)?;
    let versions = read_version_rows(conn, origin).await?;
    MigrationPlan::resolve(origin, &versions)
}

async fn read_version_rows(
    conn: &mut SqliteConnection,
    origin: DatabaseOrigin,
) -> Result<Vec<String>> {
    let query = match origin {
        DatabaseOrigin::Fresh => return Ok(Vec::new()),
        DatabaseOrigin::Existing => "SELECT version FROM control_panel_schema",
        DatabaseOrigin::Adopt => "SELECT version_num FROM alembic_version",
    };
    Ok(sqlx::query_scalar(query).fetch_all(conn).await?)
}

async fn prepare_source(
    conn: &mut SqliteConnection,
    plan: &MigrationPlan,
    states: &SchemaStates,
) -> Result<()> {
    match plan.origin {
        DatabaseOrigin::Fresh => initialize_baseline(conn).await,
        DatabaseOrigin::Existing => Ok(()),
        DatabaseOrigin::Adopt => adopt_predecessor(conn, &states.predecessor).await,
    }
}

async fn initialize_baseline(conn: &mut SqliteConnection) -> Result<()> {
    sqlx::raw_sql(SQLITE_SQL).execute(&mut *conn).await?;
    create_marker(conn, BASELINE).await
}

async fn adopt_predecessor(conn: &mut SqliteConnection, predecessor: &[Table]) -> Result<()> {
    sqlite_validate(conn, predecessor).await?;
    create_marker(conn, BASELINE).await?;
    sqlx::query("DROP TABLE alembic_version")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn create_marker(conn: &mut SqliteConnection, version: &str) -> Result<()> {
    sqlx::raw_sql(CREATE_MARKER).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO control_panel_schema(version) VALUES(?)")
        .bind(version)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn apply_plan(
    conn: &mut SqliteConnection,
    plan: &MigrationPlan,
    states: &SchemaStates,
) -> Result<()> {
    if plan.revision == MigrationRevision::Head {
        return sqlite_validate(conn, &states.current).await;
    }
    apply_identity_migrations(conn, plan.revision, states).await?;
    apply_owner_migrations(conn, plan.revision, states).await?;
    finalize_migration(conn, &states.current).await
}

async fn apply_legacy_identity_steps(
    conn: &mut SqliteConnection,
    revision: MigrationRevision,
    states: &SchemaStates,
) -> Result<()> {
    apply_step(
        conn,
        revision,
        MigrationRevision::Baseline,
        &states.baseline,
        REMOVE_MCP_TIMEOUT,
    )
    .await?;
    apply_step(
        conn,
        revision,
        MigrationRevision::NoMcpTimeout,
        &states.native,
        RENAME_ANALYZER_R,
    )
    .await
}

async fn apply_provider_identity_steps(
    conn: &mut SqliteConnection,
    revision: MigrationRevision,
    states: &SchemaStates,
) -> Result<()> {
    apply_step(
        conn,
        revision,
        MigrationRevision::AnalyzerR,
        &states.native,
        ADD_COMMIT_IDENTITY,
    )
    .await?;
    apply_step(
        conn,
        revision,
        MigrationRevision::ProviderCommitIdentity,
        &states.provider_identity,
        ADD_ACCOUNT_COMMIT_IDENTITY,
    )
    .await
}

async fn apply_identity_migrations(
    conn: &mut SqliteConnection,
    revision: MigrationRevision,
    states: &SchemaStates,
) -> Result<()> {
    apply_legacy_identity_steps(conn, revision, states).await?;
    apply_provider_identity_steps(conn, revision, states).await
}

async fn apply_owner_policy_steps(
    conn: &mut SqliteConnection,
    revision: MigrationRevision,
    states: &SchemaStates,
) -> Result<()> {
    apply_step(
        conn,
        revision,
        MigrationRevision::AccountIdentity,
        &states.account_identity,
        CREATE_SKILLS,
    )
    .await?;
    apply_step(
        conn,
        revision,
        MigrationRevision::SkillsRegistry,
        &states.skills,
        CREATE_SIGNOZ_POLICY,
    )
    .await
}

async fn retire_legacy_owner_state(
    conn: &mut SqliteConnection,
    revision: MigrationRevision,
    states: &SchemaStates,
) -> Result<()> {
    if revision <= MigrationRevision::SignozPolicy {
        retire_sqlite(conn, &states.signoz, &states.audit).await?;
    }
    if revision <= MigrationRevision::AuditHead {
        compat_sqlite(conn, &states.audit, &states.compat).await?;
    }
    Ok(())
}

async fn apply_owner_migrations(
    conn: &mut SqliteConnection,
    revision: MigrationRevision,
    states: &SchemaStates,
) -> Result<()> {
    apply_owner_policy_steps(conn, revision, states).await?;
    retire_legacy_owner_state(conn, revision, states).await?;
    apply_step(
        conn,
        revision,
        MigrationRevision::CompatHead,
        &states.compat,
        CREATE_WORKSPACE_ADMISSION,
    )
    .await
}

async fn apply_step(
    conn: &mut SqliteConnection,
    revision: MigrationRevision,
    latest_source: MigrationRevision,
    expected: &[Table],
    migration_sql: &'static str,
) -> Result<()> {
    if revision <= latest_source {
        sqlite_validate(conn, expected).await?;
        sqlx::raw_sql(migration_sql).execute(&mut *conn).await?;
    }
    Ok(())
}

async fn finalize_migration(conn: &mut SqliteConnection, current: &[Table]) -> Result<()> {
    sqlx::query("UPDATE control_panel_schema SET version=?")
        .bind(HEAD)
        .execute(&mut *conn)
        .await?;
    sqlite_validate(conn, current).await
}

async fn sqlite_validate(conn: &mut SqliteConnection, expected: &[Table]) -> Result<()> {
    let names = table_names(conn).await?;
    validate_table_names(&names, expected)?;
    for table in expected {
        sqlite_validate_table(conn, table).await?;
    }
    Ok(())
}

async fn sqlite_validate_table(conn: &mut SqliteConnection, table: &Table) -> Result<()> {
    sqlite_validate_columns(conn, table).await?;
    sqlite_validate_definition(conn, table).await?;
    sqlite_validate_indexes(conn, table).await
}

async fn sqlite_validate_columns(conn: &mut SqliteConnection, table: &Table) -> Result<()> {
    let rows = sqlx::query(
        "SELECT name, type AS kind, \"notnull\" AS required, dflt_value, pk, hidden FROM pragma_table_xinfo(?) ORDER BY name",
    )
    .bind(&table.name)
    .fetch_all(conn)
    .await?;
    ensure!(rows.len() == table.columns.len(), mismatch(&table.name));
    for (row, column) in rows.iter().zip(&table.columns) {
        validate_sqlite_column(row, table, column)?;
    }
    Ok(())
}

fn validate_sqlite_column(
    row: &sqlx::sqlite::SqliteRow,
    table: &Table,
    column: &super::schema::Column,
) -> Result<()> {
    ensure!(
        row.try_get::<String, _>("name")? == column.name
            && row.try_get::<String, _>("kind")?.to_ascii_lowercase() == column.sqlite_kind
            && (row.try_get::<i64, _>("required")? == 0) == column.nullable
            && row.try_get::<Option<String>, _>("dflt_value")?.is_none()
            && (row.try_get::<i64, _>("pk")? == 1) == column.pk
            && row.try_get::<i64, _>("hidden")? == 0,
        mismatch(&table.name)
    );
    Ok(())
}

async fn sqlite_validate_definition(conn: &mut SqliteConnection, table: &Table) -> Result<()> {
    let ddl: String =
        sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type='table' AND name=?")
            .bind(&table.name)
            .fetch_one(conn)
            .await?;
    validate_sqlite_definition(&ddl, table)
}

fn validate_sqlite_definition(ddl: &str, table: &Table) -> Result<()> {
    let tokens = ddl
        .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
        .map(str::to_ascii_uppercase);
    ensure!(
        !tokens.into_iter().any(|token| matches!(
            token.as_str(),
            "CHECK" | "REFERENCES" | "COLLATE" | "GENERATED" | "CONFLICT" | "WITHOUT" | "STRICT"
        )),
        mismatch(&table.name)
    );
    Ok(())
}

async fn sqlite_validate_indexes(conn: &mut SqliteConnection, table: &Table) -> Result<()> {
    let rows = sqlx::query(
        "SELECT name, \"unique\" AS unique_index, origin, partial FROM pragma_index_list(?) ORDER BY name",
    )
    .bind(&table.name)
    .fetch_all(&mut *conn)
    .await?;
    let actual = collect_sqlite_indexes(conn, table, &rows).await?;
    ensure!(
        actual == table.indexes,
        "index set mismatch: {}",
        table.name
    );
    Ok(())
}

async fn collect_sqlite_indexes(
    conn: &mut SqliteConnection,
    table: &Table,
    rows: &[sqlx::sqlite::SqliteRow],
) -> Result<Vec<Index>> {
    let mut indexes = Vec::new();
    for row in rows {
        if let Some(index) = read_sqlite_index(conn, table, row).await? {
            indexes.push(index);
        }
    }
    Ok(indexes)
}

async fn read_sqlite_index(
    conn: &mut SqliteConnection,
    table: &Table,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<Option<Index>> {
    let origin: String = row.try_get("origin")?;
    if origin == "pk" {
        return Ok(None);
    }
    ensure!(
        origin == "c" && row.try_get::<i64, _>("partial")? == 0,
        mismatch(&table.name)
    );
    let name: String = row.try_get("name")?;
    let columns = sqlite_index_columns(conn, table, &name).await?;
    Ok(Some(Index {
        name,
        columns,
        unique: row.try_get::<i64, _>("unique_index")? != 0,
    }))
}

async fn sqlite_index_columns(
    conn: &mut SqliteConnection,
    table: &Table,
    name: &str,
) -> Result<Vec<String>> {
    let rows = sqlx::query(
        "SELECT name, cid, \"desc\" AS descending, coll FROM pragma_index_xinfo(?) WHERE key=1 ORDER BY seqno",
    )
    .bind(name)
    .fetch_all(conn)
    .await?;
    let mut columns = Vec::new();
    for row in rows {
        validate_sqlite_index_column(&row, table)?;
        columns.push(row.try_get("name")?);
    }
    Ok(columns)
}

fn validate_sqlite_index_column(row: &sqlx::sqlite::SqliteRow, table: &Table) -> Result<()> {
    ensure!(
        row.try_get::<i64, _>("cid")? >= 0
            && row.try_get::<i64, _>("descending")? == 0
            && row.try_get::<String, _>("coll")? == "BINARY",
        mismatch(&table.name)
    );
    Ok(())
}

async fn retire_sqlite(conn: &mut SqliteConnection, from: &[Table], to: &[Table]) -> Result<()> {
    sqlite_validate(conn, from).await?;
    sqlx::raw_sql(RETIRE_AUDIT).execute(&mut *conn).await?;
    sqlite_validate(conn, to).await
}

async fn compat_sqlite(conn: &mut SqliteConnection, from: &[Table], to: &[Table]) -> Result<()> {
    sqlite_validate(conn, from).await?;
    sqlx::raw_sql(RETIRE_COMPAT).execute(&mut *conn).await?;
    sqlite_validate(conn, to).await
}
