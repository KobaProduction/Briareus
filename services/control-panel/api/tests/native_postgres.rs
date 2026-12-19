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
        let bin = postgres_bin();
        let root = postgres_root();
        initialize_cluster(&bin, &root);
        start_cluster(&bin, &root);
        Self { root, bin }
    }
    async fn database(&self, name: &str) -> PgPool {
        let options = postgres_options(self.root.path());
        create_fixture_database(options.clone(), name).await;
        connect_fixture_database(options, name).await
    }
}

fn postgres_bin() -> PathBuf {
    PathBuf::from(
        std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
            .expect("explicit test PostgreSQL binaries required"),
    )
}

fn postgres_root() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("briareus-native-api-")
        .tempdir_in("/tmp")
        .unwrap()
}

fn initialize_cluster(bin: &std::path::Path, root: &tempfile::TempDir) {
    std::fs::create_dir(root.path().join("socket")).unwrap();
    let result = Command::new(bin.join("initdb"))
        .args([
            "--no-instructions",
            "--auth-local=trust",
            "--auth-host=reject",
            "-U",
            "postgres",
            "-D",
        ])
        .arg(root.path().join("data"))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "initdb failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn start_cluster(bin: &std::path::Path, root: &tempfile::TempDir) {
    let options = format!(
        "-c listen_addresses='' -c unix_socket_directories={} -p 5432",
        root.path().join("socket").display()
    );
    let result = Command::new(bin.join("pg_ctl"))
        .arg("-D")
        .arg(root.path().join("data"))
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
}

fn postgres_options(root: &std::path::Path) -> PgConnectOptions {
    PgConnectOptions::new_without_pgpass()
        .socket(root.join("socket"))
        .port(5432)
        .username("postgres")
        .database("postgres")
}

fn database_statement(name: &str) -> &'static str {
    match name {
        "briareus_native_test_fresh" => "CREATE DATABASE briareus_native_test_fresh",
        "briareus_native_test_adopt" => "CREATE DATABASE briareus_native_test_adopt",
        "briareus_native_test_upgrade" => "CREATE DATABASE briareus_native_test_upgrade",
        "briareus_native_test_skills" => "CREATE DATABASE briareus_native_test_skills",
        "briareus_native_test_workspace" => "CREATE DATABASE briareus_native_test_workspace",
        "briareus_native_test_workspace_shadow" => {
            "CREATE DATABASE briareus_native_test_workspace_shadow"
        }
        _ => panic!("unexpected fixture database"),
    }
}

async fn create_fixture_database(options: PgConnectOptions, name: &str) {
    assert!(name.starts_with("briareus_native_test_"));
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::query(database_statement(name))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

async fn connect_fixture_database(options: PgConnectOptions, name: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options.database(name))
        .await
        .unwrap()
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
    prepare_0007_retirement_fixture(db, pool).await;
    reject_incompatible_0007_schema(db, pool).await;
    restore_retired_invocation_index(pool).await;
    assert_0009_retirement_complete(db, pool).await;
}

async fn prepare_0007_retirement_fixture(db: &Database, pool: &PgPool) {
    schema_fixture::restore_retired_tables(db).await;
    sqlx::raw_sql("UPDATE control_panel_schema SET version='0007_signoz_alert_policy'; INSERT INTO management_config (id,logging_enabled,logging_capture_payloads,logging_retention_days,logging_max_records,maintenance_interval_minutes) VALUES (1,TRUE,FALSE,90,10000,30); INSERT INTO invocations(id,request_id,module,tool,account_id,provider,status,duration_ms,error_type,arguments_json,result_json,error_message,occurred_at) SELECT gs::text,'fixture','github','get_commit','','github','success',10.0,'','','','',TIMESTAMP '2026-01-01 00:00:00' FROM generate_series(1,10000) AS gs;")
        .execute(pool).await.unwrap();
}

async fn reject_incompatible_0007_schema(db: &Database, pool: &PgPool) {
    sqlx::query("DROP INDEX ix_invocations_tool")
        .execute(pool)
        .await
        .unwrap();
    assert!(
        db.migrate().await.is_err(),
        "strict prior schema validation must prevent deletion"
    );
    assert_historic_invocations_preserved(pool).await;
    assert_0007_marker_preserved(pool).await;
}

async fn assert_historic_invocations_preserved(pool: &PgPool) {
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM invocations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(count, 10000);
}

async fn assert_0007_marker_preserved(pool: &PgPool) {
    let version: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, "0007_signoz_alert_policy");
}

async fn restore_retired_invocation_index(pool: &PgPool) {
    sqlx::query("CREATE INDEX ix_invocations_tool ON invocations(tool)")
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_0009_retirement_complete(db: &Database, pool: &PgPool) {
    db.migrate().await.unwrap();
    db.migrate().await.unwrap();
    let absent: bool = sqlx::query_scalar(
        "SELECT to_regclass('invocations') IS NULL AND to_regclass('management_config') IS NULL",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(absent, "retired tables must be physically removed");
    let version: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, HEAD);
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
    verify_fresh_installation(&postgres).await;
    verify_predecessor_adoption(&postgres).await;
    verify_native_upgrade(&postgres).await;
}

async fn verify_fresh_installation(postgres: &Postgres) {
    let pool = postgres.database("briareus_native_test_fresh").await;
    let db = Database::Postgres(pool.clone());
    migrate_concurrently(&db).await;
    assert_current_revision(&pool).await;
    assert_fresh_table_count(&pool).await;
    reject_schema_mismatches(&db, &pool).await;
    schema_fixture::restore_compat_tables(&db).await;
    exercise_panel_contracts(db.clone()).await;
    exercise_skills_contract(&pool).await;
    assert_retired_tables_dropped_transactionally(&db, &pool).await;
    db.close().await;
}

async fn migrate_concurrently(db: &Database) {
    let (first, second) = tokio::join!(db.migrate(), db.migrate());
    first.unwrap();
    second.unwrap();
}

#[tokio::test]
#[ignore = "requires explicit disposable local PostgreSQL binaries"]
async fn postgres_workspace_owner_leaves_old_panel_startup_compatible() {
    let postgres = Postgres::start();
    let pool = postgres.database("briareus_native_test_workspace").await;
    let core = Database::Postgres(pool.clone());
    core.migrate().await.unwrap();
    let (legacy, workspace) = tokio::join!(core.migrate(), core.open_workspace_admission());
    legacy.unwrap();
    let _workspace = workspace.unwrap();
    seed_workspace_receipt(&pool).await;

    // This is the same strict validator as the older API; no public DDL is added.
    core.migrate().await.unwrap();
    assert_current_revision(&pool).await;
    assert_fresh_table_count(&pool).await;
    let _restarted = core.open_workspace_admission().await.unwrap();
    assert_workspace_receipt(&pool).await;
    assert_workspace_restart_without_ddl_rights(&postgres, &pool).await;
}

async fn assert_workspace_restart_without_ddl_rights(postgres: &Postgres, admin: &PgPool) {
    install_workspace_fixture_role(admin).await;
    let options = postgres_options(postgres.root.path())
        .username("workspace_fixture_access")
        .database("briareus_native_test_workspace");
    let restricted = PgPoolOptions::new().connect_with(options).await.unwrap();
    let can_create: bool =
        sqlx::query_scalar("SELECT has_database_privilege(current_database(), 'CREATE')")
            .fetch_one(&restricted)
            .await
            .unwrap();
    assert!(!can_create);
    Database::Postgres(restricted)
        .open_workspace_admission()
        .await
        .unwrap();
}

async fn install_workspace_fixture_role(admin: &PgPool) {
    sqlx::raw_sql(
        "CREATE ROLE workspace_fixture_access LOGIN;
         GRANT USAGE ON SCHEMA control_panel_workspace TO workspace_fixture_access;
         GRANT SELECT, INSERT, UPDATE ON control_panel_workspace.workspace_admission TO workspace_fixture_access;",
    )
    .execute(admin)
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires explicit disposable local PostgreSQL binaries"]
async fn postgres_workspace_schema_refuses_a_legacy_search_path_shadow() {
    let postgres = Postgres::start();
    let name = "briareus_native_test_workspace_shadow";
    let bootstrap = postgres.database(name).await;
    let legacy = Database::Postgres(bootstrap.clone());
    legacy.migrate().await.unwrap();
    let shadowed = Database::Postgres(workspace_shadow_pool(&postgres, name).await);
    assert!(shadowed.open_workspace_admission().await.is_err());
    assert_workspace_schema_missing(&bootstrap).await;
    legacy.migrate().await.unwrap();
}

async fn assert_workspace_schema_missing(pool: &PgPool) {
    let absent: bool =
        sqlx::query_scalar("SELECT to_regnamespace('control_panel_workspace') IS NULL")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(absent);
}

async fn workspace_shadow_pool(postgres: &Postgres, name: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET search_path TO control_panel_workspace, public")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_with(postgres_options(postgres.root.path()).database(name))
        .await
        .unwrap()
}

async fn seed_workspace_receipt(pool: &PgPool) {
    sqlx::query("INSERT INTO control_panel_workspace.workspace_admission(node_id,revision,state) VALUES($1,$2,$3)")
        .bind("disposable-node")
        .bind("00000000-0000-4000-8000-000000000001")
        .bind(r#"{"desired_count":10,"leases":[]}"#)
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_workspace_receipt(pool: &PgPool) {
    let state: String = sqlx::query_scalar(
        "SELECT state FROM control_panel_workspace.workspace_admission WHERE node_id=$1",
    )
    .bind("disposable-node")
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(state, r#"{"desired_count":10,"leases":[]}"#);
}

async fn assert_current_revision(pool: &PgPool) {
    let version: String = sqlx::query_scalar("SELECT version FROM control_panel_schema")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, HEAD);
}

async fn assert_fresh_table_count(pool: &PgPool) {
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_catalog.pg_tables WHERE schemaname=current_schema()",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        count, 2,
        "0009 must retain only Panel snapshots and schema metadata"
    );
}

async fn reject_schema_mismatches(db: &Database, pool: &PgPool) {
    sqlx::query("ALTER TABLE cached_snapshots ADD CONSTRAINT fixture_extra_check CHECK (length(category)>0)")
        .execute(pool).await.unwrap();
    assert!(db.migrate().await.is_err());
    sqlx::query("ALTER TABLE cached_snapshots DROP CONSTRAINT fixture_extra_check")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("ALTER TABLE cached_snapshots ALTER COLUMN category DROP NOT NULL")
        .execute(pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    sqlx::query("ALTER TABLE cached_snapshots ALTER COLUMN category SET NOT NULL")
        .execute(pool)
        .await
        .unwrap();
    db.migrate().await.unwrap();
}

async fn exercise_panel_contracts(db: Database) {
    accounts_contract::exercise(db.clone()).await;
    policy_contract::exercise(db.clone()).await;
    internal_contract::exercise(db.clone()).await;
    snapshot_contract::exercise(db).await;
}

async fn exercise_skills_contract(pool: &PgPool) {
    let target = skills_database(pool).await;
    briareus_skills_registry::SkillStore::prepare_postgres(&target)
        .await
        .unwrap();
    target.prepare_webhooks().await.unwrap();
    skills_contract::exercise(target.clone()).await;
    target.close().await;
}

async fn skills_database(pool: &PgPool) -> briareus_skills_registry::database::Database {
    let options = (*pool.connect_options())
        .clone()
        .options([("search_path", "skills_manager")]);
    let pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .unwrap();
    briareus_skills_registry::database::Database::Postgres(pool)
}

async fn verify_predecessor_adoption(postgres: &Postgres) {
    let pool = postgres.database("briareus_native_test_adopt").await;
    prepare_predecessor_database(&pool).await;
    let oid = cached_snapshot_oid(&pool).await;
    let db = Database::Postgres(pool.clone());
    reject_incompatible_predecessor(&db, &pool).await;
    repair_predecessor_schema(&pool).await;
    require_owner_fixture_for_account_upgrade(&db, &pool).await;
    migrate_concurrently(&db).await;
    assert_predecessor_adopted(&pool, oid).await;
    db.close().await;
}

async fn prepare_predecessor_database(pool: &PgPool) {
    install_predecessor_schema(pool).await;
    insert_predecessor_account(pool).await;
    sqlx::query("UPDATE grafana_runtime_settings SET writes_enabled=TRUE, revision=17")
        .execute(pool)
        .await
        .unwrap();
}

async fn install_predecessor_schema(pool: &PgPool) {
    sqlx::raw_sql(include_str!("../migrations/postgresql/0001_initial.sql"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE alembic_version(version_num VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO alembic_version VALUES ('0004_grafana_policy');")
        .execute(pool).await.unwrap();
}

async fn insert_predecessor_account(pool: &PgPool) {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("native/fernet_fixture.json")).unwrap();
    let token = fixture["token"].as_str().unwrap();
    sqlx::query("INSERT INTO github_accounts (id,alias,auth_type,app_id,enabled,encrypted_credential,created_at,updated_at) VALUES ('00000000-0000-0000-0000-000000000001','fixture','github_token','',TRUE,$1,NOW(),NOW())")
        .bind(token).execute(pool).await.unwrap();
}

async fn cached_snapshot_oid(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT 'cached_snapshots'::regclass::oid::bigint")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn reject_incompatible_predecessor(db: &Database, pool: &PgPool) {
    sqlx::query("ALTER TABLE github_accounts ALTER COLUMN alias TYPE VARCHAR(127)")
        .execute(pool)
        .await
        .unwrap();
    assert!(db.migrate().await.is_err());
    let version: String = sqlx::query_scalar("SELECT version_num FROM alembic_version")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(version, "0004_grafana_policy");
    let marker: bool = sqlx::query_scalar("SELECT to_regclass('control_panel_schema') IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(!marker);
}

async fn repair_predecessor_schema(pool: &PgPool) {
    sqlx::query("ALTER TABLE github_accounts ALTER COLUMN alias TYPE VARCHAR(128)")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO mcp_runtime_settings(id,call_timeout_seconds) VALUES (1,200)")
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_predecessor_adopted(pool: &PgPool, previous_oid: i64) {
    let retired_timeout: bool =
        sqlx::query_scalar("SELECT to_regclass('mcp_runtime_settings') IS NOT NULL")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(!retired_timeout);
    assert_current_revision(pool).await;
    assert_eq!(cached_snapshot_oid(pool).await, previous_oid);
    assert_legacy_account_copies_retired(pool).await;
    let old_marker: bool = sqlx::query_scalar("SELECT to_regclass('alembic_version') IS NOT NULL")
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(!old_marker);
}

async fn assert_legacy_account_copies_retired(pool: &PgPool) {
    let retired: bool = sqlx::query_scalar(
        "SELECT to_regclass('github_accounts') IS NULL AND to_regclass('grafana_runtime_settings') IS NULL",
    ).fetch_one(pool).await.unwrap();
    assert!(
        retired,
        "obsolete credential and runtime-policy copies are removed"
    );
}

async fn verify_native_upgrade(postgres: &Postgres) {
    let pool = postgres.database("briareus_native_test_upgrade").await;
    prepare_native_upgrade_schema(&pool).await;
    let db = Database::Postgres(pool.clone());
    reject_native_upgrade_on_invalid_index(&db, &pool).await;
    sqlx::query("CREATE UNIQUE INDEX ix_github_accounts_alias ON github_accounts(alias)")
        .execute(&pool)
        .await
        .unwrap();
    migrate_concurrently(&db).await;
    assert_native_upgrade_complete(&pool).await;
    db.close().await;
}

async fn prepare_native_upgrade_schema(pool: &PgPool) {
    sqlx::raw_sql(include_str!("../migrations/postgresql/0001_initial.sql"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE control_panel_schema(version VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO control_panel_schema VALUES ('0001_initial'); INSERT INTO mcp_runtime_settings(id,call_timeout_seconds) VALUES(1,200); UPDATE grafana_runtime_settings SET writes_enabled=TRUE, revision=17;")
        .execute(pool).await.unwrap();
}

async fn reject_native_upgrade_on_invalid_index(db: &Database, pool: &PgPool) {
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
}

async fn assert_native_upgrade_complete(pool: &PgPool) {
    let retired_timeout: bool =
        sqlx::query_scalar("SELECT to_regclass('mcp_runtime_settings') IS NOT NULL")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(!retired_timeout);
    assert_current_revision(pool).await;
    let retired_policy: bool =
        sqlx::query_scalar("SELECT to_regclass('grafana_runtime_settings') IS NULL")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(retired_policy);
}

#[tokio::test]
#[ignore = "requires explicit disposable local PostgreSQL toolchain"]
async fn postgres_skills_drops_history_and_preserves_only_current_github() {
    let postgres = Postgres::start();
    let pool = postgres.database("briareus_native_test_skills").await;
    create_skills_owner_schema(&pool).await;
    seed_skills_owner_history(&pool).await;
    let db = skills_owner_database(&pool).await;
    prepare_skills_owner(&db).await;
    assert_current_skills_owner(&db, &pool).await;
    db.close().await;
    pool.close().await;
}

async fn create_skills_owner_schema(pool: &PgPool) {
    sqlx::raw_sql("CREATE SCHEMA skills_manager;
        CREATE TABLE skills_manager.skills_manager_schema(version VARCHAR(32) PRIMARY KEY NOT NULL);
        INSERT INTO skills_manager.skills_manager_schema VALUES ('0001_registry');
        CREATE TABLE skills_manager.skill_sources(id VARCHAR(64) PRIMARY KEY,generation BIGINT NOT NULL,
            active_revision VARCHAR(64) NOT NULL,metadata_json TEXT NOT NULL);
        CREATE TABLE skills_manager.skill_revisions(id VARCHAR(129) PRIMARY KEY,source_id VARCHAR(64) NOT NULL,
            digest VARCHAR(64) NOT NULL,snapshot_json TEXT NOT NULL);
        CREATE TABLE skills_manager.skill_delegation(id BIGINT PRIMARY KEY,state_json TEXT NOT NULL,version BIGINT NOT NULL);
    ").execute(pool).await.unwrap();
}

async fn seed_skills_owner_history(pool: &PgPool) {
    let spec = skills_source_spec();
    let snapshot =
        briareus_skills_registry::import_files(spec.clone(), "a".repeat(40), skills_source_files())
            .unwrap();
    let digest = snapshot.digest().unwrap();
    let mut previous = serde_json::to_value(snapshot).unwrap();
    previous["parent_revision"] = serde_json::Value::Null;
    seed_active_skill_source(pool, &spec, &digest).await;
    seed_active_skill_revision(pool, &digest, &previous).await;
    seed_draft_skill_revision(pool).await;
}

fn skills_source_spec() -> briareus_skills_registry::SourceSpec {
    briareus_skills_registry::SourceSpec {
        id: "fixture".into(),
        kind: briareus_skills_registry::SourceKind::Github,
        repository: "Example/Workflow".into(),
        marketplace_root: String::new(),
    }
}

fn skills_source_files() -> std::collections::BTreeMap<String, Vec<u8>> {
    [
        (".agents/plugins/marketplace.json", r#"{"plugins":[{"name":"example","source":{"source":"local","path":"plugins/example"}}]}"#),
        ("plugins/example/plugin.json", r#"{"name":"example","version":"1","skills":"skills"}"#),
        ("plugins/example/skills/demo/SKILL.md", "---\nname: demo\ndescription: Valid workflow\n---\nCurrent instructions.\n"),
    ].into_iter().map(|(path, content)| (path.to_owned(), content.as_bytes().to_vec())).collect()
}

async fn seed_active_skill_source(
    pool: &PgPool,
    spec: &briareus_skills_registry::SourceSpec,
    digest: &str,
) {
    let metadata = serde_json::json!({
        "source": spec, "generation": 3, "active": digest,
        "settings": {"enabled": true, "disabled_packages": [], "disabled_skills": [], "mandatory": [], "public_skills": []},
        "revisions": [{"digest": digest, "commit": "a".repeat(40), "approved": true, "parent_revision": null, "packages": 1, "skills": 1}]
    });
    sqlx::query("INSERT INTO skills_manager.skill_sources VALUES($1,$2,$3,$4)")
        .bind("fixture")
        .bind(3i64)
        .bind(digest)
        .bind(metadata.to_string())
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_active_skill_revision(pool: &PgPool, digest: &str, previous: &serde_json::Value) {
    sqlx::query("INSERT INTO skills_manager.skill_revisions VALUES($1,$2,$3,$4)")
        .bind(format!("fixture:{digest}"))
        .bind("fixture")
        .bind(digest)
        .bind(previous.to_string())
        .execute(pool)
        .await
        .unwrap();
}

async fn seed_draft_skill_revision(pool: &PgPool) {
    sqlx::query("INSERT INTO skills_manager.skill_revisions VALUES($1,$2,$3,$4)")
        .bind("fixture:draft-placeholder")
        .bind("fixture")
        .bind("draft-placeholder")
        .bind("{}")
        .execute(pool)
        .await
        .unwrap();
}

async fn skills_owner_database(pool: &PgPool) -> briareus_skills_registry::database::Database {
    let options = (*pool.connect_options())
        .clone()
        .options([("search_path", "skills_manager")]);
    let owner_pool = PgPoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await
        .unwrap();
    briareus_skills_registry::database::Database::Postgres(owner_pool)
}

async fn prepare_skills_owner(db: &briareus_skills_registry::database::Database) {
    briareus_skills_registry::SkillStore::prepare_postgres(db)
        .await
        .unwrap();
    briareus_skills_registry::SkillStore::prepare_postgres(db)
        .await
        .unwrap();
}

async fn assert_current_skills_owner(
    db: &briareus_skills_registry::database::Database,
    pool: &PgPool,
) {
    let store = briareus_skills_registry::SkillStore::new(db.clone());
    let info = store.info("fixture").await.unwrap();
    assert_eq!(info.generation, 3);
    assert_eq!(
        info.commit.as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    let key = briareus_skills_registry::SkillKey {
        package: "example".into(),
        name: "demo".into(),
    };
    assert_current_skill_text(&store, info.active.unwrap(), &key).await;
    assert_skills_history_retired(pool).await;
}

async fn assert_current_skill_text(
    store: &briareus_skills_registry::SkillStore,
    revision: String,
    key: &briareus_skills_registry::SkillKey,
) {
    let read = store
        .read(
            "fixture",
            key,
            briareus_skills_registry::ReadRequest {
                digest: &revision,
                path: "SKILL.md",
                offset: 0,
                limit: 200,
            },
        )
        .await
        .unwrap();
    assert!(read.data.contains("Current instructions."));
}

async fn assert_skills_history_retired(pool: &PgPool) {
    let old_tables: (bool, bool) = sqlx::query_as(
        "SELECT to_regclass('skills_manager.skill_revisions') IS NULL, to_regclass('skills_manager.skill_delegation') IS NULL",
    ).fetch_one(pool).await.unwrap();
    assert_eq!(old_tables, (true, true));
    let version: String =
        sqlx::query_scalar("SELECT version FROM skills_manager.skills_manager_schema")
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(version, "0002_current");
}
