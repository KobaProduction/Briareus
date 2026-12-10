//! Test only an isolated PostgreSQL process on a private Unix socket.
//! No external connection string or production credential is accepted.
#[path = "native/accounts_contract.rs"]
mod accounts_contract;
#[path = "native/internal_contract.rs"]
mod internal_contract;
#[path = "native/policy_contract.rs"]
mod policy_contract;
#[path = "native/schema_fixture.rs"]
mod schema_fixture;
#[path = "native/skills_contract.rs"]
mod skills_contract;
#[path = "native/snapshot_contract.rs"]
mod snapshot_contract;

use briareus_control_panel_api::{database::Database, migrations::HEAD};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{path::PathBuf, process::Command};

struct Postgres {
    root: tempfile::TempDir,
    bin: PathBuf,
}
impl Postgres {
    fn start() -> Self {
        let bin = PathBuf::from(
            std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
                .expect("explicit test PostgreSQL binaries required"),
        );
        let root = tempfile::Builder::new()
            .prefix("briareus-native-api-")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::create_dir(root.path().join("socket")).unwrap();
        let data = root.path().join("data");
        let result = Command::new(bin.join("initdb"))
            .args([
                "--no-instructions",
                "--auth-local=trust",
                "--auth-host=reject",
                "-U",
                "postgres",
                "-D",
            ])
            .arg(&data)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "initdb failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let options = format!(
            "-c listen_addresses='' -c unix_socket_directories={} -p 5432",
            root.path().join("socket").display()
        );
        let result = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(&data)
            .args(["-o", &options, "-l"])
            .arg(root.path().join("postgres.log"))
            .args(["-w", "start"])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "pg_ctl failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Self { root, bin }
    }
    async fn database(&self, name: &str) -> PgPool {
        assert!(name.starts_with("briareus_native_test_"));
        let opts = PgConnectOptions::new_without_pgpass()
            .socket(self.root.path().join("socket"))
            .port(5432)
            .username("postgres")
            .database("postgres");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(opts.clone())
            .await
            .unwrap();
        let create = match name {
            "briareus_native_test_fresh" => "CREATE DATABASE briareus_native_test_fresh",
            "briareus_native_test_adopt" => "CREATE DATABASE briareus_native_test_adopt",
            "briareus_native_test_upgrade" => "CREATE DATABASE briareus_native_test_upgrade",
            _ => panic!("unexpected fixture database"),
        };
        sqlx::query(create).execute(&admin).await.unwrap();
        admin.close().await;
        PgPoolOptions::new()
            .max_connections(4)
            .connect_with(opts.database(name))
            .await
            .unwrap()
    }
}
impl Drop for Postgres {
    fn drop(&mut self) {
        let data = self.root.path().join("data");
        let result = Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(data)
            .args(["-m", "immediate", "-w", "stop"])
            .output();
        if !result.is_ok_and(|r| r.status.success()) {
            // Do not remove the data directory of an unconfirmed live process.
            let keep = tempfile::tempdir().unwrap();
            let root = std::mem::replace(&mut self.root, keep).keep();
            eprintln!(
                "Disposable PostgreSQL shutdown not confirmed; retained {}",
                root.display()
            );
        }
    }
}

async fn assert_retired_tables_dropped_transactionally(db: &Database, pool: &PgPool) {
    schema_fixture::restore_retired_tables(db).await;
    sqlx::raw_sql("UPDATE control_panel_schema SET version='0007_signoz_alert_policy'; INSERT INTO management_config (id,logging_enabled,logging_capture_payloads,logging_retention_days,logging_max_records,maintenance_interval_minutes) VALUES (1,TRUE,FALSE,90,10000,30); INSERT INTO invocations(id,request_id,module,tool,account_id,provider,status,duration_ms,error_type,arguments_json,result_json,error_message,occurred_at) SELECT gs::text,'fixture','github','get_commit','','github','success',10.0,'','','','',TIMESTAMP '2026-01-01 00:00:00' FROM generate_series(1,10000) AS gs;")
        .execute(pool).await.unwrap();
    sqlx::query("DROP INDEX ix_invocations_tool")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        db.migrate().await.is_err(),
        "strict prior schema validation must prevent deletion"
    );
    let still_exists: i64 = sqlx::query_scalar("SELECT count(*) FROM invocations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(still_exists, 10000);
    let unchanged: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(unchanged, "0007_signoz_alert_policy");
    sqlx::query("CREATE INDEX ix_invocations_tool ON invocations(tool)")
        .execute(pool)
        .await
        .unwrap();
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let absent: bool = sqlx::query_scalar(
        "SELECT to_regclass('invocations') IS NULL AND to_regclass('management_config') IS NULL",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(absent, "retired tables must be physically removed");
    let revision: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(revision, HEAD);
}

async fn require_owner_fixture_for_account_upgrade(db: &Database, pool: &PgPool) {
    // Refuse to discard the sole historical credential before owner cutover.
    assert!(db.migrate().await.is_err());
    let retained: i64 = sqlx::query_scalar("SELECT count(*) FROM github_accounts")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(retained, 1);
    schema_fixture::seed_owner_account_coverage(db).await;
}

#[tokio::test]
#[ignore = "requires explicit disposable local PostgreSQL toolchain"]
async fn postgres_baseline_fresh_adoption_and_fail_closed() {
    let postgres = Postgres::start();
    let pool = postgres.database("briareus_native_test_fresh").await;
    let db = Database::Postgres(pool.clone());
    let (a, b) = tokio::join!(db.migrate(), db.migrate());
    a.unwrap();
    b.unwrap();
    let rev: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rev, HEAD);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_tables WHERE schemaname=current_schema()",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        count, 2,
        "0009 must retain only Panel snapshots and schema metadata"
    );
    // Extra CHECK constraints remain incompatible on both the legacy
    // and PostgreSQL 18 NOT NULL catalog representations.
    sqlx::query(
        "ALTER TABLE cached_snapshots ADD CONSTRAINT fixture_extra_check CHECK (length(category)>0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(db.migrate().await.is_err());
    sqlx::query("ALTER TABLE cached_snapshots DROP CONSTRAINT fixture_extra_check")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE cached_snapshots ALTER COLUMN category DROP NOT NULL")
        .execute(&pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    sqlx::query("ALTER TABLE cached_snapshots ALTER COLUMN category SET NOT NULL")
        .execute(&pool)
        .await
        .unwrap();
    db.migrate().await.unwrap();
    // Old account/policy readers exist only in disposable compatibility tests.
    schema_fixture::restore_compat_tables(&db).await;

    accounts_contract::exercise(db.clone()).await;
    policy_contract::exercise(db.clone()).await;
    internal_contract::exercise(db.clone()).await;
    snapshot_contract::exercise(db.clone()).await;
    let legacy = briareus_skills_registry::database::Database::Postgres(pool.clone());
    skills_contract::exercise(legacy.clone()).await;
    let target = briareus_skills_registry::database::Database::Postgres(
        PgPoolOptions::new()
            .max_connections(4)
            .connect_with(
                (*pool.connect_options())
                    .clone()
                    .options([("search_path", "skills_manager")]),
            )
            .await
            .unwrap(),
    );
    skills_contract::migration(legacy, target.clone()).await;
    skills_contract::delegated(target.clone()).await;
    assert!(
        sqlx::query("UPDATE public.skill_sources SET generation=generation")
            .execute(&pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("TRUNCATE public.skill_revisions")
            .execute(&pool)
            .await
            .is_err()
    );
    // Temporary legacy test tables intentionally make the 0009 final shape
    // invalid until reconstructed as an exact older revision for upgrade.
    assert_retired_tables_dropped_transactionally(&db, &pool).await;
    target.close().await;
    db.close().await;

    let pool = postgres.database("briareus_native_test_adopt").await;
    sqlx::raw_sql(include_str!("../migrations/postgresql/0001_initial.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE alembic_version(version_num VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO alembic_version VALUES ('0004_grafana_policy');").execute(&pool).await.unwrap();
    let vector: serde_json::Value =
        serde_json::from_str(include_str!("native/fernet_fixture.json")).unwrap();
    let token = vector["token"].as_str().unwrap();
    sqlx::query("INSERT INTO github_accounts (id,alias,auth_type,app_id,enabled,encrypted_credential,created_at,updated_at) VALUES ('00000000-0000-0000-0000-000000000001','fixture','github_token','',TRUE,$1,NOW(),NOW())").bind(token).execute(&pool).await.unwrap();
    sqlx::query("UPDATE grafana_runtime_settings SET writes_enabled=TRUE, revision=17")
        .execute(&pool)
        .await
        .unwrap();
    let oid: i64 = sqlx::query_scalar("SELECT 'cached_snapshots'::regclass::oid::bigint")
        .fetch_one(&pool)
        .await
        .unwrap();
    let db = Database::Postgres(pool.clone());
    // An incompatible schema must not update migration metadata or rewrite data.
    sqlx::query("ALTER TABLE github_accounts ALTER COLUMN alias TYPE VARCHAR(127)")
        .execute(&pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    let old: String = sqlx::query_scalar("SELECT version_num FROM alembic_version")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(old, "0004_grafana_policy");
    let new: bool = sqlx::query_scalar("SELECT to_regclass('control_panel_schema') IS NOT NULL")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!new);
    sqlx::query("ALTER TABLE github_accounts ALTER COLUMN alias TYPE VARCHAR(128)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO mcp_runtime_settings(id,call_timeout_seconds) VALUES (1,200)")
        .execute(&pool)
        .await
        .unwrap();
    require_owner_fixture_for_account_upgrade(&db, &pool).await;
    let (a, b) = tokio::join!(db.migrate(), db.migrate());
    a.unwrap();
    b.unwrap();
    let retired: bool =
        sqlx::query_scalar("SELECT to_regclass('mcp_runtime_settings') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!retired);
    let version: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(version, HEAD);
    let new_oid: i64 = sqlx::query_scalar("SELECT 'cached_snapshots'::regclass::oid::bigint")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        oid, new_oid,
        "active Panel cache survives historical adoption"
    );
    let retired: bool = sqlx::query_scalar(
        "SELECT to_regclass('github_accounts') IS NULL AND to_regclass('grafana_runtime_settings') IS NULL",
    ).fetch_one(&pool).await.unwrap();
    assert!(
        retired,
        "obsolete credential and runtime-policy copies are removed"
    );
    let old: bool = sqlx::query_scalar("SELECT to_regclass('alembic_version') IS NOT NULL")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!old);
    db.close().await;

    let pool = postgres.database("briareus_native_test_upgrade").await;
    sqlx::raw_sql(include_str!("../migrations/postgresql/0001_initial.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE control_panel_schema(version VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO control_panel_schema VALUES ('0001_initial'); INSERT INTO mcp_runtime_settings(id,call_timeout_seconds) VALUES(1,200); UPDATE grafana_runtime_settings SET writes_enabled=TRUE, revision=17;").execute(&pool).await.unwrap();
    let db = Database::Postgres(pool.clone());
    sqlx::query("DROP INDEX ix_github_accounts_alias")
        .execute(&pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    let timeout: i32 =
        sqlx::query_scalar("SELECT call_timeout_seconds FROM mcp_runtime_settings WHERE id=1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(timeout, 200);
    sqlx::query("CREATE UNIQUE INDEX ix_github_accounts_alias ON github_accounts(alias)")
        .execute(&pool)
        .await
        .unwrap();
    let (a, b) = tokio::join!(db.migrate(), db.migrate());
    a.unwrap();
    b.unwrap();
    let retired: bool =
        sqlx::query_scalar("SELECT to_regclass('mcp_runtime_settings') IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!retired);
    let version: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(version, HEAD);
    let retired_policy: bool =
        sqlx::query_scalar("SELECT to_regclass('grafana_runtime_settings') IS NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(retired_policy);
    db.close().await;
}
