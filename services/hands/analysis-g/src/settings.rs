//! Analyzer-G owns persisted vocabulary selection, never Control Panel.
//! Native worker/project state remains entirely under the Ghidra MCP Hand.
use std::{env, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;
use zeroize::Zeroizing;

use crate::{backend::Backend, vocabulary::VocabularyMode};

pub const MANAGEMENT_PATH: &str = "/internal/analysis-g/v1/vocabulary";
const READ: &str = "SELECT vocabulary FROM analysis_g.public_vocabulary WHERE id=1";

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Snapshot {
    pub vocabulary: VocabularyMode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub vocabulary: VocabularyMode,
}

#[derive(Debug)]
enum Failure {
    Unavailable,
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (code, message) = match self {
            Self::Unavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Analyzer-G settings unavailable",
            ),
        };
        (code, Json(serde_json::json!({"message":message}))).into_response()
    }
}

#[derive(Clone)]
pub enum Store {
    Postgres(PgPool),
    /// Explicit local fixture only; production never silently falls back here.
    Fixture(Arc<Mutex<Snapshot>>),
}

fn value(name: &str, fallback: &str) -> String {
    env::var(name).unwrap_or_else(|_| fallback.to_owned())
}

fn connection_options() -> anyhow::Result<PgConnectOptions> {
    let host = value("POSTGRES_HOST", "postgres");
    let database = value("POSTGRES_DATABASE", "briareus");
    let username = value("POSTGRES_USERNAME", "postgres");
    let password = Zeroizing::new(value("POSTGRES_PASSWORD", ""));
    let port: u16 = value("POSTGRES_PORT", "5432").parse()?;
    anyhow::ensure!(
        !password.is_empty() && port != 0,
        "Analyzer-G PostgreSQL credentials required"
    );
    Ok(PgConnectOptions::new_without_pgpass()
        .host(&host)
        .port(port)
        .username(&username)
        .password(&password)
        .database(&database)
        .options([("search_path", "analysis_g")]))
}

async fn prepare_postgres(pool: &PgPool, initial: VocabularyMode) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736592)")
        .execute(&mut *tx)
        .await?;
    let exists = schema_exists(&mut tx).await?;
    if exists {
        validate_existing(&mut tx).await?;
    } else {
        create_schema(&mut tx, initial).await?;
    }
    crate::guidance::prepare(&mut tx, pool).await?;
    if exists {
        migrate_existing(&mut tx).await?;
    }
    migrate_legacy_guidance(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn schema_exists(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> anyhow::Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT to_regnamespace('analysis_g') IS NOT NULL")
            .fetch_one(&mut **tx)
            .await?,
    )
}

const MIGRATE_LEGACY_GUIDANCE: &str = "DO $migration$ BEGIN
           IF to_regclass('analysis_g.guidance') IS NOT NULL THEN
             INSERT INTO analysis_g.agent_guidance(owner_key,target,entries)
             SELECT owner_key,CASE WHEN target='*' THEN '' ELSE target END,entries
             FROM analysis_g.guidance ORDER BY target='*'
             ON CONFLICT(owner_key,target) DO NOTHING;
           END IF;
           IF to_regclass('analysis_g.guidance_audit') IS NOT NULL THEN
             INSERT INTO analysis_g.agent_guidance_events(changed_at,owner_key,target,entry_count)
             SELECT changed_at,owner_key,CASE WHEN target='*' THEN '' ELSE target END,entry_count
             FROM analysis_g.guidance_audit ORDER BY event_id;
           END IF;
         END $migration$;
         DROP TABLE IF EXISTS analysis_g.guidance_audit;
         DROP TABLE IF EXISTS analysis_g.guidance;";
async fn migrate_legacy_guidance(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
) -> anyhow::Result<()> {
    // Copy before retiring the old tables in the same transaction. An existing
    // entry in the new store always wins, including an explicit empty list.
    sqlx::raw_sql(MIGRATE_LEGACY_GUIDANCE)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn create_schema(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    initial: VocabularyMode,
) -> anyhow::Result<()> {
    sqlx::raw_sql(
        "CREATE SCHEMA analysis_g;
        CREATE TABLE analysis_g.schema_version(version INTEGER PRIMARY KEY);
        INSERT INTO analysis_g.schema_version VALUES(2);
        CREATE TABLE analysis_g.public_vocabulary(
            id INTEGER PRIMARY KEY CHECK(id=1),
            vocabulary TEXT NOT NULL CHECK(vocabulary IN ('command','standard')));",
    )
    .execute(&mut **tx)
    .await?;
    sqlx::query("INSERT INTO analysis_g.public_vocabulary(id,vocabulary) VALUES(1,$1)")
        .bind(initial.as_str())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn validate_existing(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> anyhow::Result<()> {
    let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM analysis_g.schema_version")
        .fetch_all(&mut **tx)
        .await?;
    anyhow::ensure!(
        versions == [1] || versions == [2],
        "unsupported Analyzer-G schema version"
    );
    let value: String = sqlx::query_scalar(READ).fetch_one(&mut **tx).await?;
    let _ = decode(&value)?;
    Ok(())
}

async fn migrate_existing(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> anyhow::Result<()> {
    let version: i32 = sqlx::query_scalar("SELECT version FROM analysis_g.schema_version")
        .fetch_one(&mut **tx)
        .await?;
    if version == 1 {
        sqlx::raw_sql(
            "ALTER TABLE analysis_g.public_vocabulary DROP COLUMN IF EXISTS revision;
             UPDATE analysis_g.schema_version SET version=2 WHERE version=1;",
        )
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

fn decode(raw: &str) -> anyhow::Result<Snapshot> {
    let vocabulary = VocabularyMode::from_setting(raw).map_err(|error| anyhow::anyhow!(error))?;
    Ok(Snapshot { vocabulary })
}

impl Store {
    pub async fn from_env(environment: &str, initial: VocabularyMode) -> anyhow::Result<Self> {
        let default = if environment.is_empty() {
            "fixture"
        } else {
            "postgresql"
        };
        match value("ANALYZER_G_SETTINGS_BACKEND", default).as_str() {
            "postgresql" => Self::open_postgres(initial).await,
            "fixture" if environment.is_empty() => {
                Ok(Self::Fixture(Arc::new(Mutex::new(Snapshot {
                    vocabulary: initial,
                }))))
            }
            _ => anyhow::bail!("invalid Analyzer-G settings backend"),
        }
    }

    async fn open_postgres(initial: VocabularyMode) -> anyhow::Result<Self> {
        let pool = PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(connection_options()?)
            .await?;
        prepare_postgres(&pool, initial).await?;
        Ok(Self::Postgres(pool))
    }

    pub async fn initial_mode(&self) -> anyhow::Result<VocabularyMode> {
        self.read()
            .await
            .map(|snapshot| snapshot.vocabulary)
            .map_err(|_| anyhow::anyhow!("Analyzer-G vocabulary state unavailable"))
    }

    async fn read(&self) -> Result<Snapshot, Failure> {
        match self {
            Self::Postgres(pool) => {
                let mode: String = sqlx::query_scalar(READ)
                    .fetch_one(pool)
                    .await
                    .map_err(|_| Failure::Unavailable)?;
                decode(&mode).map_err(|_| Failure::Unavailable)
            }
            Self::Fixture(snapshot) => Ok(*snapshot.lock().await),
        }
    }

    async fn update(&self, request: Update) -> Result<Snapshot, Failure> {
        match self {
            Self::Postgres(pool) => update_postgres(pool, request).await,
            Self::Fixture(snapshot) => update_fixture(snapshot, request).await,
        }
    }

    pub fn private_router(&self, backend: Backend, token: &str) -> anyhow::Result<Router> {
        anyhow::ensure!(
            !token.is_empty(),
            "private Analyzer-G settings token required"
        );
        let expected = Zeroizing::new(format!("Bearer {token}"));
        let app = Management {
            store: self.clone(),
            backend,
            update_guard: Arc::new(Mutex::new(())),
        };
        Ok(Router::new()
            .route(MANAGEMENT_PATH, get(read).put(update))
            .layer(DefaultBodyLimit::max(4096))
            .layer(middleware::from_fn_with_state(expected, authorize))
            .with_state(app))
    }
}

async fn update_fixture(
    snapshot: &Arc<Mutex<Snapshot>>,
    request: Update,
) -> Result<Snapshot, Failure> {
    let mut current = snapshot.lock().await;
    current.vocabulary = request.vocabulary;
    Ok(*current)
}

async fn update_postgres(pool: &PgPool, request: Update) -> Result<Snapshot, Failure> {
    let updated: Option<String> = sqlx::query_scalar(
        "UPDATE analysis_g.public_vocabulary SET vocabulary=$1
         WHERE id=1 RETURNING vocabulary",
    )
    .bind(request.vocabulary.as_str())
    .fetch_optional(pool)
    .await
    .map_err(|_| Failure::Unavailable)?;
    decode(&updated.ok_or(Failure::Unavailable)?).map_err(|_| Failure::Unavailable)
}

#[derive(Clone)]
struct Management {
    store: Store,
    backend: Backend,
    update_guard: Arc<Mutex<()>>,
}

fn allows_bearer(headers: &axum::http::HeaderMap, expected: &str) -> bool {
    let mut received = headers.get_all(axum::http::header::AUTHORIZATION).iter();
    received
        .next()
        .is_some_and(|header| header.as_bytes().ct_eq(expected.as_bytes()).into())
        && received.next().is_none()
}

pub(crate) async fn authorize(
    State(expected): State<Zeroizing<String>>,
    request: Request,
    next: Next,
) -> Response {
    if allows_bearer(request.headers(), expected.as_str()) {
        next.run(request).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

async fn read(State(app): State<Management>) -> Result<Json<Snapshot>, Failure> {
    Ok(Json(app.store.read().await?))
}

async fn update(
    State(app): State<Management>,
    Json(request): Json<Update>,
) -> Result<Json<Snapshot>, Failure> {
    let _exclusive = app.update_guard.lock().await;
    // Validate the entire target public catalog before committing the owner setting.
    let projected = app
        .backend
        .prepare_mode(request.vocabulary)
        .await
        .map_err(|_| Failure::Unavailable)?;
    let saved = app.store.update(request).await?;
    app.backend.activate_mode(projected).await;
    Ok(Json(saved))
}

#[cfg(all(test, target_os = "linux"))]
mod disposable_postgres;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_admission_rejects_duplicate_values() {
        use axum::http::{HeaderMap, HeaderValue, header::AUTHORIZATION};
        let expected = "Bearer fixture";
        let mut headers = HeaderMap::new();
        assert!(!allows_bearer(&headers, expected));
        headers.append(AUTHORIZATION, HeaderValue::from_static(expected));
        assert!(allows_bearer(&headers, expected));
        headers.append(AUTHORIZATION, HeaderValue::from_static(expected));
        assert!(!allows_bearer(&headers, expected));
        headers.remove(AUTHORIZATION);
        headers.append(AUTHORIZATION, HeaderValue::from_static(expected));
        headers.append(AUTHORIZATION, HeaderValue::from_static("Bearer other"));
        assert!(!allows_bearer(&headers, expected));
    }

    fn fixture() -> Store {
        Store::Fixture(Arc::new(Mutex::new(Snapshot {
            vocabulary: VocabularyMode::Command,
        })))
    }

    async fn fixture_update(
        store: &Store,
        vocabulary: VocabularyMode,
    ) -> Result<Snapshot, Failure> {
        store.update(Update { vocabulary }).await
    }

    #[tokio::test]
    async fn latest_vocabulary_write_wins_without_revision() {
        let store = fixture();
        let previous = store.read().await.unwrap();
        assert_eq!(previous.vocabulary, VocabularyMode::Command);
        fixture_update(&store, VocabularyMode::Standard)
            .await
            .unwrap();
        assert_eq!(
            store.read().await.unwrap().vocabulary,
            VocabularyMode::Standard
        );
        fixture_update(&store, VocabularyMode::Command)
            .await
            .unwrap();
        assert_eq!(
            store.read().await.unwrap().vocabulary,
            VocabularyMode::Command
        );
    }

    #[tokio::test]
    async fn vocabulary_switch_back_never_changes_owner_job_or_project_data() {
        let store = fixture();
        fixture_update(&store, VocabularyMode::Standard)
            .await
            .unwrap();
        fixture_update(&store, VocabularyMode::Command)
            .await
            .unwrap();
        let value = serde_json::to_value(store.read().await.unwrap()).unwrap();
        assert_eq!(value, serde_json::json!({"vocabulary":"command"}));
    }

    struct SnapshotFile(std::path::PathBuf);

    impl SnapshotFile {
        fn write(snapshot: Snapshot) -> Self {
            let ticks = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = env::temp_dir().join(format!(
                "briareus-analyzer-g-vocabulary-fixture-{}-{ticks}.json",
                std::process::id(),
            ));
            let file = std::fs::File::create_new(&path).unwrap();
            let artifact = Self(path);
            serde_json::to_writer(file, &snapshot).unwrap();
            artifact
        }

        fn restore(&self) -> Store {
            let file = std::fs::File::open(&self.0).unwrap();
            let saved: Snapshot = serde_json::from_reader(file).unwrap();
            let row = decode(saved.vocabulary.as_str()).unwrap();
            Store::Fixture(Arc::new(Mutex::new(row)))
        }
    }

    impl Drop for SnapshotFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[tokio::test]
    async fn restored_fixture_starts_with_saved_mode_and_accepts_new_write() {
        let before = fixture();
        let saved = fixture_update(&before, VocabularyMode::Standard)
            .await
            .unwrap();
        let artifact = SnapshotFile::write(saved);
        drop(before);
        let restored = artifact.restore();
        let active = restored.initial_mode().await.unwrap();
        assert_eq!(active, VocabularyMode::Standard);
        fixture_update(&restored, VocabularyMode::Command)
            .await
            .unwrap();
        assert_eq!(
            restored.initial_mode().await.unwrap(),
            VocabularyMode::Command
        );
        assert_restored_metadata_catalog(active);
    }

    fn assert_restored_metadata_catalog(active: VocabularyMode) {
        use crate::catalog::{Catalog, tests::native_tool};
        use serde_json::json;

        let project = native_tool("list_projects", "projects", json!({}), json!([]));
        let unknown = native_tool("unlisted_fixture_metadata", "utility", json!({}), json!([]));
        let tools = vec![project, unknown];
        let fresh = Catalog::with_mode(tools.clone(), active).unwrap();
        let default = Catalog::with_mode(tools, VocabularyMode::Command).unwrap();
        let actual = fresh.get("diagnostics").unwrap();
        let expected = default.get("diagnostics").unwrap();
        assert_eq!(actual.tool.input_schema, expected.tool.input_schema);
        assert_ne!(actual.tool.description, expected.tool.description);
        assert_eq!(fresh.tools().len(), default.tools().len());
        assert!(actual.native_name.is_empty());
        assert!(fresh.get("unlisted_fixture_metadata").is_none());
    }

    #[test]
    fn vocabulary_settings_reject_malformed_wire_values_and_invalid_saved_rows() {
        use serde_json::{from_value, json};
        for value in [json!({"vocabulary":false}), json!({"vocabulary":"unknown"})] {
            assert!(from_value::<Update>(value).is_err());
        }
        assert!(from_value::<Update>(json!({"vocabulary":"standard"})).is_ok());
        assert!(decode("unknown").is_err());
        assert!(from_value::<Snapshot>(json!({"vocabulary":false})).is_err());
    }
}
