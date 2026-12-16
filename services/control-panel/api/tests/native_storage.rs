//! Native SQLite migration acceptance. Each test uses isolated disposable state.
//! Schema evolution must preserve retained data and reject unknown or drifting revisions.
#[path = "native/schema_fixture.rs"]
mod schema_fixture;

use briareus_control_panel_api::{
    crypto::CredentialCipher,
    database::{Database, DatabaseSettings},
    migrations::HEAD,
};
use sqlx::SqlitePool;

struct SqliteFixture {
    db: Database,
}

impl SqliteFixture {
    async fn memory() -> Self {
        Self::connect(":memory:".into()).await
    }

    async fn connect(path: std::path::PathBuf) -> Self {
        Self {
            db: Database::connect(DatabaseSettings::Sqlite(path))
                .await
                .unwrap(),
        }
    }

    fn pool(&self) -> &SqlitePool {
        let Database::Sqlite(pool) = &self.db else {
            unreachable!()
        };
        pool
    }

    async fn exec(&self, sql: &'static str) {
        sqlx::query(sql).execute(self.pool()).await.unwrap();
    }

    async fn script(&self, sql: &'static str) {
        sqlx::raw_sql(sql).execute(self.pool()).await.unwrap();
    }

    async fn number(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn text(&self, sql: &'static str) -> String {
        sqlx::query_scalar(sql)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    async fn install_baseline(&self) {
        self.script(include_str!("../migrations/sqlite/0001_initial.sql"))
            .await;
    }

    async fn assert_current_revision(&self) {
        assert_eq!(
            self.text("SELECT version FROM control_panel_schema").await,
            HEAD
        );
    }

    async fn assert_owner_tables_retired(&self) {
        let remaining = self.number(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('grafana_runtime_settings','github_accounts')"
        ).await;
        assert_eq!(
            remaining, 0,
            "former Panel account/policy tables must be retired"
        );
    }
}

async fn assert_fresh_schema_contents(fixture: &SqliteFixture) {
    fixture.assert_current_revision().await;
    assert_eq!(
        fixture
            .number("SELECT count(*) FROM sqlite_schema WHERE name='grafana_runtime_settings'")
            .await,
        0,
        "fresh schema must not recreate legacy Grafana policy"
    );
    assert_eq!(
        fixture
            .number("SELECT count(*) FROM sqlite_schema WHERE name='cached_snapshots'")
            .await,
        1
    );
}

#[tokio::test]
async fn sqlite_fresh_idempotent_and_concurrent() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = SqliteFixture::connect(dir.path().join("test.sqlite3")).await;
    let (a, b) = tokio::join!(fixture.db.migrate(), fixture.db.migrate());
    a.unwrap();
    b.unwrap();
    assert_fresh_schema_contents(&fixture).await;
    fixture.db.migrate().await.unwrap();
}

async fn assert_partial_schema_rejected(fixture: &SqliteFixture) {
    fixture
        .exec("CREATE TABLE github_accounts (id VARCHAR(36) NOT NULL PRIMARY KEY)")
        .await;
    assert!(fixture.db.migrate().await.is_err());
    let tables: Vec<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_schema WHERE type='table'")
            .fetch_all(fixture.pool())
            .await
            .unwrap();
    assert_eq!(tables, vec!["github_accounts"]);
    fixture.exec("DROP TABLE github_accounts").await;
}

async fn assert_unknown_revision_rejected(fixture: &SqliteFixture) {
    fixture.db.migrate().await.unwrap();
    fixture
        .exec("UPDATE control_panel_schema SET version='9999_future'")
        .await;
    assert!(fixture.db.migrate().await.is_err());
    assert_eq!(
        fixture
            .text("SELECT version FROM control_panel_schema")
            .await,
        "9999_future"
    );
}

#[tokio::test]
async fn sqlite_rejects_unknown_revision_and_partial_schema() {
    let fixture = SqliteFixture::memory().await;
    assert_partial_schema_rejected(&fixture).await;
    assert_unknown_revision_rejected(&fixture).await;
}

#[tokio::test]
async fn sqlite_rejects_schema_drift_at_existing_head() {
    let fixture = SqliteFixture::memory().await;
    fixture.db.migrate().await.unwrap();
    fixture
        .exec("DROP INDEX ix_cached_snapshots_category")
        .await;
    assert!(fixture.db.migrate().await.is_err());
    fixture.assert_current_revision().await;
}

async fn seed_predecessor_baseline(fixture: &SqliteFixture) {
    fixture.install_baseline().await;
    fixture.script("CREATE TABLE alembic_version (version_num VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO alembic_version VALUES ('0004_grafana_policy');").await;
}

async fn assert_baseline_retained(fixture: &SqliteFixture, original_root: i64) {
    assert_eq!(
        fixture
            .number("SELECT rootpage FROM sqlite_schema WHERE name='cached_snapshots'")
            .await,
        original_root
    );
    fixture.assert_current_revision().await;
    assert_eq!(
        fixture
            .number("SELECT count(*) FROM sqlite_schema WHERE name='alembic_version'")
            .await,
        0
    );
    fixture.assert_owner_tables_retired().await;
}

#[tokio::test]
async fn sqlite_baseline_adoption_preserves_retained_tables() {
    let fixture = SqliteFixture::memory().await;
    seed_predecessor_baseline(&fixture).await;
    fixture
        .exec("UPDATE grafana_runtime_settings SET writes_enabled=TRUE, revision=17")
        .await;
    let original_root = fixture
        .number("SELECT rootpage FROM sqlite_schema WHERE name='cached_snapshots'")
        .await;
    fixture.db.migrate().await.unwrap();
    assert_baseline_retained(&fixture, original_root).await;
    fixture.db.migrate().await.unwrap();
}

async fn seed_older_predecessor(fixture: &SqliteFixture) {
    fixture.install_baseline().await;
    fixture.script("CREATE TABLE alembic_version (version_num VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO alembic_version VALUES ('0003_grafana_accounts');").await;
}

async fn assert_incompatible_head_rejected(fixture: &SqliteFixture) {
    fixture
        .exec("UPDATE alembic_version SET version_num='0004_grafana_policy'")
        .await;
    fixture.exec("DROP INDEX ix_github_accounts_alias").await;
    assert!(fixture.db.migrate().await.is_err());
    assert_eq!(
        fixture
            .text("SELECT version_num FROM alembic_version")
            .await,
        "0004_grafana_policy"
    );
    assert_eq!(
        fixture
            .number("SELECT count(*) FROM sqlite_schema WHERE name='control_panel_schema'")
            .await,
        0
    );
}

#[tokio::test]
async fn sqlite_rejects_older_marker_and_incompatible_head_without_adoption() {
    let fixture = SqliteFixture::memory().await;
    seed_older_predecessor(&fixture).await;
    assert!(fixture.db.migrate().await.is_err());
    assert_eq!(
        fixture
            .text("SELECT version_num FROM alembic_version")
            .await,
        "0003_grafana_accounts"
    );
    assert_incompatible_head_rejected(&fixture).await;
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

async fn seed_native_baseline(fixture: &SqliteFixture) {
    fixture.install_baseline().await;
    fixture.script("CREATE TABLE control_panel_schema(version VARCHAR(32) NOT NULL PRIMARY KEY); INSERT INTO control_panel_schema VALUES ('0001_initial'); INSERT INTO mcp_runtime_settings(id,call_timeout_seconds) VALUES(1,200); UPDATE grafana_runtime_settings SET writes_enabled=TRUE, revision=17;").await;
}

async fn assert_native_drift_rejected(fixture: &SqliteFixture) {
    // Reject unexpected schema changes before any destructive DDL.
    fixture.exec("DROP INDEX ix_github_accounts_alias").await;
    assert!(fixture.db.migrate().await.is_err());
    assert_eq!(
        fixture
            .number("SELECT call_timeout_seconds FROM mcp_runtime_settings WHERE id=1")
            .await,
        200
    );
}

async fn assert_native_timeout_retired(fixture: &SqliteFixture) {
    assert_eq!(
        fixture
            .number("SELECT count(*) FROM sqlite_schema WHERE name='mcp_runtime_settings'")
            .await,
        0
    );
    fixture.assert_owner_tables_retired().await;
    fixture.assert_current_revision().await;
}

#[tokio::test]
async fn sqlite_native_upgrade_retires_only_global_timeout() {
    let fixture = SqliteFixture::memory().await;
    seed_native_baseline(&fixture).await;
    assert_native_drift_rejected(&fixture).await;
    fixture
        .exec("CREATE UNIQUE INDEX ix_github_accounts_alias ON github_accounts(alias)")
        .await;
    fixture.db.migrate().await.unwrap();
    fixture.db.migrate().await.unwrap();
    assert_native_timeout_retired(&fixture).await;
}

async fn restore_git_identity_schema(fixture: &SqliteFixture) {
    schema_fixture::restore_retired_tables(&fixture.db).await;
    fixture.script("DROP TABLE signoz_runtime_settings; DROP TABLE skill_revisions; DROP TABLE skill_sources; UPDATE control_panel_schema SET version='0005_account_commit_identity'; UPDATE grafana_runtime_settings SET revision=41 WHERE id=1; INSERT INTO github_runtime_settings(id,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled,commit_name,commit_email) VALUES (1,TRUE,TRUE,FALSE,'Fixture Author','fixture@example.invalid') ON CONFLICT(id) DO UPDATE SET commit_name=excluded.commit_name,commit_email=excluded.commit_email;").await;
}

async fn assert_old_skills_retired(fixture: &SqliteFixture) {
    fixture.assert_current_revision().await;
    assert_eq!(fixture.number(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('grafana_runtime_settings','github_runtime_settings')"
    ).await, 0, "former Panel policies must be retired");
    assert_eq!(fixture.number(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('skill_sources','skill_revisions')"
    ).await, 0);
}

#[tokio::test]
async fn sqlite_skills_upgrade_from_git_identity_preserves_existing_settings() {
    let fixture = SqliteFixture::memory().await;
    fixture.db.migrate().await.unwrap();
    // Only the disposable fixture is reverted to the exact previous native head.
    restore_git_identity_schema(&fixture).await;
    fixture.db.migrate().await.unwrap();
    fixture.db.migrate().await.unwrap();
    assert_old_skills_retired(&fixture).await;
}
