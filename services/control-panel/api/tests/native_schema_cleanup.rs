//! Forward cleanup retires Panel-owned audit and owner-compatibility tables.
#[path = "native/schema_fixture.rs"]
mod schema_fixture;

use briareus_control_panel_api::{
    database::{Database, DatabaseSettings},
    migrations::HEAD,
};

#[tokio::test]
async fn fresh_and_reopened_sqlite_have_only_active_panel_tables() {
    let (_directory, db) = open_sqlite_file().await;
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    assert_only_active_panel_tables(&db).await;
    db.close().await;
}

#[tokio::test]
async fn old_0007_audit_cleanup_is_atomic_and_retires_legacy_accounts() {
    let db = open_sqlite_memory().await;
    db.migrate().await.unwrap();
    let pool = sqlite_pool(&db);
    seed_0007_cleanup_data(&db, pool).await;
    assert_invalid_cleanup_is_atomic(&db, pool).await;
    restore_sqlite_invocation_index(pool).await;
    assert_sqlite_cleanup_complete(&db, pool).await;
    db.close().await;
}

async fn open_sqlite_file() -> (tempfile::TempDir, Database) {
    let directory = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(
        directory.path().join("test.sqlite3"),
    ))
    .await
    .unwrap();
    (directory, db)
}

async fn open_sqlite_memory() -> Database {
    Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap()
}

fn sqlite_pool(db: &Database) -> &sqlx::SqlitePool {
    match db {
        Database::Sqlite(pool) => pool,
        Database::Postgres(_) => panic!("expected disposable SQLite"),
    }
}

async fn assert_only_active_panel_tables(db: &Database) {
    let pool = sqlite_pool(db);
    let version: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, HEAD);
    assert_no_retired_tables(pool).await;
}

async fn assert_no_retired_tables(pool: &sqlx::SqlitePool) {
    let removed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('invocations','management_config','github_accounts','gitlab_accounts','coolify_accounts','grafana_accounts','signoz_accounts','runtime_settings','browser_runtime_settings','github_runtime_settings','gitlab_runtime_settings','grafana_runtime_settings','signoz_runtime_settings','skill_sources','skill_revisions')",
    ).fetch_one(pool).await.unwrap();
    assert_eq!(removed, 0);
}

async fn seed_0007_cleanup_data(db: &Database, pool: &sqlx::SqlitePool) {
    schema_fixture::restore_retired_tables(db).await;
    sqlx::raw_sql("UPDATE control_panel_schema SET version='0007_signoz_alert_policy'; INSERT INTO management_config (id,logging_enabled,logging_capture_payloads,logging_retention_days,logging_max_records,maintenance_interval_minutes) VALUES (1,TRUE,FALSE,90,10000,30); INSERT INTO github_accounts (id,alias,auth_type,app_id,enabled,encrypted_credential,created_at,updated_at) VALUES ('00000000-0000-0000-0000-000000000001','keep-me','github_token','',TRUE,'opaque-encrypted-fixture','2026-01-01','2026-01-01');")
        .execute(pool).await.unwrap();
    seed_invocation_history(pool).await;
}

async fn seed_invocation_history(pool: &sqlx::SqlitePool) {
    sqlx::raw_sql("WITH RECURSIVE seq(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM seq WHERE x < 10000) INSERT INTO invocations(id,request_id,module,tool,account_id,provider,status,duration_ms,error_type,arguments_json,result_json,error_message,occurred_at) SELECT printf('%d',x),'fixture','github','get_commit','','github','success',10.0,'','','','','2026-01-01' FROM seq")
        .execute(pool).await.unwrap();
}

async fn assert_invalid_cleanup_is_atomic(db: &Database, pool: &sqlx::SqlitePool) {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM invocations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 10000);
    sqlx::query("DROP INDEX ix_invocations_tool")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        db.migrate().await.is_err(),
        "incompatible 0007 schema must fail closed"
    );
    assert_0007_marker_and_history_preserved(pool).await;
}

async fn assert_0007_marker_and_history_preserved(pool: &sqlx::SqlitePool) {
    let marker: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(marker, "0007_signoz_alert_policy");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM invocations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(
        count, 10000,
        "failed migration must not delete historic rows"
    );
}

async fn restore_sqlite_invocation_index(pool: &sqlx::SqlitePool) {
    sqlx::query("CREATE INDEX ix_invocations_tool ON invocations(tool)")
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_sqlite_cleanup_complete(db: &Database, pool: &sqlx::SqlitePool) {
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let absent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('invocations','management_config','ix_invocations_tool')",
    ).fetch_one(pool).await.unwrap();
    assert_eq!(absent, 0);
    let legacy: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('github_accounts','skill_sources','runtime_settings')",
    ).fetch_one(pool).await.unwrap();
    assert_eq!(legacy, 0);
}
