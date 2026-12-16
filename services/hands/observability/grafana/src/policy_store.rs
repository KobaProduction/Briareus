//! Grafana Hand owns the policy and its versioned owner schema.
//! Only the current strict API contract is available at runtime.
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use briareus_grafana_policy::{MANAGEMENT_PATH, Policy, PolicyUpdate, Snapshot, UpdateError};
use briareus_hand_core::HandError;
use sqlx::{
    PgPool, SqlitePool,
    postgres::{PgConnectOptions, PgPoolOptions},
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::{env, time::Duration};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

const PG_READ: &str = "SELECT revision,policy_json FROM grafana_hand.tool_policy WHERE id=1";
const SQLITE_READ: &str = "SELECT revision,policy_json FROM tool_policy WHERE id=1";
const SCHEMA: &str = include_str!("policy_schema_sqlite.sql");
#[derive(Clone)]
pub enum PolicyStore {
    Postgres(PgPool),
    Sqlite(SqlitePool),
}

#[derive(Debug)]
enum Failure {
    Invalid,
    Conflict,
    Storage,
}
impl From<sqlx::Error> for Failure {
    fn from(_: sqlx::Error) -> Self {
        Self::Storage
    }
}
impl From<UpdateError> for Failure {
    fn from(v: UpdateError) -> Self {
        match v {
            UpdateError::Invalid => Self::Invalid,
            UpdateError::Conflict => Self::Conflict,
        }
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::Invalid => (StatusCode::UNPROCESSABLE_ENTITY, "invalid Grafana policy"),
            Self::Conflict => (StatusCode::CONFLICT, "Grafana policy revision changed"),
            Self::Storage => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Grafana policy unavailable",
            ),
        };
        (status, Json(serde_json::json!({"message":message}))).into_response()
    }
}
fn decode(rev: i32, json: &str) -> Result<Policy, Failure> {
    let p: Policy = serde_json::from_str(json).map_err(|_| Failure::Storage)?;
    if p.revision != rev {
        return Err(Failure::Storage);
    }
    p.normalized().map_err(|_| Failure::Storage)
}
fn encode(p: &Policy) -> Result<String, Failure> {
    serde_json::to_string(p).map_err(|_| Failure::Storage)
}
fn setting(key: &str, fallback: &str) -> String {
    env::var(key).unwrap_or_else(|_| fallback.into())
}

fn postgres_connection() -> anyhow::Result<PgConnectOptions> {
    let host = setting("POSTGRES_HOST", "postgres");
    let username = setting("POSTGRES_USERNAME", "postgres");
    let database = setting("POSTGRES_DATABASE", "briareus");
    let password = Zeroizing::new(setting("POSTGRES_PASSWORD", ""));
    let port: u16 = setting("POSTGRES_PORT", "5432").parse()?;
    let complete = [&host, &username, &database]
        .iter()
        .all(|value| !value.is_empty())
        && !password.is_empty()
        && port != 0;
    anyhow::ensure!(complete, "missing Grafana PostgreSQL settings");
    Ok(PgConnectOptions::new_without_pgpass()
        .host(&host)
        .port(port)
        .username(&username)
        .password(&password)
        .database(&database)
        .options([("search_path", "grafana_hand")]))
}

fn sqlite_connection() -> anyhow::Result<SqliteConnectOptions> {
    let path = setting("GRAFANA_SQLITE_PATH", "");
    anyhow::ensure!(
        !path.is_empty() && path != ":memory:",
        "explicit Grafana SQLite fixture path required"
    );
    Ok(SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .busy_timeout(Duration::from_secs(5)))
}

impl PolicyStore {
    pub async fn from_env() -> anyhow::Result<Self> {
        match setting("GRAFANA_DATABASE_BACKEND", "postgresql").as_str() {
            "postgresql" => Self::open_postgres().await,
            "sqlite" => Self::open_sqlite().await,
            _ => anyhow::bail!("invalid Grafana database backend"),
        }
    }
    async fn open_postgres() -> anyhow::Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(postgres_connection()?)
            .await
            .map_err(|_| anyhow::anyhow!("Grafana policy storage unavailable"))?;
        Self::prepare_postgres(&pool)
            .await
            .map_err(|_| anyhow::anyhow!("Grafana policy migration or validation failed"))?;
        Ok(Self::Postgres(pool))
    }

    async fn open_sqlite() -> anyhow::Result<Self> {
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(sqlite_connection()?)
            .await
            .map_err(|_| anyhow::anyhow!("Grafana fixture policy storage unavailable"))?;
        Self::prepare_sqlite(&pool)
            .await
            .map_err(|_| anyhow::anyhow!("Grafana fixture policy validation failed"))?;
        Ok(Self::Sqlite(pool))
    }

    async fn create_postgres_schema(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), Failure> {
        sqlx::raw_sql(
            "CREATE SCHEMA grafana_hand;
             SET LOCAL search_path TO grafana_hand;
             CREATE TABLE schema_version(version INTEGER PRIMARY KEY);
             INSERT INTO schema_version VALUES (2);",
        )
        .execute(&mut **tx)
        .await?;
        sqlx::raw_sql(SCHEMA).execute(&mut **tx).await?;
        let policy = Policy::core_read_only();
        sqlx::query(
            "INSERT INTO grafana_hand.tool_policy(id,revision,policy_json) VALUES (1,$1,$2)",
        )
        .bind(policy.revision)
        .bind(encode(&policy)?)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn upgrade_postgres_schema(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), Failure> {
        let (revision, json): (i32, String) = sqlx::query_as(PG_READ).fetch_one(&mut **tx).await?;
        let converted = crate::policy_upgrade::convert(revision, &json).ok_or(Failure::Storage)?;
        sqlx::query("UPDATE grafana_hand.tool_policy SET policy_json=$1 WHERE id=1")
            .bind(encode(&converted)?)
            .execute(&mut **tx)
            .await?;
        // Schema v1 compatibility is removed only after the policy was converted.
        sqlx::raw_sql(
            "ALTER TABLE grafana_hand.tool_policy DROP COLUMN legacy_snapshot_json;
             DROP FUNCTION IF EXISTS grafana_hand.reject_legacy_write();
             UPDATE grafana_hand.schema_version SET version=2 WHERE version=1;",
        )
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn postgres_version(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<Vec<i32>, Failure> {
        Ok(
            sqlx::query_scalar("SELECT version FROM grafana_hand.schema_version")
                .fetch_all(&mut **tx)
                .await?,
        )
    }

    async fn prepare_existing_postgres(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), Failure> {
        match Self::postgres_version(tx).await?.as_slice() {
            [1] => Self::upgrade_postgres_schema(tx).await,
            [2] => Ok(()),
            _ => Err(Failure::Storage),
        }
    }

    async fn verify_postgres_schema(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> Result<(), Failure> {
        if Self::postgres_version(tx).await?.as_slice() != [2] {
            return Err(Failure::Storage);
        }
        let (revision, json): (i32, String) = sqlx::query_as(PG_READ).fetch_one(&mut **tx).await?;
        decode(revision, &json)?;
        Ok(())
    }

    async fn prepare_postgres(pool: &PgPool) -> Result<(), Failure> {
        let mut tx = pool.begin().await?;
        // Advisory transaction lock serializes creation and forward migration.
        sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736003)")
            .execute(&mut *tx)
            .await?;
        let exists: bool = sqlx::query_scalar("SELECT to_regnamespace('grafana_hand') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await?;
        if exists {
            Self::prepare_existing_postgres(&mut tx).await?;
        } else {
            Self::create_postgres_schema(&mut tx).await?;
        }
        Self::verify_postgres_schema(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn require_empty_sqlite(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<(), Failure> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
        )
        .fetch_one(&mut **tx)
        .await?;
        if count != 0 {
            return Err(Failure::Storage);
        }
        Ok(())
    }

    async fn create_sqlite_schema(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<(), Failure> {
        Self::require_empty_sqlite(tx).await?;
        sqlx::raw_sql(
            "CREATE TABLE schema_version(version INTEGER PRIMARY KEY);
             INSERT INTO schema_version VALUES (2);",
        )
        .execute(&mut **tx)
        .await?;
        sqlx::raw_sql(SCHEMA).execute(&mut **tx).await?;
        let policy = Policy::core_read_only();
        sqlx::query("INSERT INTO tool_policy(id,revision,policy_json) VALUES (1,?1,?2)")
            .bind(policy.revision)
            .bind(encode(&policy)?)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }

    async fn upgrade_sqlite_schema(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<(), Failure> {
        let (revision, json): (i32, String) =
            sqlx::query_as(SQLITE_READ).fetch_one(&mut **tx).await?;
        let converted = crate::policy_upgrade::convert(revision, &json).ok_or(Failure::Storage)?;
        sqlx::query("UPDATE tool_policy SET policy_json=?1 WHERE id=1")
            .bind(encode(&converted)?)
            .execute(&mut **tx)
            .await?;
        sqlx::raw_sql(
            "ALTER TABLE tool_policy DROP COLUMN legacy_snapshot_json;
             UPDATE schema_version SET version=2 WHERE version=1;",
        )
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    async fn sqlite_version(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<Vec<i32>, Failure> {
        Ok(sqlx::query_scalar("SELECT version FROM schema_version")
            .fetch_all(&mut **tx)
            .await?)
    }

    async fn prepare_existing_sqlite(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<(), Failure> {
        match Self::sqlite_version(tx).await?.as_slice() {
            [1] => Self::upgrade_sqlite_schema(tx).await,
            [2] => Ok(()),
            _ => Err(Failure::Storage),
        }
    }

    async fn verify_sqlite_schema(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<(), Failure> {
        if Self::sqlite_version(tx).await?.as_slice() != [2] {
            return Err(Failure::Storage);
        }
        let (revision, json): (i32, String) =
            sqlx::query_as(SQLITE_READ).fetch_one(&mut **tx).await?;
        decode(revision, &json)?;
        Ok(())
    }

    async fn prepare_sqlite(pool: &SqlitePool) -> Result<(), Failure> {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_version')",
        ).fetch_one(&mut *tx).await?;
        if exists {
            Self::prepare_existing_sqlite(&mut tx).await?;
        } else {
            Self::create_sqlite_schema(&mut tx).await?;
        }
        Self::verify_sqlite_schema(&mut tx).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn current(&self) -> Result<Policy, Failure> {
        let (r, j): (i32, String) = match self {
            Self::Postgres(p) => sqlx::query_as(PG_READ).fetch_one(p).await?,
            Self::Sqlite(p) => sqlx::query_as(SQLITE_READ).fetch_one(p).await?,
        };
        decode(r, &j)
    }
    pub async fn read(&self) -> Result<Policy, HandError> {
        self.current().await.map_err(|_| HandError::Configuration)
    }
    async fn update(&self, request: PolicyUpdate) -> Result<Policy, Failure> {
        let current = self.current().await?;
        let p = request.apply(&current)?;
        let json = encode(&p)?;
        let changed=match self{
            Self::Postgres(pool)=>sqlx::query("UPDATE grafana_hand.tool_policy SET revision=$1,policy_json=$2 WHERE id=1 AND revision=$3")
                .bind(p.revision).bind(&json).bind(current.revision).execute(pool).await?.rows_affected(),
            Self::Sqlite(pool)=>sqlx::query("UPDATE tool_policy SET revision=?1,policy_json=?2 WHERE id=1 AND revision=?3")
                .bind(p.revision).bind(&json).bind(current.revision).execute(pool).await?.rows_affected(),
        };
        if changed != 1 {
            return Err(Failure::Conflict);
        }
        Ok(p)
    }
    pub fn router(&self, token: &str) -> anyhow::Result<Router> {
        anyhow::ensure!(
            !token.is_empty(),
            "private Grafana management token required"
        );
        let expected = Zeroizing::new(format!("Bearer {token}"));
        Ok(Router::new()
            .route(MANAGEMENT_PATH, get(read).put(update))
            .layer(DefaultBodyLimit::max(64 * 1024))
            .layer(middleware::from_fn_with_state(expected, authorize))
            .with_state(self.clone()))
    }
}
async fn authorize(
    State(expected): State<Zeroizing<String>>,
    request: Request,
    next: Next,
) -> Response {
    let mut headers = request
        .headers()
        .get_all(axum::http::header::AUTHORIZATION)
        .iter();
    let allowed = headers
        .next()
        .is_some_and(|h| h.as_bytes().ct_eq(expected.as_bytes()).into())
        && headers.next().is_none();
    if allowed {
        next.run(request).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}
async fn read(State(store): State<PolicyStore>) -> Result<Json<Snapshot>, Failure> {
    Ok(Json(Snapshot::from_policy(store.current().await?)))
}
async fn update(
    State(store): State<PolicyStore>,
    Json(request): Json<PolicyUpdate>,
) -> Result<Json<Snapshot>, Failure> {
    Ok(Json(Snapshot::from_policy(store.update(request).await?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn change(p: &Policy, disabled_tools: Option<Vec<String>>) -> PolicyUpdate {
        let mut update = PolicyUpdate::from(p);
        if let Some(disabled) = disabled_tools {
            update.disabled_tools = disabled;
        }
        update
    }

    fn fixture_options(root: &tempfile::TempDir, name: &str) -> SqliteConnectOptions {
        SqliteConnectOptions::new()
            .filename(root.path().join(name))
            .create_if_missing(true)
    }

    async fn test_sqlite_pool(options: SqliteConnectOptions, connections: u32) -> SqlitePool {
        SqlitePoolOptions::new()
            .max_connections(connections)
            .connect_with(options)
            .await
            .unwrap()
    }

    async fn prepared_pool(options: SqliteConnectOptions, connections: u32) -> SqlitePool {
        let pool = test_sqlite_pool(options, connections).await;
        PolicyStore::prepare_sqlite(&pool).await.unwrap();
        pool
    }

    async fn concurrent_revision_updates(store: &PolicyStore) -> Policy {
        let initial = store.current().await.unwrap();
        let proposal = change(&initial, Some(vec!["grafana_query_prometheus".into()]));
        let (first, second) = tokio::join!(store.update(proposal.clone()), store.update(proposal),);
        assert_ne!(first.is_ok(), second.is_ok());
        let current = store.current().await.unwrap();
        assert_eq!(current.revision, 2);
        assert!(!current.allows_name("grafana_run_panel_query"));
        let saved = store.update(change(&current, None)).await.unwrap();
        assert_eq!(saved.disabled_tools, current.disabled_tools);
        saved
    }

    async fn refuse_corrupt_sqlite_policy(pool: &SqlitePool) {
        sqlx::query("UPDATE tool_policy SET policy_json='corrupt'")
            .execute(pool)
            .await
            .unwrap();
        let store = PolicyStore::Sqlite(pool.clone());
        assert!(store.current().await.is_err());
        assert!(PolicyStore::prepare_sqlite(pool).await.is_err());
    }

    #[tokio::test]
    async fn sqlite_owner_retains_policy_and_rejects_stale_writes() {
        let root = tempfile::tempdir().unwrap();
        let options = fixture_options(&root, "owner.sqlite");
        let pool = prepared_pool(options.clone(), 2).await;
        let saved = concurrent_revision_updates(&PolicyStore::Sqlite(pool.clone())).await;
        pool.close().await;
        let pool = prepared_pool(options, 1).await;
        assert_eq!(
            PolicyStore::Sqlite(pool.clone()).current().await.unwrap(),
            saved,
        );
        refuse_corrupt_sqlite_policy(&pool).await;
        pool.close().await;
    }

    async fn enable_inline_approval(store: &PolicyStore) -> Policy {
        let initial = store.current().await.unwrap();
        assert_eq!(initial.inline_approval_minutes, 60);
        let mut request = change(&initial, None);
        request.default_write_permission = briareus_grafana_policy::WritePermission::Ask;
        request.inline_approval_enabled = true;
        request.inline_approval_minutes = 30;
        let enabled = store.update(request).await.unwrap();
        assert_eq!(enabled.revision, initial.revision + 1);
        assert!(enabled.inline_approval_enabled);
        assert_eq!(enabled.inline_approval_minutes, 30);
        assert!(enabled.can_request_approval("grafana_create_folder"));
        assert!(!enabled.allows_name("grafana_create_folder"));
        enabled
    }

    async fn reset_inline_approvals(store: &PolicyStore, enabled: &Policy) -> Policy {
        // Revision-only changes revoke pending one-use approvals without write grants.
        let reset = store.update(change(enabled, None)).await.unwrap();
        assert_eq!(reset.revision, enabled.revision + 1);
        assert_eq!(reset.inline_approval_minutes, 30);
        assert_eq!(
            reset.default_write_permission,
            briareus_grafana_policy::WritePermission::Ask
        );
        reset
    }

    #[tokio::test]
    async fn inline_preferences_and_reset_survive_owner_sqlite_restart() {
        let root = tempfile::tempdir().unwrap();
        let options = fixture_options(&root, "inline.sqlite");
        let pool = prepared_pool(options.clone(), 2).await;
        let store = PolicyStore::Sqlite(pool.clone());
        let enabled = enable_inline_approval(&store).await;
        let reset = reset_inline_approvals(&store, &enabled).await;
        pool.close().await;
        let pool = prepared_pool(options, 1).await;
        assert_eq!(
            PolicyStore::Sqlite(pool.clone()).current().await.unwrap(),
            reset,
        );
        pool.close().await;
    }

    // Only an isolated disposable Unix-socket cluster; never a supplied
    // production DSN. This tests the real native migration and old-writer fence.
    struct PostgresFixture {
        root: tempfile::TempDir,
        bin: std::path::PathBuf,
    }
    impl PostgresFixture {
        fn assert_command(output: std::process::Output, name: &str) {
            assert!(
                output.status.success(),
                "{name}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        fn initialize(&self) {
            let output = std::process::Command::new(self.bin.join("initdb"))
                .args([
                    "--no-instructions",
                    "--auth-local=trust",
                    "--auth-host=reject",
                    "-U",
                    "postgres",
                    "-D",
                ])
                .arg(self.root.path().join("data"))
                .output()
                .unwrap();
            Self::assert_command(output, "initdb");
        }

        fn start_server(&self) {
            let socket = self.root.path().join("socket");
            let options = format!(
                "-c listen_addresses='' -c unix_socket_directories={} -p 5432",
                socket.display(),
            );
            let output = std::process::Command::new(self.bin.join("pg_ctl"))
                .arg("-D")
                .arg(self.root.path().join("data"))
                .args(["-o", &options, "-l"])
                .arg(self.root.path().join("postgres.log"))
                .args(["-w", "start"])
                .output()
                .unwrap();
            Self::assert_command(output, "pg_ctl");
        }

        fn start() -> Self {
            let bin = std::path::PathBuf::from(
                env::var("BRIAREUS_TEST_PG_BIN_DIR")
                    .expect("explicit disposable PostgreSQL toolchain"),
            );
            let root = tempfile::Builder::new()
                .prefix("grafana-policy-pg-")
                .tempdir_in("/tmp")
                .unwrap();
            std::fs::create_dir(root.path().join("socket")).unwrap();
            let fixture = Self { root, bin };
            fixture.initialize();
            fixture.start_server();
            fixture
        }
        async fn pool(&self) -> PgPool {
            PgPoolOptions::new()
                .max_connections(4)
                .connect_with(
                    PgConnectOptions::new_without_pgpass()
                        .socket(self.root.path().join("socket"))
                        .port(5432)
                        .username("postgres")
                        .database("postgres")
                        .options([("search_path", "grafana_hand")]),
                )
                .await
                .unwrap()
        }
    }
    impl Drop for PostgresFixture {
        fn drop(&mut self) {
            let _ = std::process::Command::new(self.bin.join("pg_ctl"))
                .arg("-D")
                .arg(self.root.path().join("data"))
                .args(["-m", "immediate", "-w", "stop"])
                .output();
        }
    }
    const LEGACY_POSTGRES_POLICY: &str = r#"
        CREATE SCHEMA grafana_hand;
        CREATE TABLE grafana_hand.schema_version(version INTEGER PRIMARY KEY);
        INSERT INTO grafana_hand.schema_version VALUES(1);
        CREATE TABLE grafana_hand.tool_policy(
            id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL,
            policy_json TEXT NOT NULL, legacy_snapshot_json TEXT);
        INSERT INTO grafana_hand.tool_policy VALUES(
            1,17,
            '{"enabled_categories":["Dashboard","Prometheus"],
              "writes_enabled":true,"inline_approval_minutes":30,
              "write_permissions":{"grafana_update_dashboard":"deny"},
              "revision":17,"disabled_tools":["grafana_query_prometheus"]}',
            'retired evidence'
        );
    "#;

    async fn seed_legacy_postgres(pool: &PgPool) {
        sqlx::raw_sql(LEGACY_POSTGRES_POLICY)
            .execute(pool)
            .await
            .unwrap();
    }

    fn assert_converted_postgres_policy(policy: &Policy) {
        assert_eq!(policy.revision, 17);
        assert_eq!(
            policy.default_write_permission,
            briareus_grafana_policy::WritePermission::Allow
        );
        assert_eq!(policy.inline_approval_minutes, 30);
        assert_eq!(policy.enabled_categories, vec!["Dashboard", "Prometheus"]);
        assert_eq!(policy.disabled_tools, ["grafana_query_prometheus"]);
        assert_eq!(
            policy.write_permission("grafana_update_dashboard"),
            briareus_grafana_policy::WritePermission::Deny
        );
    }

    async fn assert_retired_pg_schema(pool: &PgPool) {
        let version: i32 = sqlx::query_scalar("SELECT version FROM grafana_hand.schema_version")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(version, 2);
        let legacy_column: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.columns
              WHERE table_schema='grafana_hand' AND table_name='tool_policy'
                AND column_name='legacy_snapshot_json')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(!legacy_column);
    }

    #[tokio::test]
    #[ignore = "requires explicit disposable local PostgreSQL toolchain"]
    async fn postgres_forward_upgrade_preserves_policy_and_removes_retired_column() {
        let fixture = PostgresFixture::start();
        let pool = fixture.pool().await;
        seed_legacy_postgres(&pool).await;
        let (first, second) = tokio::join!(
            PolicyStore::prepare_postgres(&pool),
            PolicyStore::prepare_postgres(&pool),
        );
        first.unwrap();
        second.unwrap();
        let store = PolicyStore::Postgres(pool.clone());
        let policy = store.current().await.unwrap();
        assert_converted_postgres_policy(&policy);
        assert_retired_pg_schema(&pool).await;
        let saved = store.update(change(&policy, Some(vec![]))).await.unwrap();
        assert_eq!(saved.revision, 18);
        PolicyStore::prepare_postgres(&pool).await.unwrap();
        assert_eq!(store.current().await.unwrap(), saved);
        pool.close().await;
    }

    #[tokio::test]
    #[ignore = "requires explicit disposable local PostgreSQL toolchain"]
    async fn postgres_fresh_install_uses_only_current_schema() {
        let fixture = PostgresFixture::start();
        let pool = fixture.pool().await;
        PolicyStore::prepare_postgres(&pool).await.unwrap();
        let current = PolicyStore::Postgres(pool.clone()).current().await.unwrap();
        assert_eq!(
            current.default_write_permission,
            briareus_grafana_policy::WritePermission::Deny
        );
        let version: i32 = sqlx::query_scalar("SELECT version FROM grafana_hand.schema_version")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(version, 2);
        pool.close().await;
    }

    const LEGACY_SQLITE_POLICY: &str = r#"
        CREATE TABLE schema_version(version INTEGER PRIMARY KEY);
        INSERT INTO schema_version VALUES(1);
        CREATE TABLE tool_policy(
            id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL,
            policy_json TEXT NOT NULL, legacy_snapshot_json TEXT);
        INSERT INTO tool_policy VALUES(
            1,12,
            '{"enabled_categories":["Dashboard"],"writes_enabled":false,
              "ask_for_write_permission":true,"revision":12}',
            'obsolete');
    "#;

    async fn assert_sqlite_schema_upgraded(pool: &SqlitePool) {
        let version: i32 = sqlx::query_scalar("SELECT version FROM schema_version")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(version, 2);
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('tool_policy')")
                .fetch_all(pool)
                .await
                .unwrap();
        assert!(!columns.contains(&"legacy_snapshot_json".to_owned()));
        PolicyStore::prepare_sqlite(pool).await.unwrap();
    }

    async fn reject_obsolete_sqlite_policy(pool: &SqlitePool) {
        sqlx::query("UPDATE tool_policy SET policy_json=?1")
            .bind(r#"{"enabled_categories":["Dashboard"],"writes_enabled":true,"revision":12}"#)
            .execute(pool)
            .await
            .unwrap();
        let store = PolicyStore::Sqlite(pool.clone());
        assert!(store.current().await.is_err());
        assert!(PolicyStore::prepare_sqlite(pool).await.is_err());
    }

    #[tokio::test]
    async fn sqlite_forward_upgrade_is_atomic_and_strict() {
        let root = tempfile::tempdir().unwrap();
        let pool = test_sqlite_pool(fixture_options(&root, "v1.sqlite"), 2).await;
        sqlx::raw_sql(LEGACY_SQLITE_POLICY)
            .execute(&pool)
            .await
            .unwrap();
        PolicyStore::prepare_sqlite(&pool).await.unwrap();
        let store = PolicyStore::Sqlite(pool.clone());
        let current = store.current().await.unwrap();
        assert_eq!(current.revision, 12);
        assert_eq!(
            current.default_write_permission,
            briareus_grafana_policy::WritePermission::Ask
        );
        assert_sqlite_schema_upgraded(&pool).await;
        reject_obsolete_sqlite_policy(&pool).await;
        pool.close().await;
    }
}

#[cfg(test)]
mod http_contract {
    use super::*;

    struct ManagementFixture {
        _root: tempfile::TempDir,
        pool: SqlitePool,
        server: tokio::task::JoinHandle<()>,
        http: reqwest::Client,
        origin: String,
    }

    impl Drop for ManagementFixture {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    impl ManagementFixture {
        async fn storage(root: &tempfile::TempDir) -> SqlitePool {
            let options = SqliteConnectOptions::new()
                .filename(root.path().join("policy.sqlite"))
                .create_if_missing(true);
            let pool = SqlitePoolOptions::new()
                .max_connections(2)
                .connect_with(options)
                .await
                .unwrap();
            PolicyStore::prepare_sqlite(&pool).await.unwrap();
            pool
        }

        async fn serve_owner(pool: &SqlitePool) -> (String, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!(
                "http://{}{}",
                listener.local_addr().unwrap(),
                MANAGEMENT_PATH
            );
            let router = PolicyStore::Sqlite(pool.clone())
                .router("fixture-test-token")
                .unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            (origin, server)
        }

        async fn start() -> Self {
            let root = tempfile::tempdir().unwrap();
            let pool = Self::storage(&root).await;
            let (origin, server) = Self::serve_owner(&pool).await;
            let http = reqwest::Client::builder().no_proxy().build().unwrap();
            Self {
                _root: root,
                pool,
                server,
                http,
                origin,
            }
        }

        fn owner(&self, method: reqwest::Method) -> reqwest::RequestBuilder {
            self.http
                .request(method, &self.origin)
                .bearer_auth("fixture-test-token")
        }

        async fn put(&self, payload: &impl serde::Serialize) -> reqwest::Response {
            self.owner(reqwest::Method::PUT)
                .json(payload)
                .send()
                .await
                .unwrap()
        }

        async fn snapshot(&self) -> Snapshot {
            self.owner(reqwest::Method::GET)
                .send()
                .await
                .unwrap()
                .json::<Snapshot>()
                .await
                .unwrap()
        }

        async fn anonymous_access_denied(&self) {
            let response = self.http.get(&self.origin).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            let response = self
                .http
                .put(&self.origin)
                .json(&serde_json::json!({}))
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }

        async fn disable_prometheus(&self, first: &Snapshot) -> (Snapshot, PolicyUpdate) {
            let mut request = from_snapshot(first);
            request.revision -= 1;
            assert_eq!(self.put(&request).await.status(), StatusCode::CONFLICT);
            request.revision = first.revision;
            request.disabled_tools = vec!["grafana_query_prometheus".to_owned()];
            let updated = self.put(&request).await.json::<Snapshot>().await.unwrap();
            assert_eq!(updated.revision, first.revision + 1);
            assert!(
                !updated
                    .effective_tools
                    .contains(&"grafana_query_prometheus".into())
            );
            assert!(
                !updated
                    .effective_tools
                    .contains(&"grafana_run_panel_query".into())
            );
            (updated, request)
        }

        async fn grant_folder_write(
            &self,
            updated: &Snapshot,
            mut policy: PolicyUpdate,
        ) -> PolicyUpdate {
            policy.revision = updated.revision;
            policy.default_write_permission = briareus_grafana_policy::WritePermission::Ask;
            policy.write_permissions.insert(
                "grafana_create_folder".into(),
                briareus_grafana_policy::WritePermission::Allow,
            );
            assert_eq!(self.put(&policy).await.status(), StatusCode::OK);
            policy
        }

        async fn reject_retired_policy_shape(&self, updated: &Snapshot) {
            let legacy = serde_json::json!({
                "enabled_categories":updated.enabled_categories,
                "writes_enabled":true, "revision":updated.revision + 1,
            });
            assert_eq!(
                self.put(&legacy).await.status(),
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }

        async fn reject_missing_policy_field(&self, current: &PolicyUpdate) {
            let mut missing = serde_json::to_value(current).unwrap();
            missing.as_object_mut().unwrap().remove("disabled_tools");
            assert_eq!(
                self.put(&missing).await.status(),
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }

        async fn reject_unknown_policy_tool(&self, updated: &Snapshot, current: PolicyUpdate) {
            let unknown = PolicyUpdate {
                revision: updated.revision + 1,
                disabled_tools: vec!["unknown".into()],
                ..current
            };
            assert_eq!(
                self.put(&unknown).await.status(),
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }

        async fn reject_obsolete_wire(&self, updated: &Snapshot, current: PolicyUpdate) {
            self.reject_retired_policy_shape(updated).await;
            self.reject_missing_policy_field(&current).await;
            self.reject_unknown_policy_tool(updated, current).await;
        }
    }

    fn from_snapshot(first: &Snapshot) -> PolicyUpdate {
        PolicyUpdate {
            revision: first.revision,
            enabled_categories: first.enabled_categories.clone(),
            default_write_permission: first.default_write_permission,
            inline_approval_enabled: first.inline_approval_enabled,
            inline_approval_minutes: first.inline_approval_minutes,
            write_permissions: first.write_permissions.clone(),
            disabled_tools: first.disabled_tools.clone(),
        }
    }

    #[tokio::test]
    async fn private_management_updates_the_actual_policy_and_denies_anonymous_calls() {
        let fixture = ManagementFixture::start().await;
        fixture.anonymous_access_denied().await;
        let first = fixture.snapshot().await;
        assert_eq!(first.available_tools.len(), 149);
        assert_eq!(first.effective_tools.len(), 26);
        let (updated, current) = fixture.disable_prometheus(&first).await;
        let current = fixture.grant_folder_write(&updated, current).await;
        fixture.reject_obsolete_wire(&updated, current).await;
        fixture.pool.close().await;
    }
}
