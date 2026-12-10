//! Appium-owned, revisioned PostgreSQL profile registry and private admin interface.
//! The Control Panel is a client of this owner, never a runtime dependency.
use crate::{
    engine::HttpFactory,
    profiles::{Profile, Profiles},
    sessions::Sessions,
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use sqlx::{
    PgPool, SqlitePool,
    postgres::{PgConnectOptions, PgPoolOptions},
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::{
    collections::BTreeMap,
    env,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::Zeroizing;

pub const MANAGEMENT_PATH: &str = "/internal/appium/profiles";
pub const STATUS_PATH: &str = "/internal/appium/profiles/check";
pub const VERIFY_PATH: &str = "/internal/appium/profiles/verify";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub revision: i64,
    pub profiles: Vec<Profile>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub revision: i64,
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub verifications: Vec<Verification>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verification {
    pub id: String,
    pub proof: String,
}
#[derive(Debug)]
pub enum Failure {
    Invalid,
    Conflict,
    Busy,
    Storage,
    NotVerified,
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let (code, message) = match self {
            Self::Invalid => (StatusCode::UNPROCESSABLE_ENTITY, "invalid Appium profiles"),
            Self::Conflict => (
                StatusCode::CONFLICT,
                "Appium registry revision changed; reload",
            ),
            Self::Busy => (
                StatusCode::CONFLICT,
                "device has an active or uncertain reservation",
            ),
            Self::NotVerified => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "verify each changed Appium device before saving",
            ),
            Self::Storage => (
                StatusCode::SERVICE_UNAVAILABLE,
                "Appium registry unavailable",
            ),
        };
        (code, Json(serde_json::json!({"error": message}))).into_response()
    }
}

#[derive(Clone)]
enum Backend {
    Postgres(PgPool),
    Sqlite(SqlitePool),
}
#[derive(Clone)]
pub struct RegistryStore {
    backend: Backend,
}
impl RegistryStore {
    /// Existing immutable operator file is imported once. The owner database
    /// is authoritative from then on. SQLite is test-only; production requires PostgreSQL.
    pub async fn from_env(seed: &Profiles) -> Result<(Self, Snapshot), Failure> {
        let value = |key: &str, default: &str| env::var(key).unwrap_or_else(|_| default.into());
        let backend = match value("APPIUM_DATABASE_BACKEND", "postgresql").as_str() {
            "postgresql" => {
                let secret = Zeroizing::new(value("POSTGRES_PASSWORD", ""));
                if secret.is_empty() {
                    return Err(Failure::Storage);
                }
                let port = value("POSTGRES_PORT", "5432")
                    .parse::<u16>()
                    .map_err(|_| Failure::Storage)?;
                let options = PgConnectOptions::new_without_pgpass()
                    .host(&value("POSTGRES_HOST", "postgres"))
                    .port(port)
                    .username(&value("POSTGRES_USERNAME", "postgres"))
                    .password(&secret)
                    .database(&value("POSTGRES_DATABASE", "briareus"));
                let pool = PgPoolOptions::new()
                    .max_connections(3)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_with(options)
                    .await
                    .map_err(|_| Failure::Storage)?;
                Backend::Postgres(pool)
            }
            "sqlite" if value("DEPLOYMENT_ENVIRONMENT", "") == "test" => {
                let path = value("APPIUM_SQLITE_PATH", "");
                if path.is_empty()
                    || path == ":memory:"
                    || !std::path::Path::new(&path).is_absolute()
                {
                    return Err(Failure::Storage);
                }
                let pool = SqlitePoolOptions::new()
                    .max_connections(1)
                    .acquire_timeout(Duration::from_secs(5))
                    .connect_with(
                        SqliteConnectOptions::new()
                            .filename(path)
                            .create_if_missing(true),
                    )
                    .await
                    .map_err(|_| Failure::Storage)?;
                Backend::Sqlite(pool)
            }
            _ => return Err(Failure::Storage),
        };
        let store = Self { backend };
        store.prepare(seed).await?;
        let snapshot = store.current().await?;
        Ok((store, snapshot))
    }
    async fn prepare(&self, seed: &Profiles) -> Result<(), Failure> {
        let json = serde_json::to_string(&seed.items()).map_err(|_| Failure::Storage)?;
        match &self.backend {
            Backend::Postgres(pool) => {
                let mut tx = pool.begin().await.map_err(|_| Failure::Storage)?;
                sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736005)")
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| Failure::Storage)?;
                sqlx::raw_sql("CREATE SCHEMA IF NOT EXISTS appium_hand;
                    CREATE TABLE IF NOT EXISTS appium_hand.schema_version(version INTEGER PRIMARY KEY);
                    CREATE TABLE IF NOT EXISTS appium_hand.profile_registry(
                        id INTEGER PRIMARY KEY CHECK(id=1),
                        revision BIGINT NOT NULL CHECK(revision>0), profiles_json TEXT NOT NULL);
                    CREATE TABLE IF NOT EXISTS appium_hand.probe_reservations(device_key TEXT PRIMARY KEY);")
                    .execute(&mut *tx).await.map_err(|_| Failure::Storage)?;
                sqlx::query("INSERT INTO appium_hand.schema_version(version) VALUES(1) ON CONFLICT DO NOTHING")
                    .execute(&mut *tx).await.map_err(|_| Failure::Storage)?;
                let versions: Vec<i32> =
                    sqlx::query_scalar("SELECT version FROM appium_hand.schema_version")
                        .fetch_all(&mut *tx)
                        .await
                        .map_err(|_| Failure::Storage)?;
                if versions != [1] {
                    return Err(Failure::Storage);
                }
                sqlx::query(
                    "INSERT INTO appium_hand.profile_registry(id,revision,profiles_json)
                    VALUES(1,1,$1) ON CONFLICT DO NOTHING",
                )
                .bind(json)
                .execute(&mut *tx)
                .await
                .map_err(|_| Failure::Storage)?;
                tx.commit().await.map_err(|_| Failure::Storage)
            }
            Backend::Sqlite(pool) => {
                let mut tx = pool.begin().await.map_err(|_| Failure::Storage)?;
                sqlx::raw_sql(
                    "CREATE TABLE IF NOT EXISTS schema_version(version INTEGER PRIMARY KEY);
                    CREATE TABLE IF NOT EXISTS profile_registry(
                        id INTEGER PRIMARY KEY CHECK(id=1),
                        revision BIGINT NOT NULL CHECK(revision>0), profiles_json TEXT NOT NULL);
                    CREATE TABLE IF NOT EXISTS probe_reservations(device_key TEXT PRIMARY KEY);",
                )
                .execute(&mut *tx)
                .await
                .map_err(|_| Failure::Storage)?;
                sqlx::query("INSERT INTO schema_version(version) VALUES(1) ON CONFLICT DO NOTHING")
                    .execute(&mut *tx)
                    .await
                    .map_err(|_| Failure::Storage)?;
                let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM schema_version")
                    .fetch_all(&mut *tx)
                    .await
                    .map_err(|_| Failure::Storage)?;
                if versions != [1] {
                    return Err(Failure::Storage);
                }
                sqlx::query(
                    "INSERT INTO profile_registry(id,revision,profiles_json)
                    VALUES(1,1,?1) ON CONFLICT DO NOTHING",
                )
                .bind(json)
                .execute(&mut *tx)
                .await
                .map_err(|_| Failure::Storage)?;
                tx.commit().await.map_err(|_| Failure::Storage)
            }
        }
    }
    // Fail-closed durable fence: an uncertain WebDriver probe must never be
    // silently retried for the same host/UDID after a Hand restart.
    pub async fn probe_reserved(&self, profile: &Profile) -> Result<bool, Failure> {
        let key = device_key(profile)?;
        let count: i64 = match &self.backend {
            Backend::Postgres(pool) => sqlx::query_scalar(
                "SELECT COUNT(*) FROM appium_hand.probe_reservations WHERE device_key=$1",
            )
            .bind(&key)
            .fetch_one(pool)
            .await
            .map_err(|_| Failure::Storage)?,
            Backend::Sqlite(pool) => {
                sqlx::query_scalar("SELECT COUNT(*) FROM probe_reservations WHERE device_key=?1")
                    .bind(&key)
                    .fetch_one(pool)
                    .await
                    .map_err(|_| Failure::Storage)?
            }
        };
        Ok(count != 0)
    }
    pub async fn reserve_probe(&self, profile: &Profile) -> Result<(), Failure> {
        let key = device_key(profile)?;
        let changed = match &self.backend {
            Backend::Postgres(pool) => sqlx::query(
                "INSERT INTO appium_hand.probe_reservations(device_key) VALUES($1) ON CONFLICT DO NOTHING")
                .bind(&key).execute(pool).await.map_err(|_| Failure::Storage)?.rows_affected(),
            Backend::Sqlite(pool) => sqlx::query(
                "INSERT INTO probe_reservations(device_key) VALUES(?1) ON CONFLICT DO NOTHING")
                .bind(&key).execute(pool).await.map_err(|_| Failure::Storage)?.rows_affected(),
        };
        if changed != 1 {
            return Err(Failure::Busy);
        }
        Ok(())
    }
    pub async fn release_probe(&self, profile: &Profile) -> Result<(), Failure> {
        let key = device_key(profile)?;
        let deleted = match &self.backend {
            Backend::Postgres(pool) => {
                sqlx::query("DELETE FROM appium_hand.probe_reservations WHERE device_key=$1")
                    .bind(&key)
                    .execute(pool)
                    .await
                    .map_err(|_| Failure::Storage)?
                    .rows_affected()
            }
            Backend::Sqlite(pool) => {
                sqlx::query("DELETE FROM probe_reservations WHERE device_key=?1")
                    .bind(&key)
                    .execute(pool)
                    .await
                    .map_err(|_| Failure::Storage)?
                    .rows_affected()
            }
        };
        if deleted != 1 {
            return Err(Failure::Storage);
        }
        Ok(())
    }
    pub async fn current(&self) -> Result<Snapshot, Failure> {
        let (revision, json): (i64, String) = match &self.backend {
            Backend::Postgres(pool) => sqlx::query_as(
                "SELECT revision,profiles_json FROM appium_hand.profile_registry WHERE id=1",
            )
            .fetch_one(pool)
            .await
            .map_err(|_| Failure::Storage)?,
            Backend::Sqlite(pool) => {
                sqlx::query_as("SELECT revision,profiles_json FROM profile_registry WHERE id=1")
                    .fetch_one(pool)
                    .await
                    .map_err(|_| Failure::Storage)?
            }
        };
        if revision < 1 {
            return Err(Failure::Storage);
        }
        let profiles = Profiles::parse(&json).map_err(|_| Failure::Storage)?;
        Ok(Snapshot {
            revision,
            profiles: profiles.items(),
        })
    }
    pub async fn update(&self, revision: i64, profiles: &Profiles) -> Result<i64, Failure> {
        if revision < 1 {
            return Err(Failure::Invalid);
        }
        let json = serde_json::to_string(&profiles.items()).map_err(|_| Failure::Storage)?;
        let next: Option<i64> = match &self.backend {
            Backend::Postgres(pool) => sqlx::query_scalar(
                "UPDATE appium_hand.profile_registry SET revision=revision+1,profiles_json=$1
                 WHERE id=1 AND revision=$2 RETURNING revision",
            )
            .bind(&json)
            .bind(revision)
            .fetch_optional(pool)
            .await
            .map_err(|_| Failure::Storage)?,
            Backend::Sqlite(pool) => sqlx::query_scalar(
                "UPDATE profile_registry SET revision=revision+1,profiles_json=?1
                 WHERE id=1 AND revision=?2 RETURNING revision",
            )
            .bind(&json)
            .bind(revision)
            .fetch_optional(pool)
            .await
            .map_err(|_| Failure::Storage)?,
        };
        next.ok_or(Failure::Conflict)
    }
}

fn device_key(profile: &Profile) -> Result<String, Failure> {
    let url = reqwest::Url::parse(&profile.server_url).map_err(|_| Failure::Invalid)?;
    Ok(format!(
        "{}:{}:{}",
        url.host_str().ok_or(Failure::Invalid)?,
        url.port_or_known_default().ok_or(Failure::Invalid)?,
        profile.device_id
    ))
}

#[derive(Clone)]
struct CandidateProof {
    revision: i64,
    profile: Profile,
    expiry: Instant,
}

#[derive(Clone)]
pub struct Management {
    pub store: RegistryStore,
    pub sessions: Arc<Sessions<HttpFactory>>,
    proofs: Arc<Mutex<BTreeMap<String, CandidateProof>>>,
}
impl Management {
    pub fn new(store: RegistryStore, sessions: Arc<Sessions<HttpFactory>>) -> Self {
        Self {
            store,
            sessions,
            proofs: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    pub fn router(self, token: &str) -> Result<Router, Failure> {
        if token.len() < 32 || token.chars().any(char::is_control) {
            return Err(Failure::Storage);
        }
        let expected = Zeroizing::new(format!("Bearer {token}"));
        Ok(Router::new()
            .route(MANAGEMENT_PATH, get(read).put(update))
            .route(STATUS_PATH, get(check))
            .route(VERIFY_PATH, axum::routing::post(verify))
            .layer(DefaultBodyLimit::max(256 * 1024))
            .layer(middleware::from_fn_with_state(expected, authorize))
            .with_state(self))
    }
}
async fn authorize(
    State(expected): State<Zeroizing<String>>,
    req: Request,
    next: Next,
) -> Response {
    let mut values = req.headers().get_all(header::AUTHORIZATION).iter();
    let valid = values
        .next()
        .is_some_and(|h| h.as_bytes().ct_eq(expected.as_bytes()).into())
        && values.next().is_none();
    if valid {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}
async fn read(State(manager): State<Management>) -> Result<Json<Snapshot>, Failure> {
    manager.store.current().await.map(Json)
}
async fn update(
    State(manager): State<Management>,
    Json(update): Json<Update>,
) -> Result<Json<Snapshot>, Failure> {
    let serialized = serde_json::to_string(&update.profiles).map_err(|_| Failure::Invalid)?;
    let profiles = Profiles::parse(&serialized).map_err(|_| Failure::Invalid)?;
    let current = manager.store.current().await?;
    if current.revision != update.revision {
        return Err(Failure::Conflict);
    }
    {
        let verified = manager.proofs.lock().map_err(|_| Failure::Storage)?;
        let now = Instant::now();
        for profile in profiles.iter() {
            if current.profiles.iter().any(|old| old.same_target(profile)) {
                continue;
            }
            if !update.verifications.iter().any(|v| {
                v.id == profile.id
                    && verified.get(&v.proof).is_some_and(|proof| {
                        proof.revision == update.revision
                            && proof.profile.same_target(profile)
                            && proof.expiry > now
                    })
            }) {
                return Err(Failure::NotVerified);
            }
        }
    }
    let revision = manager
        .sessions
        .apply_profiles(update.revision, profiles, &manager.store)
        .await?;
    {
        let mut verified = manager.proofs.lock().map_err(|_| Failure::Storage)?;
        for v in update.verifications {
            verified.remove(&v.proof);
        }
    }
    manager.store.current().await.and_then(|snapshot| {
        if snapshot.revision == revision {
            Ok(Json(snapshot))
        } else {
            Err(Failure::Storage)
        }
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerifyCandidate {
    revision: i64,
    profile: Profile,
}
#[derive(Serialize)]
struct VerifyResult {
    ready: bool,
    proof: Option<String>,
}
async fn verify(
    State(manager): State<Management>,
    Json(input): Json<VerifyCandidate>,
) -> Result<Json<VerifyResult>, Failure> {
    let candidate =
        Profiles::parse(&serde_json::to_string(&[input.profile]).map_err(|_| Failure::Invalid)?)
            .map_err(|_| Failure::Invalid)?
            .items()
            .into_iter()
            .next()
            .ok_or(Failure::Invalid)?;
    let ready = manager
        .sessions
        .verify_candidate(input.revision, &candidate, &manager.store)
        .await?;
    if !ready {
        return Ok(Json(VerifyResult {
            ready: false,
            proof: None,
        }));
    }
    // A concurrent registry edit invalidates the probe's original revision.
    if manager.store.current().await?.revision != input.revision {
        return Err(Failure::Conflict);
    }
    let proof = Uuid::new_v4().simple().to_string();
    let mut verified = manager.proofs.lock().map_err(|_| Failure::Storage)?;
    verified.retain(|_, entry| entry.expiry > Instant::now());
    if verified.len() >= 128 {
        return Err(Failure::Busy);
    }
    verified.insert(
        proof.clone(),
        CandidateProof {
            revision: input.revision,
            profile: candidate,
            expiry: Instant::now() + Duration::from_secs(120),
        },
    );
    Ok(Json(VerifyResult {
        ready: true,
        proof: Some(proof),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusQuery {
    profile_id: String,
}

#[derive(Serialize)]
struct StatusView {
    profile_id: String,
    ready: bool,
}

/// Explicit, bounded readiness check for an already-approved profile.
/// Never probes a caller-supplied URL and never opens a WebDriver session.
async fn check(
    State(manager): State<Management>,
    Query(query): Query<StatusQuery>,
) -> Result<Json<StatusView>, Failure> {
    let snapshot = manager.store.current().await?;
    let profiles =
        Profiles::parse(&serde_json::to_string(&snapshot.profiles).map_err(|_| Failure::Storage)?)
            .map_err(|_| Failure::Storage)?;
    let profile = profiles
        .get(&query.profile_id)
        .map_err(|_| Failure::Invalid)?;
    let mut url = reqwest::Url::parse(&profile.server_url).map_err(|_| Failure::Storage)?;
    let status_path = match url.path() {
        "/wd/hub" | "/wd/hub/" => "/wd/hub/status",
        _ => "/status",
    };
    url.set_path(status_path);
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|_| Failure::Storage)?;
    let ready = if let Ok(response) = http.get(url).send().await {
        if response.status().is_success()
            && response
                .content_length()
                .is_none_or(|length| length <= 8192)
        {
            match response.bytes().await {
                Ok(bytes) if bytes.len() <= 8192 => {
                    serde_json::from_slice::<serde_json::Value>(&bytes)
                        .ok()
                        .is_some_and(|json| json["value"]["ready"] == true)
                }
                _ => false,
            }
        } else {
            false
        }
    } else {
        false
    };
    Ok(Json(StatusView {
        profile_id: profile.id.clone(),
        ready,
    }))
}
