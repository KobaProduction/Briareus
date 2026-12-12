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
impl PolicyStore {
    pub async fn from_env() -> anyhow::Result<Self> {
        let value = |k: &str, d: &str| env::var(k).unwrap_or_else(|_| d.into());
        let result = match value("GRAFANA_DATABASE_BACKEND", "postgresql").as_str() {
            "postgresql" => {
                let host = value("POSTGRES_HOST", "postgres");
                let username = value("POSTGRES_USERNAME", "postgres");
                let database = value("POSTGRES_DATABASE", "briareus");
                let password = Zeroizing::new(value("POSTGRES_PASSWORD", ""));
                let port: u16 = value("POSTGRES_PORT", "5432").parse()?;
                anyhow::ensure!(
                    !host.is_empty()
                        && !username.is_empty()
                        && !database.is_empty()
                        && !password.is_empty()
                        && port != 0,
                    "missing Grafana PostgreSQL settings"
                );
                let pool = PgPoolOptions::new()
                    .max_connections(4)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_with(
                        PgConnectOptions::new_without_pgpass()
                            .host(&host)
                            .port(port)
                            .username(&username)
                            .password(&password)
                            .database(&database)
                            .options([("search_path", "grafana_hand")]),
                    )
                    .await
                    .map_err(|_| anyhow::anyhow!("Grafana policy storage unavailable"))?;
                Self::prepare_postgres(&pool).await.map_err(|_| {
                    anyhow::anyhow!("Grafana policy migration or validation failed")
                })?;
                Self::Postgres(pool)
            }
            "sqlite" => {
                let path = value("GRAFANA_SQLITE_PATH", "");
                anyhow::ensure!(
                    !path.is_empty() && path != ":memory:",
                    "explicit Grafana SQLite fixture path required"
                );
                let pool = SqlitePoolOptions::new()
                    .max_connections(2)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_with(
                        SqliteConnectOptions::new()
                            .filename(path)
                            .create_if_missing(true)
                            .busy_timeout(Duration::from_secs(5)),
                    )
                    .await
                    .map_err(|_| anyhow::anyhow!("Grafana fixture policy storage unavailable"))?;
                Self::prepare_sqlite(&pool)
                    .await
                    .map_err(|_| anyhow::anyhow!("Grafana fixture policy validation failed"))?;
                Self::Sqlite(pool)
            }
            _ => anyhow::bail!("invalid Grafana database backend"),
        };
        Ok(result)
    }
    async fn prepare_postgres(pool: &PgPool) -> Result<(), Failure> {
        let mut tx = pool.begin().await?;
        // Serialize initial creation and the single forward schema upgrade.
        sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736003)")
            .execute(&mut *tx)
            .await?;
        let exists: bool = sqlx::query_scalar("SELECT to_regnamespace('grafana_hand') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await?;
        if !exists {
            sqlx::raw_sql(
                "CREATE SCHEMA grafana_hand;
                 SET LOCAL search_path TO grafana_hand;
                 CREATE TABLE schema_version(version INTEGER PRIMARY KEY);
                 INSERT INTO schema_version VALUES (2);",
            )
            .execute(&mut *tx)
            .await?;
            sqlx::raw_sql(SCHEMA).execute(&mut *tx).await?;
            let policy = Policy::core_read_only();
            sqlx::query(
                "INSERT INTO grafana_hand.tool_policy(id,revision,policy_json) VALUES (1,$1,$2)",
            )
            .bind(policy.revision)
            .bind(encode(&policy)?)
            .execute(&mut *tx)
            .await?;
        } else {
            let versions: Vec<i32> =
                sqlx::query_scalar("SELECT version FROM grafana_hand.schema_version")
                    .fetch_all(&mut *tx)
                    .await?;
            match versions.as_slice() {
                [1] => {
                    let (revision, json): (i32, String) =
                        sqlx::query_as(PG_READ).fetch_one(&mut *tx).await?;
                    let converted =
                        crate::policy_upgrade::convert(revision, &json).ok_or(Failure::Storage)?;
                    sqlx::query("UPDATE grafana_hand.tool_policy SET policy_json=$1 WHERE id=1")
                        .bind(encode(&converted)?)
                        .execute(&mut *tx)
                        .await?;
                    // The retired recovery column has no runtime reader.
                    sqlx::query(
                        "ALTER TABLE grafana_hand.tool_policy DROP COLUMN legacy_snapshot_json",
                    )
                    .execute(&mut *tx)
                    .await?;
                    // This orphaned function belongs only to the original
                    // Panel-to-Hand cutover, never to the current owner schema.
                    sqlx::query("DROP FUNCTION IF EXISTS grafana_hand.reject_legacy_write()")
                        .execute(&mut *tx)
                        .await?;
                    sqlx::query("UPDATE grafana_hand.schema_version SET version=2 WHERE version=1")
                        .execute(&mut *tx)
                        .await?;
                }
                [2] => {}
                _ => return Err(Failure::Storage),
            }
        }
        let versions: Vec<i32> =
            sqlx::query_scalar("SELECT version FROM grafana_hand.schema_version")
                .fetch_all(&mut *tx)
                .await?;
        if versions.as_slice() != [2] {
            return Err(Failure::Storage);
        }
        let (revision, json): (i32, String) = sqlx::query_as(PG_READ).fetch_one(&mut *tx).await?;
        decode(revision, &json)?;
        tx.commit().await?;
        Ok(())
    }

    async fn prepare_sqlite(pool: &SqlitePool) -> Result<(), Failure> {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_version')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if !exists {
            let count: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'",
            )
            .fetch_one(&mut *tx)
            .await?;
            if count != 0 {
                return Err(Failure::Storage);
            }
            sqlx::raw_sql(
                "CREATE TABLE schema_version(version INTEGER PRIMARY KEY);
                 INSERT INTO schema_version VALUES (2);",
            )
            .execute(&mut *tx)
            .await?;
            sqlx::raw_sql(SCHEMA).execute(&mut *tx).await?;
            let policy = Policy::core_read_only();
            sqlx::query("INSERT INTO tool_policy(id,revision,policy_json) VALUES (1,?1,?2)")
                .bind(policy.revision)
                .bind(encode(&policy)?)
                .execute(&mut *tx)
                .await?;
        } else {
            let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM schema_version")
                .fetch_all(&mut *tx)
                .await?;
            match versions.as_slice() {
                [1] => {
                    let (revision, json): (i32, String) =
                        sqlx::query_as(SQLITE_READ).fetch_one(&mut *tx).await?;
                    let converted =
                        crate::policy_upgrade::convert(revision, &json).ok_or(Failure::Storage)?;
                    sqlx::query("UPDATE tool_policy SET policy_json=?1 WHERE id=1")
                        .bind(encode(&converted)?)
                        .execute(&mut *tx)
                        .await?;
                    sqlx::query("ALTER TABLE tool_policy DROP COLUMN legacy_snapshot_json")
                        .execute(&mut *tx)
                        .await?;
                    sqlx::query("UPDATE schema_version SET version=2 WHERE version=1")
                        .execute(&mut *tx)
                        .await?;
                }
                [2] => {}
                _ => return Err(Failure::Storage),
            }
        }
        let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM schema_version")
            .fetch_all(&mut *tx)
            .await?;
        if versions.as_slice() != [2] {
            return Err(Failure::Storage);
        }
        let (revision, json): (i32, String) =
            sqlx::query_as(SQLITE_READ).fetch_one(&mut *tx).await?;
        decode(revision, &json)?;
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

    #[tokio::test]
    async fn sqlite_owner_retains_policy_and_rejects_stale_writes() {
        let root = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(root.path().join("owner.sqlite"))
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options.clone())
            .await
            .unwrap();
        PolicyStore::prepare_sqlite(&pool).await.unwrap();
        let store = PolicyStore::Sqlite(pool.clone());
        let initial = store.current().await.unwrap();
        let (a, b) = tokio::join!(
            store.update(change(
                &initial,
                Some(vec!["grafana_query_prometheus".into()])
            )),
            store.update(change(
                &initial,
                Some(vec!["grafana_query_prometheus".into()])
            ))
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let p = store.current().await.unwrap();
        assert_eq!(p.revision, 2);
        assert!(!p.allows_name("grafana_run_panel_query"));
        let saved = store.update(change(&p, None)).await.unwrap();
        assert_eq!(saved.disabled_tools, p.disabled_tools);
        pool.close().await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        PolicyStore::prepare_sqlite(&pool).await.unwrap();
        let store = PolicyStore::Sqlite(pool.clone());
        assert_eq!(store.current().await.unwrap(), saved);
        sqlx::query("UPDATE tool_policy SET policy_json='corrupt'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(store.current().await.is_err());
        assert!(PolicyStore::prepare_sqlite(&pool).await.is_err());
    }

    #[tokio::test]
    async fn inline_preferences_and_reset_survive_owner_sqlite_restart() {
        let root = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(root.path().join("inline.sqlite"))
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(options.clone())
            .await
            .unwrap();
        PolicyStore::prepare_sqlite(&pool).await.unwrap();
        let store = PolicyStore::Sqlite(pool.clone());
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
        // Reset pending MCP approvals is a revision-only change; it revokes outstanding
        // per-call consent tokens without broadening write permissions.
        let reset = store.update(change(&enabled, None)).await.unwrap();
        assert_eq!(reset.revision, enabled.revision + 1);
        assert_eq!(reset.inline_approval_minutes, 30);
        assert_eq!(
            reset.default_write_permission,
            briareus_grafana_policy::WritePermission::Ask
        );
        pool.close().await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        PolicyStore::prepare_sqlite(&pool).await.unwrap();
        assert_eq!(
            PolicyStore::Sqlite(pool.clone()).current().await.unwrap(),
            reset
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
        fn start() -> Self {
            let bin = std::path::PathBuf::from(
                env::var("BRIAREUS_TEST_PG_BIN_DIR")
                    .expect("explicit disposable PostgreSQL toolchain"),
            );
            let root = tempfile::Builder::new()
                .prefix("grafana-policy-pg-")
                .tempdir_in("/tmp")
                .unwrap();
            let socket = root.path().join("socket");
            std::fs::create_dir(&socket).unwrap();
            let data = root.path().join("data");
            let r = std::process::Command::new(bin.join("initdb"))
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
                r.status.success(),
                "initdb: {}",
                String::from_utf8_lossy(&r.stderr)
            );
            let r = std::process::Command::new(bin.join("pg_ctl"))
                .arg("-D")
                .arg(&data)
                .args([
                    "-o",
                    &format!(
                        "-c listen_addresses='' -c unix_socket_directories={} -p 5432",
                        socket.display()
                    ),
                    "-l",
                ])
                .arg(root.path().join("postgres.log"))
                .args(["-w", "start"])
                .output()
                .unwrap();
            assert!(
                r.status.success(),
                "pg_ctl: {}",
                String::from_utf8_lossy(&r.stderr)
            );
            Self { root, bin }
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
    #[tokio::test]
    #[ignore = "requires explicit disposable local PostgreSQL toolchain"]
    async fn postgres_forward_upgrade_preserves_policy_and_removes_retired_column() {
        let fixture = PostgresFixture::start();
        let pool = fixture.pool().await;
        sqlx::raw_sql(
            "CREATE SCHEMA grafana_hand;
             CREATE TABLE grafana_hand.schema_version(version INTEGER PRIMARY KEY);
             INSERT INTO grafana_hand.schema_version VALUES(1);
             CREATE TABLE grafana_hand.tool_policy(
                id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL,
                policy_json TEXT NOT NULL, legacy_snapshot_json TEXT);
             INSERT INTO grafana_hand.tool_policy VALUES(
                1,17,
                '{\"enabled_categories\":[\"Dashboard\",\"Prometheus\"],
                  \"writes_enabled\":true,\"inline_approval_minutes\":30,
                  \"write_permissions\":{\"grafana_update_dashboard\":\"deny\"},
                  \"revision\":17,\"disabled_tools\":[\"grafana_query_prometheus\"]}',
                'retired evidence'
             );",
        )
        .execute(&pool)
        .await
        .unwrap();
        let (a, b) = tokio::join!(
            PolicyStore::prepare_postgres(&pool),
            PolicyStore::prepare_postgres(&pool)
        );
        a.unwrap();
        b.unwrap();
        let store = PolicyStore::Postgres(pool.clone());
        let policy = store.current().await.unwrap();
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
        let version: i32 = sqlx::query_scalar("SELECT version FROM grafana_hand.schema_version")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(version, 2);
        let legacy_column: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM information_schema.columns
              WHERE table_schema='grafana_hand' AND table_name='tool_policy'
                AND column_name='legacy_snapshot_json')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!legacy_column);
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

    #[tokio::test]
    async fn sqlite_forward_upgrade_is_atomic_and_strict() {
        let root = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(root.path().join("v1.sqlite"))
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE schema_version(version INTEGER PRIMARY KEY);
             INSERT INTO schema_version VALUES(1);
             CREATE TABLE tool_policy(
               id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL,
               policy_json TEXT NOT NULL, legacy_snapshot_json TEXT
             );
             INSERT INTO tool_policy VALUES(
               1,12,
               '{\"enabled_categories\":[\"Dashboard\"],\"writes_enabled\":false,
                 \"ask_for_write_permission\":true,\"revision\":12}',
               'obsolete'
             );",
        )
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
        let version: i32 = sqlx::query_scalar("SELECT version FROM schema_version")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(version, 2);
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_info('tool_policy')")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert!(!columns.contains(&"legacy_snapshot_json".to_owned()));
        PolicyStore::prepare_sqlite(&pool).await.unwrap();

        sqlx::query("UPDATE tool_policy SET policy_json=?1")
            .bind(r#"{"enabled_categories":["Dashboard"],"writes_enabled":true,"revision":12}"#)
            .execute(&pool)
            .await
            .unwrap();
        assert!(store.current().await.is_err());
        assert!(PolicyStore::prepare_sqlite(&pool).await.is_err());
        pool.close().await;
    }
}

#[cfg(test)]
mod http_contract {
    use super::*;

    #[tokio::test]
    async fn private_management_updates_the_actual_policy_and_denies_anonymous_calls() {
        let root = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(root.path().join("policy.sqlite"))
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        PolicyStore::prepare_sqlite(&pool).await.unwrap();
        let store = PolicyStore::Sqlite(pool.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!(
            "http://{}{}",
            listener.local_addr().unwrap(),
            MANAGEMENT_PATH
        );
        let router = store.router("fixture-test-token").unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        assert_eq!(
            http.get(&origin).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            http.put(&origin)
                .json(&serde_json::json!({}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let owner = |method: reqwest::Method| {
            http.request(method, &origin)
                .bearer_auth("fixture-test-token")
        };
        let first = owner(reqwest::Method::GET)
            .send()
            .await
            .unwrap()
            .json::<Snapshot>()
            .await
            .unwrap();
        assert_eq!(first.available_tools.len(), 145);
        assert_eq!(first.effective_tools.len(), 24);
        let stale = PolicyUpdate {
            revision: first.revision - 1,
            enabled_categories: first.enabled_categories.clone(),
            default_write_permission: first.default_write_permission,
            inline_approval_enabled: first.inline_approval_enabled,
            inline_approval_minutes: first.inline_approval_minutes,
            write_permissions: first.write_permissions.clone(),
            disabled_tools: first.disabled_tools.clone(),
        };
        assert_eq!(
            owner(reqwest::Method::PUT)
                .json(&stale)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        let mut request = stale.clone();
        request.revision = first.revision;
        request.disabled_tools = vec!["grafana_query_prometheus".to_owned()];
        let updated = owner(reqwest::Method::PUT)
            .json(&request)
            .send()
            .await
            .unwrap()
            .json::<Snapshot>()
            .await
            .unwrap();
        assert_eq!(updated.revision, first.revision + 1);
        assert!(
            !updated
                .effective_tools
                .contains(&"grafana_query_prometheus".to_owned())
        );
        assert!(
            !updated
                .effective_tools
                .contains(&"grafana_run_panel_query".to_owned())
        );
        let mut current = request;
        current.revision = updated.revision;
        current.default_write_permission = briareus_grafana_policy::WritePermission::Ask;
        current.write_permissions.insert(
            "grafana_create_folder".into(),
            briareus_grafana_policy::WritePermission::Allow,
        );
        let accepted = owner(reqwest::Method::PUT)
            .json(&current)
            .send()
            .await
            .unwrap();
        assert_eq!(accepted.status(), StatusCode::OK);
        let invalid = serde_json::json!({
            "enabled_categories": updated.enabled_categories,
            "writes_enabled": true,
            "revision": updated.revision + 1
        });
        assert_eq!(
            owner(reqwest::Method::PUT)
                .json(&invalid)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let mut missing = serde_json::to_value(&current).unwrap();
        missing.as_object_mut().unwrap().remove("disabled_tools");
        assert_eq!(
            owner(reqwest::Method::PUT)
                .json(&missing)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let invalid_tool = PolicyUpdate {
            revision: updated.revision + 1,
            disabled_tools: vec!["unknown".into()],
            ..current
        };
        assert_eq!(
            owner(reqwest::Method::PUT)
                .json(&invalid_tool)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        server.abort();
        pool.close().await;
    }
}
