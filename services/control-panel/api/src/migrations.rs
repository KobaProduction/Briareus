//! Immutable native baseline and explicit forward schema transition.
//! Adopt the fully migrated predecessor only after exact schema verification.
//! All DDL and marker replacement share the original transaction lock.
use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;
use sqlx::{PgConnection, Row, SqliteConnection};

use crate::database::Database;

const BASELINE: &str = "0001_initial";
const NO_MCP_TIMEOUT: &str = "0002_remove_mcp_timeout";
const ANALYZER_R: &str = "0003_analyzer_r_identity";
const PROVIDER_COMMIT_IDENTITY: &str = "0004_git_commit_identity";
const ACCOUNT_IDENTITY: &str = "0005_account_commit_identity";
const SKILLS_REGISTRY: &str = "0006_skills_registry";
const SIGNOZ_POLICY: &str = "0007_signoz_alert_policy";
const AUDIT_HEAD: &str = "0008_retire_panel_audit";
pub const HEAD: &str = "0009_retire_panel_compat";
const RETIRE_COMPAT: &str = include_str!("../migrations/0009_retire_panel_compat.sql");
const RETIRE_AUDIT: &str = include_str!("../migrations/0008_retire_panel_audit.sql");
const CREATE_SIGNOZ_POLICY: &str = include_str!("../migrations/0007_signoz_alert_policy.sql");
const CREATE_SKILLS: &str = include_str!("../migrations/0006_skills_registry.sql");
const ADD_ACCOUNT_COMMIT_IDENTITY: &str =
    include_str!("../migrations/0005_account_commit_identity.sql");
const ADD_COMMIT_IDENTITY: &str = include_str!("../migrations/0004_git_commit_identity.sql");
const RENAME_ANALYZER_R: &str = include_str!("../migrations/0003_analyzer_r_identity.sql");
const REMOVE_MCP_TIMEOUT: &str = include_str!("../migrations/0002_remove_mcp_timeout.sql");
const LOCK: i64 = 7_109_453_619_238;
const MARKER: &str = "control_panel_schema";
const PREVIOUS_MARKER: &str = "alembic_version";
const PREVIOUS_HEAD: &str = "0004_grafana_policy";
const PG_SQL: &str = include_str!("../migrations/postgresql/0001_initial.sql");
const SQLITE_SQL: &str = include_str!("../migrations/sqlite/0001_initial.sql");
const CREATE_MARKER: &str =
    "CREATE TABLE control_panel_schema (version VARCHAR(32) NOT NULL PRIMARY KEY)";

#[derive(Clone, Debug, Deserialize)]
struct Table {
    name: String,
    columns: Vec<Column>,
    indexes: Vec<Index>,
}

#[derive(Clone, Debug, Deserialize)]
struct Column {
    name: String,
    kind: String,
    sqlite_kind: String,
    nullable: bool,
    pk: bool,
    serial: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
struct Index {
    name: String,
    columns: Vec<String>,
    unique: bool,
}

fn schema() -> Result<Vec<Table>> {
    Ok(serde_json::from_str(include_str!(
        "../migrations/schema.json"
    ))?)
}

fn marker(name: &str, column: &str) -> Table {
    Table {
        name: name.into(),
        columns: vec![Column {
            name: column.into(),
            kind: "character varying(32)".into(),
            sqlite_kind: "varchar(32)".into(),
            nullable: false,
            pk: true,
            serial: false,
        }],
        indexes: vec![],
    }
}

enum Start {
    Fresh,
    Existing,
    Adopt,
}

fn classify(tables: &[String]) -> Result<Start> {
    let native = tables.iter().any(|t| t == MARKER);
    let previous = tables.iter().any(|t| t == PREVIOUS_MARKER);
    match (native, previous) {
        (true, false) => Ok(Start::Existing),
        (false, true) => Ok(Start::Adopt),
        (false, false) if tables.is_empty() => Ok(Start::Fresh),
        _ => Err(anyhow!(
            "unversioned or ambiguous Control Panel schema; explicit recovery required"
        )),
    }
}

fn require_version(rows: Vec<String>, expected: &str) -> Result<()> {
    ensure!(
        rows.len() == 1 && rows[0] == expected,
        "unsupported Control Panel schema version; baseline adoption requires the fully migrated predecessor"
    );
    Ok(())
}

fn mismatch(table: &str) -> anyhow::Error {
    anyhow!("Control Panel schema differs from revision: {table}")
}

const PG_TABLES: &str = "SELECT tablename::text FROM pg_catalog.pg_tables WHERE schemaname=current_schema() ORDER BY tablename";
const SQLITE_TABLES: &str =
    "SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name";

async fn pg_validate(conn: &mut PgConnection, expected: &[Table]) -> Result<()> {
    let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::integer")
        .fetch_one(&mut *conn)
        .await?;
    let names: Vec<String> = sqlx::query_scalar(PG_TABLES).fetch_all(&mut *conn).await?;
    ensure!(
        names.iter().eq(expected.iter().map(|t| &t.name)),
        "Control Panel schema has unexpected or missing tables"
    );
    for table in expected {
        let rows=sqlx::query("SELECT a.attname::text AS name, pg_catalog.format_type(a.atttypid,a.atttypmod) AS kind, NOT a.attnotnull AS nullable, pg_get_expr(d.adbin,d.adrelid) AS default_value, a.attgenerated::text AS generated, a.attidentity::text AS identity FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid JOIN pg_namespace n ON n.oid=c.relnamespace LEFT JOIN pg_attrdef d ON d.adrelid=a.attrelid AND d.adnum=a.attnum WHERE n.nspname=current_schema() AND c.relname=$1 AND a.attnum>0 AND NOT a.attisdropped ORDER BY a.attname")
            .bind(&table.name).fetch_all(&mut *conn).await?;
        ensure!(rows.len() == table.columns.len(), mismatch(&table.name));
        for (row, col) in rows.iter().zip(&table.columns) {
            let default: Option<String> = row.try_get("default_value")?;
            let default_expected = col
                .serial
                .then(|| format!("nextval('{}_{}_seq'::regclass)", table.name, col.name));
            ensure!(
                row.try_get::<String, _>("name")? == col.name
                    && row.try_get::<String, _>("kind")? == col.kind
                    && row.try_get::<bool, _>("nullable")? == col.nullable
                    && default == default_expected
                    && row.try_get::<String, _>("generated")?.is_empty()
                    && row.try_get::<String, _>("identity")?.is_empty(),
                mismatch(&table.name)
            );
        }
        let constraints=sqlx::query("SELECT x.contype::text AS kind, ARRAY(SELECT a.attname::text FROM unnest(x.conkey) WITH ORDINALITY AS k(num,ord) JOIN pg_attribute a ON a.attrelid=x.conrelid AND a.attnum=k.num ORDER BY k.ord) AS columns, x.condeferrable AS deferred, x.convalidated AS validated, COALESCE((to_jsonb(x)->>'conenforced')::boolean, TRUE) AS enforced FROM pg_constraint x JOIN pg_class c ON c.oid=x.conrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname=current_schema() AND c.relname=$1")
            .bind(&table.name).fetch_all(&mut *conn).await?;
        let pk: Vec<String> = table
            .columns
            .iter()
            .filter(|c| c.pk)
            .map(|c| c.name.clone())
            .collect();
        // PostgreSQL 18 stores NOT NULL constraints in pg_constraint.
        // Earlier versions represent them only through pg_attribute.attnotnull,
        // which is already checked above. Compare both representations exactly.
        let mut primary_seen = false;
        let mut not_null = std::collections::BTreeSet::new();
        for row in &constraints {
            let kind: String = row.try_get("kind")?;
            let columns: Vec<String> = row.try_get("columns")?;
            ensure!(
                !row.try_get::<bool, _>("deferred")?
                    && row.try_get::<bool, _>("validated")?
                    && row.try_get::<bool, _>("enforced")?,
                mismatch(&table.name)
            );
            match kind.as_str() {
                "p" if !primary_seen && columns == pk => primary_seen = true,
                "n" if version >= 180000 && columns.len() == 1 => {
                    ensure!(
                        table
                            .columns
                            .iter()
                            .any(|c| c.name == columns[0] && !c.nullable)
                            && not_null.insert(columns[0].clone()),
                        mismatch(&table.name)
                    );
                }
                _ => return Err(mismatch(&table.name)),
            }
        }
        ensure!(primary_seen, mismatch(&table.name));
        if version >= 180000 {
            let required = table
                .columns
                .iter()
                .filter(|c| !c.nullable)
                .map(|c| c.name.clone())
                .collect::<std::collections::BTreeSet<_>>();
            ensure!(not_null == required, mismatch(&table.name));
        }
        let indexes=sqlx::query("SELECT i.relname::text AS name, x.indisunique AS unique_index, x.indisvalid AND x.indisready AND x.indpred IS NULL AND x.indexprs IS NULL AND x.indnkeyatts=x.indnatts AND am.amname='btree' AS plain, ARRAY(SELECT a.attname::text FROM unnest(x.indkey::smallint[]) WITH ORDINALITY AS k(num,ord) JOIN pg_attribute a ON a.attrelid=x.indrelid AND a.attnum=k.num ORDER BY k.ord) AS columns FROM pg_index x JOIN pg_class c ON c.oid=x.indrelid JOIN pg_namespace n ON n.oid=c.relnamespace JOIN pg_class i ON i.oid=x.indexrelid JOIN pg_am am ON am.oid=i.relam WHERE n.nspname=current_schema() AND c.relname=$1 AND NOT x.indisprimary ORDER BY i.relname")
            .bind(&table.name).fetch_all(&mut *conn).await?;
        let mut actual = Vec::new();
        for row in indexes {
            ensure!(row.try_get::<bool, _>("plain")?, mismatch(&table.name));
            actual.push(Index {
                name: row.try_get("name")?,
                columns: row.try_get("columns")?,
                unique: row.try_get("unique_index")?,
            });
        }
        ensure!(actual == table.indexes, mismatch(&table.name));
    }
    Ok(())
}

async fn sqlite_validate(conn: &mut SqliteConnection, expected: &[Table]) -> Result<()> {
    let names: Vec<String> = sqlx::query_scalar(SQLITE_TABLES)
        .fetch_all(&mut *conn)
        .await?;
    ensure!(
        names.iter().eq(expected.iter().map(|t| &t.name)),
        "Control Panel schema has unexpected or missing tables"
    );
    for table in expected {
        let rows=sqlx::query("SELECT name, type AS kind, \"notnull\" AS required, dflt_value, pk, hidden FROM pragma_table_xinfo(?) ORDER BY name")
            .bind(&table.name).fetch_all(&mut *conn).await?;
        ensure!(rows.len() == table.columns.len(), mismatch(&table.name));
        for (row, col) in rows.iter().zip(&table.columns) {
            ensure!(
                row.try_get::<String, _>("name")? == col.name
                    && row.try_get::<String, _>("kind")?.to_ascii_lowercase() == col.sqlite_kind
                    && (row.try_get::<i64, _>("required")? == 0) == col.nullable
                    && row.try_get::<Option<String>, _>("dflt_value")?.is_none()
                    && (row.try_get::<i64, _>("pk")? == 1) == col.pk
                    && row.try_get::<i64, _>("hidden")? == 0,
                mismatch(&table.name)
            );
        }
        let ddl: String =
            sqlx::query_scalar("SELECT sql FROM sqlite_schema WHERE type='table' AND name=?")
                .bind(&table.name)
                .fetch_one(&mut *conn)
                .await?;
        // These immutable definitions have no additional table checks,
        // collation, foreign keys, generated columns or conflict policies.
        let tokens: Vec<_> = ddl
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .map(str::to_ascii_uppercase)
            .collect();
        ensure!(
            !tokens.iter().any(|t| matches!(
                t.as_str(),
                "CHECK"
                    | "REFERENCES"
                    | "COLLATE"
                    | "GENERATED"
                    | "CONFLICT"
                    | "WITHOUT"
                    | "STRICT"
            )),
            mismatch(&table.name)
        );
        let rows=sqlx::query("SELECT name, \"unique\" AS unique_index, origin, partial FROM pragma_index_list(?) ORDER BY name").bind(&table.name).fetch_all(&mut *conn).await?;
        let mut actual = Vec::new();
        for row in rows {
            let origin: String = row.try_get("origin")?;
            if origin == "pk" {
                continue;
            }
            ensure!(
                origin == "c" && row.try_get::<i64, _>("partial")? == 0,
                mismatch(&table.name)
            );
            let name: String = row.try_get("name")?;
            let cols=sqlx::query("SELECT name, cid, \"desc\" AS descending, coll FROM pragma_index_xinfo(?) WHERE key=1 ORDER BY seqno").bind(&name).fetch_all(&mut *conn).await?;
            let mut columns = Vec::new();
            for c in cols {
                ensure!(
                    c.try_get::<i64, _>("cid")? >= 0
                        && c.try_get::<i64, _>("descending")? == 0
                        && c.try_get::<String, _>("coll")? == "BINARY",
                    mismatch(&table.name)
                );
                columns.push(c.try_get("name")?);
            }
            actual.push(Index {
                name,
                columns,
                unique: row.try_get::<i64, _>("unique_index")? != 0,
            });
        }
        ensure!(actual == table.indexes, mismatch(&table.name));
    }
    Ok(())
}

async fn retire_pg(conn: &mut PgConnection, old: &[Table], new: &[Table]) -> Result<()> {
    pg_validate(conn, old).await?;
    sqlx::raw_sql(RETIRE_AUDIT).execute(&mut *conn).await?;
    pg_validate(conn, new).await
}

async fn retire_sqlite(conn: &mut SqliteConnection, old: &[Table], new: &[Table]) -> Result<()> {
    sqlite_validate(conn, old).await?;
    sqlx::raw_sql(RETIRE_AUDIT).execute(&mut *conn).await?;
    sqlite_validate(conn, new).await
}

// Static source/owner identifiers only. No caller-controlled SQL names.
const ACCOUNT_CUTOVERS: &[(&str, &str)] = &[
    ("github_accounts", "github_hand"),
    ("gitlab_accounts", "gitlab_hand"),
    ("coolify_accounts", "coolify_hand"),
    ("grafana_accounts", "grafana_hand"),
    ("signoz_accounts", "signoz_hand"),
];

async fn require_owner_accounts(conn: &mut PgConnection, legacy: &str, owner: &str) -> Result<()> {
    let count_sql = format!("SELECT count(*) FROM public.{legacy}");
    let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count_sql.as_str()))
        .fetch_one(&mut *conn)
        .await?;
    if count == 0 {
        return Ok(());
    }
    let table = format!("{owner}.owner_accounts");
    let state = format!("{owner}.account_ownership_state");
    let present: bool =
        sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL AND to_regclass($2) IS NOT NULL")
            .bind(&table)
            .bind(&state)
            .fetch_one(&mut *conn)
            .await?;
    ensure!(present, "account ownership is not migrated: {owner}");
    let active_sql = format!("SELECT active FROM {state} WHERE id=1");
    let active: Option<bool> = sqlx::query_scalar(sqlx::AssertSqlSafe(active_sql.as_str()))
        .fetch_optional(&mut *conn)
        .await?;
    ensure!(
        active == Some(true),
        "account ownership is inactive: {owner}"
    );
    let missing_sql = format!(
        "SELECT count(*) FROM public.{legacy} p LEFT JOIN {table} o ON p.id=o.id WHERE o.id IS NULL"
    );
    let missing: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(missing_sql.as_str()))
        .fetch_one(&mut *conn)
        .await?;
    ensure!(missing == 0, "unmigrated legacy accounts remain: {legacy}");
    Ok(())
}

async fn require_skills_owner(conn: &mut PgConnection) -> Result<()> {
    let old_count: i64 = sqlx::query_scalar("SELECT count(*) FROM public.skill_sources")
        .fetch_one(&mut *conn)
        .await?;
    if old_count == 0 {
        return Ok(());
    }
    let present: bool = sqlx::query_scalar(
        "SELECT to_regclass('skills_manager.skill_sources') IS NOT NULL AND to_regclass('skills_manager.skills_manager_schema') IS NOT NULL",
    ).fetch_one(&mut *conn).await?;
    ensure!(present, "Skills Manager owner schema is not migrated");
    let versions: Vec<String> =
        sqlx::query_scalar("SELECT version FROM skills_manager.skills_manager_schema")
            .fetch_all(&mut *conn)
            .await?;
    ensure!(
        versions == ["0001_registry"],
        "Skills Manager owner schema is invalid"
    );
    let missing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM public.skill_sources p LEFT JOIN skills_manager.skill_sources o ON p.id=o.id WHERE o.id IS NULL",
    ).fetch_one(&mut *conn).await?;
    ensure!(missing == 0, "unmigrated Skills Manager sources remain");
    Ok(())
}

async fn require_owner_cutovers(conn: &mut PgConnection) -> Result<()> {
    for &(legacy, owner) in ACCOUNT_CUTOVERS {
        require_owner_accounts(conn, legacy, owner).await?;
    }
    require_skills_owner(conn).await
}

async fn compat_pg(conn: &mut PgConnection, old: &[Table], new: &[Table]) -> Result<()> {
    pg_validate(conn, old).await?;
    require_owner_cutovers(conn).await?;
    sqlx::raw_sql(RETIRE_COMPAT).execute(&mut *conn).await?;
    pg_validate(conn, new).await
}

async fn compat_sqlite(conn: &mut SqliteConnection, old: &[Table], new: &[Table]) -> Result<()> {
    sqlite_validate(conn, old).await?;
    sqlx::raw_sql(RETIRE_COMPAT).execute(&mut *conn).await?;
    sqlite_validate(conn, new).await
}

fn expected_with(marker_table: Table) -> Result<Vec<Table>> {
    let mut tables = schema()?;
    tables.push(marker_table);
    tables.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(tables)
}

struct SchemaStates {
    baseline: Vec<Table>,
    native: Vec<Table>,
    provider_identity: Vec<Table>,
    account_identity: Vec<Table>,
    skills: Vec<Table>,
    signoz: Vec<Table>,
    audit: Vec<Table>,
    current: Vec<Table>,
    predecessor: Vec<Table>,
}

fn retired_compat_table(name: &str) -> bool {
    matches!(
        name,
        "browser_runtime_settings"
            | "coolify_accounts"
            | "github_accounts"
            | "github_runtime_settings"
            | "gitlab_accounts"
            | "gitlab_runtime_settings"
            | "grafana_accounts"
            | "grafana_runtime_settings"
            | "runtime_settings"
            | "signoz_accounts"
            | "signoz_runtime_settings"
            | "skill_sources"
            | "skill_revisions"
    )
}

fn schema_states() -> Result<SchemaStates> {
    let baseline = expected_with(marker(MARKER, "version"))?;
    let mut native = expected_with(marker(MARKER, "version"))?;
    native.retain(|table| table.name != "mcp_runtime_settings");
    let mut provider_identity = expected_with(marker(MARKER, "version"))?;
    provider_identity.retain(|table| table.name != "mcp_runtime_settings");
    for table in &mut provider_identity {
        if matches!(
            table.name.as_str(),
            "github_runtime_settings" | "gitlab_runtime_settings"
        ) {
            for name in ["commit_name", "commit_email"] {
                table.columns.push(Column {
                    name: name.into(),
                    kind: "text".into(),
                    sqlite_kind: "text".into(),
                    nullable: true,
                    pk: false,
                    serial: false,
                });
            }
            table.columns.sort_by(|a, b| a.name.cmp(&b.name));
        }
    }
    let mut account_identity = expected_with(marker(MARKER, "version"))?;
    account_identity.retain(|table| table.name != "mcp_runtime_settings");
    for table in &mut account_identity {
        if matches!(
            table.name.as_str(),
            "github_runtime_settings"
                | "gitlab_runtime_settings"
                | "github_accounts"
                | "gitlab_accounts"
        ) {
            for name in ["commit_name", "commit_email"] {
                table.columns.push(Column {
                    name: name.into(),
                    kind: "text".into(),
                    sqlite_kind: "text".into(),
                    nullable: true,
                    pk: false,
                    serial: false,
                });
            }
            table.columns.sort_by(|a, b| a.name.cmp(&b.name));
        }
    }
    let mut current = account_identity.clone();
    current.extend(serde_json::from_str::<Vec<Table>>(include_str!(
        "../migrations/skills-schema.json"
    ))?);
    current.sort_by(|a, b| a.name.cmp(&b.name));
    let skills = current.clone();
    current.extend(serde_json::from_str::<Vec<Table>>(include_str!(
        "../migrations/signoz-policy-schema.json"
    ))?);
    current.sort_by(|a, b| a.name.cmp(&b.name));
    let signoz = current.clone();
    current.retain(|table| !matches!(table.name.as_str(), "invocations" | "management_config"));
    let audit = current.clone();
    current.retain(|table| !retired_compat_table(&table.name));
    let predecessor = expected_with(marker(PREVIOUS_MARKER, "version_num"))?;
    Ok(SchemaStates {
        baseline,
        native,
        provider_identity,
        account_identity,
        skills,
        signoz,
        audit,
        current,
        predecessor,
    })
}

// Fast paths for databases already at native 0006–0009. Keep owner
// transition validation and version update inside the caller's transaction.
async fn settle_pg(
    conn: &mut PgConnection,
    versions: &[String],
    skills: &[Table],
    signoz: &[Table],
    audit: &[Table],
    current: &[Table],
) -> Result<bool> {
    if versions == [HEAD] {
        pg_validate(conn, current).await?;
        return Ok(true);
    }
    if versions == [AUDIT_HEAD] {
        compat_pg(conn, audit, current).await?;
    } else if versions == [SIGNOZ_POLICY] {
        retire_pg(conn, signoz, audit).await?;
        compat_pg(conn, audit, current).await?;
    } else if versions == [SKILLS_REGISTRY] {
        pg_validate(conn, skills).await?;
        sqlx::raw_sql(CREATE_SIGNOZ_POLICY)
            .execute(&mut *conn)
            .await?;
        retire_pg(conn, signoz, audit).await?;
        compat_pg(conn, audit, current).await?;
    } else {
        return Ok(false);
    }
    sqlx::query("UPDATE control_panel_schema SET version=$1")
        .bind(HEAD)
        .execute(&mut *conn)
        .await?;
    pg_validate(conn, current).await?;
    Ok(true)
}

async fn settle_sqlite(
    conn: &mut SqliteConnection,
    versions: &[String],
    skills: &[Table],
    signoz: &[Table],
    audit: &[Table],
    current: &[Table],
) -> Result<bool> {
    if versions == [HEAD] {
        sqlite_validate(conn, current).await?;
        return Ok(true);
    }
    if versions == [AUDIT_HEAD] {
        compat_sqlite(conn, audit, current).await?;
    } else if versions == [SIGNOZ_POLICY] {
        retire_sqlite(conn, signoz, audit).await?;
        compat_sqlite(conn, audit, current).await?;
    } else if versions == [SKILLS_REGISTRY] {
        sqlite_validate(conn, skills).await?;
        sqlx::raw_sql(CREATE_SIGNOZ_POLICY)
            .execute(&mut *conn)
            .await?;
        retire_sqlite(conn, signoz, audit).await?;
        compat_sqlite(conn, audit, current).await?;
    } else {
        return Ok(false);
    }
    sqlx::query("UPDATE control_panel_schema SET version=?")
        .bind(HEAD)
        .execute(&mut *conn)
        .await?;
    sqlite_validate(conn, current).await?;
    Ok(true)
}

pub async fn run(db: &Database) -> Result<()> {
    let SchemaStates {
        baseline,
        native,
        provider_identity,
        account_identity,
        skills,
        signoz,
        audit,
        current,
        predecessor,
    } = schema_states()?;
    match db {
        Database::Postgres(pool) => {
            let mut tx = pool.begin().await?;
            sqlx::query("SELECT pg_advisory_xact_lock($1)")
                .bind(LOCK)
                .execute(&mut *tx)
                .await?;
            let tables: Vec<String> = sqlx::query_scalar(PG_TABLES).fetch_all(&mut *tx).await?;
            let (from_baseline, rename_analyzer, add_provider_identity, add_account_identity) =
                match classify(&tables)? {
                    Start::Existing => {
                        let versions: Vec<String> =
                            sqlx::query_scalar("SELECT version FROM control_panel_schema")
                                .fetch_all(&mut *tx)
                                .await?;
                        if settle_pg(&mut tx, &versions, &skills, &signoz, &audit, &current).await?
                        {
                            tx.commit().await?;
                            return Ok(());
                        }
                        if versions.as_slice() == [ACCOUNT_IDENTITY] {
                            (false, false, false, false)
                        } else if versions.as_slice() == [PROVIDER_COMMIT_IDENTITY] {
                            (false, false, false, true)
                        } else if versions.as_slice() == [ANALYZER_R] {
                            (false, false, true, true)
                        } else if versions.as_slice() == [NO_MCP_TIMEOUT] {
                            (false, true, true, true)
                        } else {
                            require_version(versions, BASELINE)?;
                            (true, true, true, true)
                        }
                    }
                    Start::Fresh => {
                        sqlx::raw_sql(PG_SQL).execute(&mut *tx).await?;
                        sqlx::query(CREATE_MARKER).execute(&mut *tx).await?;
                        sqlx::query("INSERT INTO control_panel_schema (version) VALUES ($1)")
                            .bind(BASELINE)
                            .execute(&mut *tx)
                            .await?;
                        (true, true, true, true)
                    }
                    Start::Adopt => {
                        // This is a one-time metadata conversion, not a replay of
                        // the retired revisions. Verify everything before writing.
                        pg_validate(&mut tx, &predecessor).await?;
                        require_version(
                            sqlx::query_scalar("SELECT version_num FROM alembic_version")
                                .fetch_all(&mut *tx)
                                .await?,
                            PREVIOUS_HEAD,
                        )?;
                        sqlx::query(CREATE_MARKER).execute(&mut *tx).await?;
                        sqlx::query("INSERT INTO control_panel_schema (version) VALUES ($1)")
                            .bind(BASELINE)
                            .execute(&mut *tx)
                            .await?;
                        sqlx::query("DROP TABLE alembic_version")
                            .execute(&mut *tx)
                            .await?;
                        (true, true, true, true)
                    }
                };
            // Validate the exact source revision before applying the forward migration.
            if from_baseline {
                pg_validate(&mut tx, &baseline).await?;
                sqlx::raw_sql(REMOVE_MCP_TIMEOUT).execute(&mut *tx).await?;
            }
            if add_provider_identity {
                pg_validate(&mut tx, &native).await?;
                if rename_analyzer {
                    sqlx::raw_sql(RENAME_ANALYZER_R).execute(&mut *tx).await?;
                }
                sqlx::raw_sql(ADD_COMMIT_IDENTITY).execute(&mut *tx).await?;
            }
            if add_account_identity {
                pg_validate(&mut tx, &provider_identity).await?;
                sqlx::raw_sql(ADD_ACCOUNT_COMMIT_IDENTITY)
                    .execute(&mut *tx)
                    .await?;
            }
            pg_validate(&mut tx, &account_identity).await?;
            sqlx::raw_sql(CREATE_SKILLS).execute(&mut *tx).await?;
            sqlx::raw_sql(CREATE_SIGNOZ_POLICY)
                .execute(&mut *tx)
                .await?;
            retire_pg(&mut tx, &signoz, &audit).await?;
            compat_pg(&mut tx, &audit, &current).await?;
            sqlx::query("UPDATE control_panel_schema SET version=$1")
                .bind(HEAD)
                .execute(&mut *tx)
                .await?;
            pg_validate(&mut tx, &current).await?;
            tx.commit().await?;
        }
        Database::Sqlite(pool) => {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            let tables: Vec<String> = sqlx::query_scalar(SQLITE_TABLES)
                .fetch_all(&mut *tx)
                .await?;
            let (from_baseline, rename_analyzer, add_provider_identity, add_account_identity) =
                match classify(&tables)? {
                    Start::Existing => {
                        let versions: Vec<String> =
                            sqlx::query_scalar("SELECT version FROM control_panel_schema")
                                .fetch_all(&mut *tx)
                                .await?;
                        if settle_sqlite(&mut tx, &versions, &skills, &signoz, &audit, &current)
                            .await?
                        {
                            tx.commit().await?;
                            return Ok(());
                        }
                        if versions.as_slice() == [ACCOUNT_IDENTITY] {
                            (false, false, false, false)
                        } else if versions.as_slice() == [PROVIDER_COMMIT_IDENTITY] {
                            (false, false, false, true)
                        } else if versions.as_slice() == [ANALYZER_R] {
                            (false, false, true, true)
                        } else if versions.as_slice() == [NO_MCP_TIMEOUT] {
                            (false, true, true, true)
                        } else {
                            require_version(versions, BASELINE)?;
                            (true, true, true, true)
                        }
                    }
                    Start::Fresh => {
                        sqlx::raw_sql(SQLITE_SQL).execute(&mut *tx).await?;
                        sqlx::query(CREATE_MARKER).execute(&mut *tx).await?;
                        sqlx::query("INSERT INTO control_panel_schema (version) VALUES (?)")
                            .bind(BASELINE)
                            .execute(&mut *tx)
                            .await?;
                        (true, true, true, true)
                    }
                    Start::Adopt => {
                        sqlite_validate(&mut tx, &predecessor).await?;
                        require_version(
                            sqlx::query_scalar("SELECT version_num FROM alembic_version")
                                .fetch_all(&mut *tx)
                                .await?,
                            PREVIOUS_HEAD,
                        )?;
                        sqlx::query(CREATE_MARKER).execute(&mut *tx).await?;
                        sqlx::query("INSERT INTO control_panel_schema (version) VALUES (?)")
                            .bind(BASELINE)
                            .execute(&mut *tx)
                            .await?;
                        sqlx::query("DROP TABLE alembic_version")
                            .execute(&mut *tx)
                            .await?;
                        (true, true, true, true)
                    }
                };
            // Validate the exact source revision before applying the forward migration.
            if from_baseline {
                sqlite_validate(&mut tx, &baseline).await?;
                sqlx::raw_sql(REMOVE_MCP_TIMEOUT).execute(&mut *tx).await?;
            }
            if add_provider_identity {
                sqlite_validate(&mut tx, &native).await?;
                if rename_analyzer {
                    sqlx::raw_sql(RENAME_ANALYZER_R).execute(&mut *tx).await?;
                }
                sqlx::raw_sql(ADD_COMMIT_IDENTITY).execute(&mut *tx).await?;
            }
            if add_account_identity {
                sqlite_validate(&mut tx, &provider_identity).await?;
                sqlx::raw_sql(ADD_ACCOUNT_COMMIT_IDENTITY)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlite_validate(&mut tx, &account_identity).await?;
            sqlx::raw_sql(CREATE_SKILLS).execute(&mut *tx).await?;
            sqlx::raw_sql(CREATE_SIGNOZ_POLICY)
                .execute(&mut *tx)
                .await?;
            retire_sqlite(&mut tx, &signoz, &audit).await?;
            compat_sqlite(&mut tx, &audit, &current).await?;
            sqlx::query("UPDATE control_panel_schema SET version=?")
                .bind(HEAD)
                .execute(&mut *tx)
                .await?;
            sqlite_validate(&mut tx, &current).await?;
            tx.commit().await?;
        }
    }
    Ok(())
}
