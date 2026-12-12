//! Grafana owns the authoritative tool policy. Production reads only its
//! schema; the legacy public row is touched solely in the atomic cutover.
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
        // Coordinate with every instance of this owner; never reimport a
        // policy after the first committed schema transfer.
        sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736003)")
            .execute(&mut *tx)
            .await?;
        let exists: bool = sqlx::query_scalar("SELECT to_regnamespace('grafana_hand') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await?;
        if exists {
            let version: Vec<i32> =
                sqlx::query_scalar("SELECT version FROM grafana_hand.schema_version")
                    .fetch_all(&mut *tx)
                    .await?;
            if version.as_slice() != [1] {
                return Err(Failure::Storage);
            }
            let (r, j): (i32, String) = sqlx::query_as(PG_READ).fetch_one(&mut *tx).await?;
            decode(r, &j)?;
            tx.commit().await?;
            return Ok(());
        }
        let (legacy,panel,alembic):(bool,bool,bool)=sqlx::query_as(
            "SELECT to_regclass('public.grafana_runtime_settings') IS NOT NULL, to_regclass('public.control_panel_schema') IS NOT NULL, to_regclass('public.alembic_version') IS NOT NULL"
        ).fetch_one(&mut *tx).await?;
        if (panel || alembic) && !legacy {
            return Err(Failure::Storage);
        }
        let mut p = Policy::core_read_only();
        let mut backup = None;
        if legacy {
            // Old policy writes cannot race the copy or resume after it.
            sqlx::raw_sql("LOCK TABLE public.grafana_runtime_settings IN SHARE ROW EXCLUSIVE MODE")
                .execute(&mut *tx)
                .await?;
            let rows:Vec<(i32,String,bool,i32)>=sqlx::query_as("SELECT id,enabled_categories_json,writes_enabled,revision FROM public.grafana_runtime_settings").fetch_all(&mut *tx).await?;
            let [(1, categories, writes, rev)] = rows.as_slice() else {
                return Err(Failure::Storage);
            };
            p = Policy {
                enabled_categories: serde_json::from_str(categories)
                    .map_err(|_| Failure::Storage)?,
                writes_enabled: *writes,
                ask_for_write_permission: false,
                inline_approval_enabled: false,
                inline_approval_minutes: 60,
                write_permissions: Default::default(),
                revision: *rev,
                disabled_tools: vec![],
            }
            .normalized()
            .map_err(|_| Failure::Storage)?;
            // Preserve the exact old categories serialization and revision
            // as recovery evidence, separate from the current policy.
            backup=Some(serde_json::json!({"enabled_categories_json":categories,"writes_enabled":writes,"revision":rev}).to_string());
        }
        sqlx::raw_sql("CREATE SCHEMA grafana_hand; SET LOCAL search_path TO grafana_hand; CREATE TABLE schema_version(version INTEGER PRIMARY KEY); INSERT INTO schema_version VALUES (1);").execute(&mut *tx).await?;
        sqlx::raw_sql(SCHEMA).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO grafana_hand.tool_policy(id,revision,policy_json,legacy_snapshot_json) VALUES (1,$1,$2,$3)")
            .bind(p.revision).bind(encode(&p)?).bind(backup).execute(&mut *tx).await?;
        if legacy {
            // A stale pre-cutover Hand must not execute from frozen grants.
            // Neutralize the old row and fence all legacy writes atomically.
            sqlx::query("UPDATE public.grafana_runtime_settings SET enabled_categories_json='[]',writes_enabled=FALSE WHERE id=1").execute(&mut *tx).await?;
            sqlx::raw_sql(include_str!("policy_legacy_fence.sql"))
                .execute(&mut *tx)
                .await?;
        }
        let (rev, j): (i32, String) = sqlx::query_as(PG_READ).fetch_one(&mut *tx).await?;
        if decode(rev, &j)? != p {
            return Err(Failure::Storage);
        }
        tx.commit().await?;
        Ok(())
    }
    async fn prepare_sqlite(pool: &SqlitePool) -> Result<(), Failure> {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_version')").fetch_one(&mut *tx).await?;
        if !exists {
            let count:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%'").fetch_one(&mut *tx).await?;
            if count != 0 {
                return Err(Failure::Storage);
            }
            sqlx::raw_sql("CREATE TABLE schema_version(version INTEGER PRIMARY KEY); INSERT INTO schema_version VALUES(1);").execute(&mut *tx).await?;
            sqlx::raw_sql(SCHEMA).execute(&mut *tx).await?;
            let p = Policy::core_read_only();
            sqlx::query("INSERT INTO tool_policy(id,revision,policy_json) VALUES (1,?1,?2)")
                .bind(p.revision)
                .bind(encode(&p)?)
                .execute(&mut *tx)
                .await?;
        }
        let version: Vec<i32> = sqlx::query_scalar("SELECT version FROM schema_version")
            .fetch_all(&mut *tx)
            .await?;
        if version.as_slice() != [1] {
            return Err(Failure::Storage);
        }
        let (r, j): (i32, String) = sqlx::query_as(SQLITE_READ).fetch_one(&mut *tx).await?;
        decode(r, &j)?;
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
        PolicyUpdate {
            enabled_categories: p.enabled_categories.clone(),
            writes_enabled: p.writes_enabled,
            ask_for_write_permission: None,
            inline_approval_enabled: None,
            inline_approval_minutes: None,
            write_permissions: None,
            revision: p.revision,
            disabled_tools,
        }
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
        request.ask_for_write_permission = Some(true);
        request.inline_approval_enabled = Some(true);
        request.inline_approval_minutes = Some(30);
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
        assert!(!reset.writes_enabled);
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
    async fn postgres_legacy_transfer_and_independent_policy() {
        let fixture = PostgresFixture::start();
        let pool = fixture.pool().await;
        sqlx::raw_sql("CREATE TABLE public.control_panel_schema(version TEXT PRIMARY KEY); INSERT INTO public.control_panel_schema VALUES ('0007_signoz_alert_policy'); CREATE TABLE public.grafana_runtime_settings(id INTEGER PRIMARY KEY,enabled_categories_json TEXT NOT NULL,writes_enabled BOOLEAN NOT NULL,revision INTEGER NOT NULL); INSERT INTO public.grafana_runtime_settings VALUES(1,'[\"Dashboard\",\"Prometheus\"]',TRUE,17);").execute(&pool).await.unwrap();
        let (a, b) = tokio::join!(
            PolicyStore::prepare_postgres(&pool),
            PolicyStore::prepare_postgres(&pool)
        );
        a.unwrap();
        b.unwrap();
        let store = PolicyStore::Postgres(pool.clone());
        let old = store.current().await.unwrap();
        assert_eq!(old.revision, 17);
        assert!(old.writes_enabled);
        assert_eq!(old.enabled_categories, vec!["Dashboard", "Prometheus"]);
        let legacy:(String,bool,i32)=sqlx::query_as("SELECT enabled_categories_json,writes_enabled,revision FROM public.grafana_runtime_settings").fetch_one(&pool).await.unwrap();
        assert_eq!(legacy, ("[]".into(), false, 17));
        assert!(
            sqlx::query("UPDATE public.grafana_runtime_settings SET writes_enabled=TRUE")
                .execute(&pool)
                .await
                .is_err()
        );
        let backup: String =
            sqlx::query_scalar("SELECT legacy_snapshot_json FROM grafana_hand.tool_policy")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&backup).unwrap()["revision"],
            17
        );
        let new = store
            .update(change(&old, Some(vec!["grafana_query_prometheus".into()])))
            .await
            .unwrap();
        assert_eq!(new.revision, 18);
        // Prove restart does not read or re-import the legacy policy.
        // This is a disposable DB, not the production recovery source.
        sqlx::raw_sql(
            "DROP TABLE public.grafana_runtime_settings; DROP TABLE public.control_panel_schema;",
        )
        .execute(&pool)
        .await
        .unwrap();
        PolicyStore::prepare_postgres(&pool).await.unwrap();
        assert_eq!(store.current().await.unwrap(), new);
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
            writes_enabled: false,
            ask_for_write_permission: None,
            inline_approval_enabled: None,
            inline_approval_minutes: None,
            write_permissions: None,
            disabled_tools: None,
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
        let request = PolicyUpdate {
            revision: first.revision,
            enabled_categories: first.enabled_categories.clone(),
            writes_enabled: false,
            ask_for_write_permission: None,
            inline_approval_enabled: None,
            inline_approval_minutes: None,
            write_permissions: None,
            disabled_tools: Some(vec!["grafana_query_prometheus".to_owned()]),
        };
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
        // An older UI that omits individual overrides never grants access.
        let legacy = PolicyUpdate {
            revision: updated.revision,
            enabled_categories: updated.enabled_categories.clone(),
            writes_enabled: true,
            ask_for_write_permission: None,
            inline_approval_enabled: None,
            inline_approval_minutes: None,
            write_permissions: None,
            disabled_tools: None,
        };
        let retained = owner(reqwest::Method::PUT)
            .json(&legacy)
            .send()
            .await
            .unwrap()
            .json::<Snapshot>()
            .await
            .unwrap();
        assert_eq!(retained.disabled_tools, updated.disabled_tools);
        assert!(
            store
                .current()
                .await
                .unwrap()
                .disabled_tools
                .contains(&"grafana_query_prometheus".to_owned())
        );
        let invalid = PolicyUpdate {
            revision: retained.revision,
            disabled_tools: Some(vec!["unknown".into()]),
            ..legacy
        };
        assert_eq!(
            owner(reqwest::Method::PUT)
                .json(&invalid)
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
