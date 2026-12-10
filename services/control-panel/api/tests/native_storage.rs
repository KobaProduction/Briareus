#[path = "native/schema_fixture.rs"]
mod schema_fixture;

use briareus_control_panel_api::{
    crypto::CredentialCipher,
    database::{Database, DatabaseSettings},
    migrations::HEAD,
};

#[tokio::test]
async fn sqlite_fresh_idempotent_and_concurrent() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::connect(DatabaseSettings::Sqlite(dir.path().join("test.sqlite3")))
        .await
        .unwrap();
    let (a, b) = tokio::join!(db.migrate(), db.migrate());
    a.unwrap();
    b.unwrap();
    let Database::Sqlite(pool) = &db else {
        unreachable!()
    };
    let rev: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(rev, HEAD);
    let legacy: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name='grafana_runtime_settings'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        legacy, 0,
        "fresh schema must not recreate legacy Grafana policy"
    );
    let active: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name='cached_snapshots'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(active, 1);
    db.migrate().await.unwrap();
}

#[tokio::test]
async fn sqlite_rejects_unknown_revision_and_partial_schema() {
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    let Database::Sqlite(pool) = &db else {
        unreachable!()
    };
    sqlx::query("CREATE TABLE github_accounts (id VARCHAR(36) NOT NULL PRIMARY KEY)")
        .execute(pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_schema WHERE type='table'")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(tables, vec!["github_accounts"]);
    sqlx::query("DROP TABLE github_accounts")
        .execute(pool)
        .await
        .unwrap();
    db.migrate().await.unwrap();
    sqlx::query("UPDATE control_panel_schema SET version='9999_future'")
        .execute(pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    let rev: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(rev, "9999_future");
}

#[tokio::test]
async fn sqlite_rejects_schema_drift_at_existing_head() {
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    let Database::Sqlite(pool) = &db else {
        unreachable!()
    };
    sqlx::query("DROP INDEX ix_cached_snapshots_category")
        .execute(pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    let rev: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(rev, HEAD);
}

#[tokio::test]
async fn sqlite_baseline_adoption_preserves_retained_tables() {
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    let Database::Sqlite(pool) = &db else {
        unreachable!()
    };
    sqlx::raw_sql(include_str!("../migrations/sqlite/0001_initial.sql"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE alembic_version (version_num VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO alembic_version VALUES ('0004_grafana_policy');").execute(pool).await.unwrap();
    sqlx::query("UPDATE grafana_runtime_settings SET writes_enabled=TRUE, revision=17")
        .execute(pool)
        .await
        .unwrap();
    let root: i64 =
        sqlx::query_scalar("SELECT rootpage FROM sqlite_schema WHERE name='cached_snapshots'")
            .fetch_one(pool)
            .await
            .unwrap();
    db.migrate().await.unwrap();
    let new_root: i64 =
        sqlx::query_scalar("SELECT rootpage FROM sqlite_schema WHERE name='cached_snapshots'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(root, new_root);
    let marker: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(marker, HEAD);
    let legacy: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name='alembic_version'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(legacy, 0);
    let retired: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('grafana_runtime_settings','github_accounts')",
    ).fetch_one(pool).await.unwrap();
    assert_eq!(
        retired, 0,
        "former Panel account/policy tables must be retired"
    );
    db.migrate().await.unwrap();
}

#[tokio::test]
async fn sqlite_rejects_older_marker_and_incompatible_head_without_adoption() {
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    let Database::Sqlite(pool) = &db else {
        unreachable!()
    };
    sqlx::raw_sql(include_str!("../migrations/sqlite/0001_initial.sql"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE alembic_version (version_num VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO alembic_version VALUES ('0003_grafana_accounts');").execute(pool).await.unwrap();
    assert!(db.migrate().await.is_err());
    let old: String = sqlx::query_scalar("SELECT version_num FROM alembic_version")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(old, "0003_grafana_accounts");
    sqlx::query("UPDATE alembic_version SET version_num='0004_grafana_policy'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DROP INDEX ix_github_accounts_alias")
        .execute(pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    let old: String = sqlx::query_scalar("SELECT version_num FROM alembic_version")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(old, "0004_grafana_policy");
    let new: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name='control_panel_schema'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(new, 0);
}

#[test]
fn decrypts_old_python_fernet_vector() {
    let vector: serde_json::Value =
        serde_json::from_str(include_str!("native/fernet_fixture.json")).unwrap();
    let cipher = CredentialCipher::new(vector["key"].as_str().unwrap()).unwrap();
    assert_eq!(
        &**cipher.decrypt(vector["token"].as_str().unwrap()).unwrap(),
        vector["plaintext"].as_str().unwrap()
    );
}

#[tokio::test]
async fn sqlite_native_upgrade_retires_only_global_timeout() {
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    let Database::Sqlite(pool) = &db else {
        unreachable!()
    };
    sqlx::raw_sql(include_str!("../migrations/sqlite/0001_initial.sql"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE control_panel_schema(version VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO control_panel_schema VALUES ('0001_initial'); INSERT INTO mcp_runtime_settings(id,call_timeout_seconds) VALUES(1,200); UPDATE grafana_runtime_settings SET writes_enabled=TRUE, revision=17;").execute(pool).await.unwrap();
    // Reject unexpected schema changes before any destructive DDL.
    sqlx::query("DROP INDEX ix_github_accounts_alias")
        .execute(pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    let timeout: i32 =
        sqlx::query_scalar("SELECT call_timeout_seconds FROM mcp_runtime_settings WHERE id=1")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(timeout, 200);
    sqlx::query("CREATE UNIQUE INDEX ix_github_accounts_alias ON github_accounts(alias)")
        .execute(pool)
        .await
        .unwrap();
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let retired: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name='mcp_runtime_settings'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(retired, 0);
    let retired: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('grafana_runtime_settings','github_accounts')",
    ).fetch_one(pool).await.unwrap();
    assert_eq!(
        retired, 0,
        "former Panel account/policy tables must be retired"
    );
    let version: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, HEAD);
}

#[tokio::test]
async fn sqlite_skills_upgrade_from_git_identity_preserves_existing_settings() {
    let db = Database::connect(DatabaseSettings::Sqlite(":memory:".into()))
        .await
        .unwrap();
    db.migrate().await.unwrap();
    let Database::Sqlite(pool) = &db else {
        unreachable!()
    };
    // Only the disposable fixture is reverted to the exact previous native head.
    schema_fixture::restore_retired_tables(&db).await;
    sqlx::raw_sql("DROP TABLE signoz_runtime_settings; DROP TABLE skill_revisions; DROP TABLE skill_sources; UPDATE control_panel_schema SET version='0005_account_commit_identity'; UPDATE grafana_runtime_settings SET revision=41 WHERE id=1; INSERT INTO github_runtime_settings(id,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled,commit_name,commit_email) VALUES (1,TRUE,TRUE,FALSE,'Fixture Author','fixture@example.invalid') ON CONFLICT(id) DO UPDATE SET commit_name=excluded.commit_name,commit_email=excluded.commit_email;").execute(pool).await.unwrap();
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let version: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, HEAD);
    let retired: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('grafana_runtime_settings','github_runtime_settings')",
    ).fetch_one(pool).await.unwrap();
    assert_eq!(retired, 0, "former Panel policies must be retired");
    let absent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('skill_sources','skill_revisions')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(absent, 0);
}
