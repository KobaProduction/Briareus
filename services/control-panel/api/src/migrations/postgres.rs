use anyhow::{Result, ensure};
use sqlx::{PgConnection, PgPool, Row, postgres::PgRow};
use std::collections::BTreeSet;

use super::{
    plan::{DatabaseOrigin, MigrationPlan, MigrationRevision, classify},
    schema::{
        ADD_ACCOUNT_COMMIT_IDENTITY, ADD_COMMIT_IDENTITY, BASELINE, CREATE_MARKER,
        CREATE_SIGNOZ_POLICY, CREATE_SKILLS, HEAD, Index, REMOVE_MCP_TIMEOUT, RENAME_ANALYZER_R,
        RETIRE_AUDIT, RETIRE_COMPAT, SchemaStates, Table, mismatch, validate_table_names,
    },
};

const LOCK: i64 = 7_109_453_619_238;
const PG_SQL: &str = include_str!("../../migrations/postgresql/0001_initial.sql");
// Hands own these two shared tables and can initialize them before the Panel.
const PG_TABLES: &str = "SELECT tablename::text FROM pg_catalog.pg_tables
    WHERE schemaname=current_schema()
      AND NOT (schemaname='public' AND tablename IN (
        'agent_guidance_configuration', 'agent_guidance_target_limits'
      ))
    ORDER BY tablename";
const PG_CONSTRAINTS: &str = "SELECT con.contype::text AS kind, ARRAY(SELECT att.attname::text FROM unnest(con.conkey) WITH ORDINALITY AS key(attnum, ord) JOIN pg_attribute att ON att.attrelid=con.conrelid AND att.attnum=key.attnum ORDER BY key.ord) AS columns, con.condeferrable AS deferrable, con.condeferred AS deferred, con.convalidated AS validated, COALESCE((to_jsonb(con)->>'conenforced')::boolean, TRUE) AS enforced FROM pg_constraint con JOIN pg_class c ON c.oid=con.conrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname=current_schema() AND c.relname=$1 ORDER BY con.contype";
const PG_INDEXES: &str = "SELECT ic.relname::text AS name, idx.indisunique AS unique, idx.indisvalid AS valid, idx.indisready AS ready, idx.indpred IS NULL AS plain, idx.indexprs IS NULL AS no_expressions, idx.indnkeyatts=idx.indnatts AS no_included, am.amname::text AS method, ARRAY(SELECT a.attname::text FROM unnest(idx.indkey) WITH ORDINALITY AS key(attnum, ord) JOIN pg_attribute a ON a.attrelid=idx.indrelid AND a.attnum=key.attnum WHERE key.ord<=idx.indnkeyatts ORDER BY key.ord) AS columns FROM pg_index idx JOIN pg_class tc ON tc.oid=idx.indrelid JOIN pg_namespace n ON n.oid=tc.relnamespace JOIN pg_class ic ON ic.oid=idx.indexrelid JOIN pg_am am ON am.oid=ic.relam WHERE n.nspname=current_schema() AND tc.relname=$1 AND NOT idx.indisprimary ORDER BY ic.relname";
const ACCOUNT_CUTOVERS: &[(&str, &str)] = &[
    ("github_accounts", "github_hand"),
    ("gitlab_accounts", "gitlab_hand"),
    ("coolify_accounts", "coolify_hand"),
    ("grafana_accounts", "grafana_hand"),
    ("signoz_accounts", "signoz_hand"),
];

pub(super) async fn run(pool: &PgPool, states: &SchemaStates) -> Result<()> {
    let mut transaction = pool.begin().await?;
    acquire_migration_lock(&mut transaction).await?;
    let tables = table_names(&mut transaction).await?;
    let plan = resolve_plan(&mut transaction, &tables).await?;
    prepare_source(&mut transaction, &plan, states).await?;
    apply_plan(&mut transaction, &plan, states).await?;
    transaction.commit().await?;
    Ok(())
}

async fn acquire_migration_lock(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(LOCK)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

async fn table_names(conn: &mut PgConnection) -> Result<Vec<String>> {
    Ok(sqlx::query_scalar(PG_TABLES).fetch_all(conn).await?)
}

async fn resolve_plan(conn: &mut PgConnection, tables: &[String]) -> Result<MigrationPlan> {
    let origin = classify(tables)?;
    let versions = read_version_rows(conn, origin).await?;
    MigrationPlan::resolve(origin, &versions)
}

async fn read_version_rows(conn: &mut PgConnection, origin: DatabaseOrigin) -> Result<Vec<String>> {
    let query = match origin {
        DatabaseOrigin::Fresh => return Ok(Vec::new()),
        DatabaseOrigin::Existing => "SELECT version FROM control_panel_schema",
        DatabaseOrigin::Adopt => "SELECT version_num FROM alembic_version",
    };
    Ok(sqlx::query_scalar(query).fetch_all(conn).await?)
}

async fn prepare_source(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
    states: &SchemaStates,
) -> Result<()> {
    match plan.origin {
        DatabaseOrigin::Fresh => initialize_baseline(conn).await,
        DatabaseOrigin::Existing => Ok(()),
        DatabaseOrigin::Adopt => adopt_predecessor(conn, &states.predecessor).await,
    }
}

async fn initialize_baseline(conn: &mut PgConnection) -> Result<()> {
    sqlx::raw_sql(PG_SQL).execute(&mut *conn).await?;
    create_marker(conn, BASELINE).await
}

async fn adopt_predecessor(conn: &mut PgConnection, predecessor: &[Table]) -> Result<()> {
    pg_validate(conn, predecessor).await?;
    create_marker(conn, BASELINE).await?;
    sqlx::query("DROP TABLE alembic_version")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn create_marker(conn: &mut PgConnection, version: &str) -> Result<()> {
    sqlx::raw_sql(CREATE_MARKER).execute(&mut *conn).await?;
    sqlx::query("INSERT INTO control_panel_schema(version) VALUES($1)")
        .bind(version)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

async fn apply_plan(
    conn: &mut PgConnection,
    plan: &MigrationPlan,
    states: &SchemaStates,
) -> Result<()> {
    if plan.revision == MigrationRevision::Head {
        return pg_validate(conn, &states.current).await;
    }
    apply_identity_migrations(conn, plan.revision, states).await?;
    apply_owner_migrations(conn, plan.revision, states).await?;
    finalize_migration(conn, &states.current).await
}

async fn apply_legacy_identity_steps(
    conn: &mut PgConnection,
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
    conn: &mut PgConnection,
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
    conn: &mut PgConnection,
    revision: MigrationRevision,
    states: &SchemaStates,
) -> Result<()> {
    apply_legacy_identity_steps(conn, revision, states).await?;
    apply_provider_identity_steps(conn, revision, states).await
}

async fn apply_owner_policy_steps(
    conn: &mut PgConnection,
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
    conn: &mut PgConnection,
    revision: MigrationRevision,
    states: &SchemaStates,
) -> Result<()> {
    if revision <= MigrationRevision::SignozPolicy {
        retire_pg(conn, &states.signoz, &states.audit).await?;
    }
    if revision <= MigrationRevision::AuditHead {
        compat_pg(conn, &states.audit, &states.current).await?;
    }
    Ok(())
}

async fn apply_owner_migrations(
    conn: &mut PgConnection,
    revision: MigrationRevision,
    states: &SchemaStates,
) -> Result<()> {
    apply_owner_policy_steps(conn, revision, states).await?;
    retire_legacy_owner_state(conn, revision, states).await
}

async fn apply_step(
    conn: &mut PgConnection,
    revision: MigrationRevision,
    latest_source: MigrationRevision,
    expected: &[Table],
    migration_sql: &'static str,
) -> Result<()> {
    if revision <= latest_source {
        pg_validate(conn, expected).await?;
        sqlx::raw_sql(migration_sql).execute(&mut *conn).await?;
    }
    Ok(())
}

async fn finalize_migration(conn: &mut PgConnection, current: &[Table]) -> Result<()> {
    sqlx::query("UPDATE control_panel_schema SET version=$1")
        .bind(HEAD)
        .execute(&mut *conn)
        .await?;
    pg_validate(conn, current).await
}

async fn pg_validate(conn: &mut PgConnection, expected: &[Table]) -> Result<()> {
    let version = pg_server_version(conn).await?;
    let names = table_names(conn).await?;
    validate_table_names(&names, expected)?;
    for table in expected {
        pg_validate_table(conn, table, version).await?;
    }
    Ok(())
}

async fn pg_server_version(conn: &mut PgConnection) -> Result<i32> {
    Ok(
        sqlx::query_scalar("SELECT current_setting('server_version_num')::integer")
            .fetch_one(conn)
            .await?,
    )
}

async fn pg_validate_table(conn: &mut PgConnection, table: &Table, version: i32) -> Result<()> {
    pg_validate_columns(conn, table).await?;
    pg_validate_constraints(conn, table, version).await?;
    pg_validate_indexes(conn, table).await
}

async fn pg_validate_columns(conn: &mut PgConnection, table: &Table) -> Result<()> {
    let rows = sqlx::query(
        "SELECT a.attname::text AS name, format_type(a.atttypid,a.atttypmod) AS kind, a.attnotnull AS not_null, a.attidentity::text AS identity, a.attgenerated::text AS generated, pg_get_expr(d.adbin,d.adrelid) AS default_expr FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid JOIN pg_namespace n ON n.oid=c.relnamespace LEFT JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum WHERE n.nspname=current_schema() AND c.relname=$1 AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attname",
    )
    .bind(&table.name)
    .fetch_all(conn)
    .await?;
    ensure!(
        rows.len() == table.columns.len(),
        "column count mismatch: {}",
        table.name
    );
    for (row, column) in rows.iter().zip(&table.columns) {
        validate_pg_column(row, table, column)?;
    }
    Ok(())
}

fn validate_pg_column(row: &PgRow, table: &Table, column: &super::schema::Column) -> Result<()> {
    validate_pg_column_identity(row, table, column)?;
    validate_pg_column_storage(row, table, column)?;
    validate_pg_column_default(row, table, column)
}

fn validate_pg_column_identity(
    row: &PgRow,
    table: &Table,
    column: &super::schema::Column,
) -> Result<()> {
    ensure!(
        row.try_get::<String, _>("name")? == column.name,
        "column name mismatch: {}",
        table.name
    );
    ensure!(
        row.try_get::<String, _>("kind")? == column.kind,
        "column type mismatch: {}.{}",
        table.name,
        column.name
    );
    ensure!(
        row.try_get::<bool, _>("not_null")? != column.nullable,
        "column nullability mismatch: {}.{}",
        table.name,
        column.name
    );
    Ok(())
}

fn validate_pg_column_storage(
    row: &PgRow,
    table: &Table,
    column: &super::schema::Column,
) -> Result<()> {
    ensure!(
        row.try_get::<String, _>("identity")?.is_empty()
            && row.try_get::<String, _>("generated")?.is_empty(),
        "identity or generated column is not supported: {}.{}",
        table.name,
        column.name
    );
    Ok(())
}

fn validate_pg_column_default(
    row: &PgRow,
    table: &Table,
    column: &super::schema::Column,
) -> Result<()> {
    let default: Option<String> = row.try_get("default_expr")?;
    let expected = column
        .serial
        .then(|| format!("nextval('{}_{}_seq'::regclass)", table.name, column.name));
    ensure!(
        default == expected,
        "column default mismatch: {}.{}",
        table.name,
        column.name
    );
    Ok(())
}

async fn pg_validate_constraints(
    conn: &mut PgConnection,
    table: &Table,
    version: i32,
) -> Result<()> {
    let rows = sqlx::query(PG_CONSTRAINTS)
        .bind(&table.name)
        .fetch_all(conn)
        .await?;
    let state = collect_pg_constraints(&rows, table, version)?;
    ensure!(
        state.primary_key_seen,
        "primary key mismatch: {}",
        table.name
    );
    validate_pg_not_null_columns(table, version, &state.not_null_columns)
}

fn collect_pg_constraints(rows: &[PgRow], table: &Table, version: i32) -> Result<ConstraintState> {
    let expected_primary = expected_primary_key(table);
    let mut state = ConstraintState::default();
    for row in rows {
        validate_pg_constraint_flags(row, table)?;
        record_pg_constraint(row, table, version, &expected_primary, &mut state)?;
    }
    Ok(state)
}

fn expected_primary_key(table: &Table) -> Vec<String> {
    table
        .columns
        .iter()
        .filter(|column| column.pk)
        .map(|column| column.name.clone())
        .collect()
}

fn validate_pg_constraint_flags(row: &PgRow, table: &Table) -> Result<()> {
    ensure!(
        !row.try_get::<bool, _>("deferrable")?
            && !row.try_get::<bool, _>("deferred")?
            && row.try_get::<bool, _>("validated")?
            && row.try_get::<bool, _>("enforced")?,
        "constraint state mismatch: {}",
        table.name
    );
    Ok(())
}

fn record_pg_constraint(
    row: &PgRow,
    table: &Table,
    version: i32,
    expected_primary: &[String],
    state: &mut ConstraintState,
) -> Result<()> {
    let kind: String = row.try_get("kind")?;
    let columns: Vec<String> = row.try_get("columns")?;
    match kind.as_str() {
        "p" if !state.primary_key_seen && columns == expected_primary => {
            state.primary_key_seen = true;
        }
        "n" if version >= 180000 => record_pg_not_null(table, &columns, state)?,
        _ => return Err(mismatch(&table.name)),
    }
    Ok(())
}

fn record_pg_not_null(
    table: &Table,
    columns: &[String],
    state: &mut ConstraintState,
) -> Result<()> {
    let [column] = columns else {
        return Err(mismatch(&table.name));
    };
    ensure!(
        table
            .columns
            .iter()
            .any(|entry| entry.name == *column && !entry.nullable)
            && state.not_null_columns.insert(column.clone()),
        "unexpected not-null constraint: {}.{}",
        table.name,
        column
    );
    Ok(())
}

fn validate_pg_not_null_columns(
    table: &Table,
    version: i32,
    actual: &BTreeSet<String>,
) -> Result<()> {
    let expected = if version >= 180000 {
        table
            .columns
            .iter()
            .filter(|column| !column.nullable)
            .map(|column| column.name.clone())
            .collect::<BTreeSet<_>>()
    } else {
        BTreeSet::new()
    };
    ensure!(
        *actual == expected,
        "not-null constraints mismatch: {}",
        table.name
    );
    Ok(())
}

async fn pg_validate_indexes(conn: &mut PgConnection, table: &Table) -> Result<()> {
    let rows = sqlx::query(PG_INDEXES)
        .bind(&table.name)
        .fetch_all(conn)
        .await?;
    let actual = collect_pg_indexes(&rows, table)?;
    ensure!(
        actual == table.indexes,
        "index set mismatch: {}",
        table.name
    );
    Ok(())
}

fn collect_pg_indexes(rows: &[PgRow], table: &Table) -> Result<Vec<Index>> {
    let mut indexes = Vec::new();
    for row in rows {
        validate_pg_index(row, table)?;
        indexes.push(Index {
            name: row.try_get("name")?,
            unique: row.try_get("unique")?,
            columns: row.try_get("columns")?,
        });
    }
    Ok(indexes)
}

fn validate_pg_index(row: &PgRow, table: &Table) -> Result<()> {
    ensure!(
        row.try_get::<bool, _>("valid")?
            && row.try_get::<bool, _>("ready")?
            && row.try_get::<bool, _>("plain")?
            && row.try_get::<bool, _>("no_expressions")?
            && row.try_get::<bool, _>("no_included")?
            && row.try_get::<String, _>("method")? == "btree",
        "unsupported index: {}",
        table.name
    );
    Ok(())
}

async fn retire_pg(conn: &mut PgConnection, from: &[Table], to: &[Table]) -> Result<()> {
    pg_validate(conn, from).await?;
    sqlx::raw_sql(RETIRE_AUDIT).execute(&mut *conn).await?;
    pg_validate(conn, to).await
}

async fn compat_pg(conn: &mut PgConnection, from: &[Table], to: &[Table]) -> Result<()> {
    pg_validate(conn, from).await?;
    require_owner_cutovers(conn).await?;
    sqlx::raw_sql(RETIRE_COMPAT).execute(&mut *conn).await?;
    pg_validate(conn, to).await
}

async fn require_owner_cutovers(conn: &mut PgConnection) -> Result<()> {
    for &(legacy_table, owner_schema) in ACCOUNT_CUTOVERS {
        require_owner_account(conn, legacy_table, owner_schema).await?;
    }
    require_skills_owner(conn).await
}

async fn require_owner_account(
    conn: &mut PgConnection,
    legacy_table: &str,
    owner_schema: &str,
) -> Result<()> {
    if legacy_account_count(conn, legacy_table).await? == 0 {
        return Ok(());
    }
    ensure!(
        owner_account_schema_ready(conn, owner_schema).await?,
        "owner account schema is missing for {legacy_table}"
    );
    ensure!(
        owner_account_state_active(conn, owner_schema).await?,
        "owner account schema is not active for {legacy_table}"
    );
    ensure!(
        missing_owner_account_count(conn, legacy_table, owner_schema).await? == 0,
        "owner account cutover is incomplete for {legacy_table}"
    );
    Ok(())
}

async fn legacy_account_count(conn: &mut PgConnection, legacy_table: &str) -> Result<i64> {
    let sql = format!("SELECT COUNT(*) FROM public.{legacy_table}");
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
        .fetch_one(conn)
        .await?)
}

async fn owner_account_schema_ready(conn: &mut PgConnection, owner_schema: &str) -> Result<bool> {
    let owner_table = format!("{owner_schema}.owner_accounts");
    let state_table = format!("{owner_schema}.account_ownership_state");
    Ok(
        sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL AND to_regclass($2) IS NOT NULL")
            .bind(owner_table)
            .bind(state_table)
            .fetch_one(conn)
            .await?,
    )
}

async fn owner_account_state_active(conn: &mut PgConnection, owner_schema: &str) -> Result<bool> {
    let sql = format!("SELECT active FROM {owner_schema}.account_ownership_state WHERE id=1");
    let active: Option<bool> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
        .fetch_optional(conn)
        .await?;
    Ok(active == Some(true))
}

async fn missing_owner_account_count(
    conn: &mut PgConnection,
    legacy_table: &str,
    owner_schema: &str,
) -> Result<i64> {
    let sql = format!(
        "SELECT COUNT(*) FROM public.{legacy_table} old LEFT JOIN {owner_schema}.owner_accounts current ON current.id=old.id WHERE current.id IS NULL"
    );
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
        .fetch_one(conn)
        .await?)
}

async fn require_skills_owner(conn: &mut PgConnection) -> Result<()> {
    if legacy_skill_source_count(conn).await? == 0 {
        return Ok(());
    }
    ensure!(
        skills_owner_schema_ready(conn).await?,
        "Skills Manager schema is missing"
    );
    ensure!(
        skills_owner_version_active(conn).await?,
        "Skills Manager schema is not active"
    );
    ensure!(
        missing_skill_source_count(conn).await? == 0,
        "Skills Manager cutover is incomplete"
    );
    Ok(())
}

async fn legacy_skill_source_count(conn: &mut PgConnection) -> Result<i64> {
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM public.skill_sources")
            .fetch_one(conn)
            .await?,
    )
}

async fn skills_owner_schema_ready(conn: &mut PgConnection) -> Result<bool> {
    Ok(sqlx::query_scalar(
        "SELECT to_regclass('skills_manager.skill_sources') IS NOT NULL AND to_regclass('skills_manager.skills_manager_schema') IS NOT NULL",
    )
    .fetch_one(conn)
    .await?)
}

async fn skills_owner_version_active(conn: &mut PgConnection) -> Result<bool> {
    let version: Option<String> =
        sqlx::query_scalar("SELECT version FROM skills_manager.skills_manager_schema")
            .fetch_optional(conn)
            .await?;
    Ok(version.as_deref() == Some("0001_registry"))
}

async fn missing_skill_source_count(conn: &mut PgConnection) -> Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT COUNT(*) FROM public.skill_sources legacy LEFT JOIN skills_manager.skill_sources owner ON owner.source_id=legacy.id WHERE owner.source_id IS NULL",
    )
    .fetch_one(conn)
    .await?)
}

#[derive(Default)]
struct ConstraintState {
    primary_key_seen: bool,
    not_null_columns: BTreeSet<String>,
}
