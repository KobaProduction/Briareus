//! Disposable-only reconstruction of former Control Panel tables.
//! Production migrations never use these fixtures or any dynamic SQL below.
use super::Database;

fn historical_baseline(db: &Database) -> &'static str {
    match db {
        Database::Postgres(_) => include_str!("../../migrations/postgresql/0001_initial.sql"),
        Database::Sqlite(_) => include_str!("../../migrations/sqlite/0001_initial.sql"),
    }
}

fn split(source: &str) -> Vec<String> {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n")
        .split(';')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .map(str::to_owned)
        .collect()
}

fn is_legacy(name: &str) -> bool {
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
    )
}

fn legacy_statement(statement: &str) -> bool {
    if let Some(name) = statement.strip_prefix("CREATE TABLE ") {
        return is_legacy(name.split_whitespace().next().unwrap_or(""));
    }
    (statement.starts_with("CREATE UNIQUE INDEX ix_") && statement.contains("_accounts_alias"))
        || (statement.starts_with("CREATE INDEX ix_") && statement.contains("_accounts_enabled"))
        || statement.starts_with("INSERT INTO grafana_runtime_settings")
}

fn legacy_table_ddl(db: &Database) -> Vec<String> {
    let statements = split(historical_baseline(db))
        .into_iter()
        .filter(|statement| legacy_statement(statement))
        .collect::<Vec<_>>();
    assert_eq!(
        statements.len(),
        21,
        "historical Panel account/policy SQL must remain exact"
    );
    statements
}

fn append_historical_policy_steps(statements: &mut Vec<String>) {
    for source in [
        include_str!("../../migrations/0004_git_commit_identity.sql"),
        include_str!("../../migrations/0005_account_commit_identity.sql"),
    ] {
        statements.extend(
            split(source)
                .into_iter()
                .filter(|statement| statement.starts_with("ALTER TABLE ")),
        );
    }
    statements.extend(split(include_str!(
        "../../migrations/0006_skills_registry.sql"
    )));
    statements.extend(split(include_str!(
        "../../migrations/0007_signoz_alert_policy.sql"
    )));
}

async fn execute_postgres(pool: &sqlx::PgPool, statements: &[String]) {
    for statement in statements {
        sqlx::raw_sql(sqlx::AssertSqlSafe(statement.as_str()))
            .execute(pool)
            .await
            .unwrap();
    }
}

async fn execute_sqlite(pool: &sqlx::SqlitePool, statements: &[String]) {
    // Keep the entire fixture on one connection and refresh its schema after migrations.
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("SELECT count(*) FROM sqlite_schema")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    for statement in statements {
        sqlx::raw_sql(sqlx::AssertSqlSafe(statement.as_str()))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

async fn execute_fixture_ddl(db: &Database, statements: &[String]) {
    match db {
        Database::Postgres(pool) => execute_postgres(pool, statements).await,
        Database::Sqlite(pool) => execute_sqlite(pool, statements).await,
    }
}

pub(crate) async fn restore_compat_tables(db: &Database) {
    let mut statements = legacy_table_ddl(db);
    append_historical_policy_steps(&mut statements);
    execute_fixture_ddl(db, &statements).await;
}

const OWNER_ACCOUNT_MAPPINGS: &[(&str, &str)] = &[
    ("github_accounts", "github_hand"),
    ("gitlab_accounts", "gitlab_hand"),
    ("coolify_accounts", "coolify_hand"),
    ("grafana_accounts", "grafana_hand"),
    ("signoz_accounts", "signoz_hand"),
];

async fn legacy_account_ids(pool: &sqlx::PgPool, table: &str) -> Vec<String> {
    let sql = format!("SELECT id FROM public.{table}");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn activate_owner_schema(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, owner: &str) {
    let init = format!("CREATE SCHEMA IF NOT EXISTS {owner}; SET LOCAL search_path TO {owner}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(init.as_str()))
        .execute(&mut **tx)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!(
        "../../../../../shared/provider-accounts/src/schema_postgres.sql"
    ))
    .execute(&mut **tx)
    .await
    .unwrap();
    sqlx::query("UPDATE account_ownership_state SET active=TRUE,generation=1 WHERE id=1")
        .execute(&mut **tx)
        .await
        .unwrap();
}

async fn seed_owner_accounts(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, ids: Vec<String>) {
    for id in ids {
        sqlx::query("INSERT INTO owner_accounts(id,alias,revision,enabled,public_json,encrypted_credential) VALUES($1,$2,1,TRUE,'{}','synthetic-fixture') ON CONFLICT(id) DO NOTHING")
            .bind(&id).bind(&id).execute(&mut **tx).await.unwrap();
    }
}

async fn seed_owner(pool: &sqlx::PgPool, legacy_table: &str, owner: &str) {
    let ids = legacy_account_ids(pool, legacy_table).await;
    if ids.is_empty() {
        return;
    }
    let mut tx = pool.begin().await.unwrap();
    activate_owner_schema(&mut tx, owner).await;
    seed_owner_accounts(&mut tx, ids).await;
    tx.commit().await.unwrap();
}

// Disposable owner-schema admission fixture. Uses the real owner DDL, but
// synthetic identifiers and credentials; no production database is reached.
#[allow(dead_code)]
pub(crate) async fn seed_owner_account_coverage(db: &Database) {
    let Database::Postgres(pool) = db else { return };
    for (legacy, owner) in OWNER_ACCOUNT_MAPPINGS {
        seed_owner(pool, legacy, owner).await;
    }
}

async fn legacy_tables_exist(db: &Database) -> bool {
    match db {
        Database::Postgres(pool) => {
            sqlx::query_scalar("SELECT to_regclass('public.browser_runtime_settings') IS NOT NULL")
                .fetch_one(pool)
                .await
                .unwrap()
        }
        Database::Sqlite(pool) => sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='browser_runtime_settings')",
        )
        .fetch_one(pool)
        .await
        .unwrap(),
    }
}

fn retired_audit_statement(statement: &str) -> bool {
    statement.starts_with("CREATE TABLE invocations (")
        || statement.starts_with("CREATE TABLE management_config (")
        || statement.starts_with("CREATE INDEX ix_invocations_")
}

fn retired_audit_ddl(db: &Database) -> Vec<String> {
    let statements = split(historical_baseline(db))
        .into_iter()
        .filter(|statement| retired_audit_statement(statement))
        .collect::<Vec<_>>();
    assert_eq!(statements.len(), 9, "historical audit DDL drift");
    statements
}

// The same read-only fixture source is compiled into test binaries with
// different migration coverage. Audit DDL is needed only by downgrade suites.
#[allow(dead_code)]
pub(crate) async fn restore_retired_tables(db: &Database) {
    if !legacy_tables_exist(db).await {
        restore_compat_tables(db).await;
    }
    execute_fixture_ddl(db, &retired_audit_ddl(db)).await;
}
