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
    PgPool, Postgres, Sqlite, SqlitePool, Transaction,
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
impl Failure {
    fn response_status(&self) -> StatusCode {
        match self {
            Self::Invalid | Self::NotVerified => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Conflict | Self::Busy => StatusCode::CONFLICT,
            Self::Storage => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    fn response_message(&self) -> &'static str {
        match self {
            Self::Invalid => "invalid Appium profiles",
            Self::Conflict => "Appium registry revision changed; reload",
            Self::Busy => "device has an active or uncertain reservation",
            Self::NotVerified => "verify each changed Appium device before saving",
            Self::Storage => "Appium registry unavailable",
        }
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let status = self.response_status();
        let message = self.response_message();
        (status, Json(serde_json::json!({"error": message}))).into_response()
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
fn read_setting(key: &str, fallback: &str) -> String {
    env::var(key).unwrap_or_else(|_| fallback.into())
}

fn postgres_options(secret: &str, port: u16) -> PgConnectOptions {
    PgConnectOptions::new_without_pgpass()
        .host(&read_setting("POSTGRES_HOST", "postgres"))
        .port(port)
        .username(&read_setting("POSTGRES_USERNAME", "postgres"))
        .password(secret)
        .database(&read_setting("POSTGRES_DATABASE", "briareus"))
}

async fn postgres_pool() -> Result<PgPool, Failure> {
    let secret = Zeroizing::new(read_setting("POSTGRES_PASSWORD", ""));
    if secret.is_empty() {
        return Err(Failure::Storage);
    }
    let port = read_setting("POSTGRES_PORT", "5432")
        .parse::<u16>()
        .map_err(|_| Failure::Storage)?;
    let options = postgres_options(&secret, port);
    PgPoolOptions::new()
        .max_connections(3)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(options)
        .await
        .map_err(|_| Failure::Storage)
}

async fn sqlite_pool() -> Result<SqlitePool, Failure> {
    let path = read_setting("APPIUM_SQLITE_PATH", "");
    if path.is_empty() || path == ":memory:" || !std::path::Path::new(&path).is_absolute() {
        return Err(Failure::Storage);
    }
    SqlitePoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(5))
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await
        .map_err(|_| Failure::Storage)
}
async fn prepare_postgres(pool: &PgPool) -> Result<(), Failure> {
    let mut tx = pool.begin().await.map_err(|_| Failure::Storage)?;
    lock_postgres(&mut tx).await?;
    create_postgres_schema(&mut tx).await?;
    check_postgres_version(&mut tx).await?;
    initialize_postgres_registry(&mut tx).await?;
    tx.commit().await.map_err(|_| Failure::Storage)
}

async fn lock_postgres(tx: &mut Transaction<'_, Postgres>) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock(1831647271, 736005)")
        .execute(&mut **tx)
        .await
        .map(|_| ())
        .map_err(|_| Failure::Storage)
}

async fn create_postgres_schema(tx: &mut Transaction<'_, Postgres>) -> Result<(), Failure> {
    sqlx::raw_sql(
        "CREATE SCHEMA IF NOT EXISTS appium_hand;
        CREATE TABLE IF NOT EXISTS appium_hand.schema_version(version INTEGER PRIMARY KEY);
        CREATE TABLE IF NOT EXISTS appium_hand.profile_registry(
            id INTEGER PRIMARY KEY CHECK(id=1),
            revision BIGINT NOT NULL CHECK(revision>0), profiles_json TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS appium_hand.probe_reservations(device_key TEXT PRIMARY KEY);",
    )
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(|_| Failure::Storage)
}

async fn check_postgres_version(tx: &mut Transaction<'_, Postgres>) -> Result<(), Failure> {
    sqlx::query("INSERT INTO appium_hand.schema_version(version) VALUES(1) ON CONFLICT DO NOTHING")
        .execute(&mut **tx)
        .await
        .map_err(|_| Failure::Storage)?;
    let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM appium_hand.schema_version")
        .fetch_all(&mut **tx)
        .await
        .map_err(|_| Failure::Storage)?;
    if versions != [1] {
        return Err(Failure::Storage);
    }
    Ok(())
}

async fn initialize_postgres_registry(tx: &mut Transaction<'_, Postgres>) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO appium_hand.profile_registry(id,revision,profiles_json)
        VALUES(1,1,$1) ON CONFLICT DO NOTHING",
    )
    .bind("[]")
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(|_| Failure::Storage)
}

async fn prepare_sqlite(pool: &SqlitePool) -> Result<(), Failure> {
    let mut tx = pool.begin().await.map_err(|_| Failure::Storage)?;
    create_sqlite_schema(&mut tx).await?;
    check_sqlite_version(&mut tx).await?;
    initialize_sqlite_registry(&mut tx).await?;
    tx.commit().await.map_err(|_| Failure::Storage)
}

async fn create_sqlite_schema(tx: &mut Transaction<'_, Sqlite>) -> Result<(), Failure> {
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS schema_version(version INTEGER PRIMARY KEY);
        CREATE TABLE IF NOT EXISTS profile_registry(
            id INTEGER PRIMARY KEY CHECK(id=1),
            revision BIGINT NOT NULL CHECK(revision>0), profiles_json TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS probe_reservations(device_key TEXT PRIMARY KEY);",
    )
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(|_| Failure::Storage)
}

async fn check_sqlite_version(tx: &mut Transaction<'_, Sqlite>) -> Result<(), Failure> {
    sqlx::query("INSERT INTO schema_version(version) VALUES(1) ON CONFLICT DO NOTHING")
        .execute(&mut **tx)
        .await
        .map_err(|_| Failure::Storage)?;
    let versions: Vec<i32> = sqlx::query_scalar("SELECT version FROM schema_version")
        .fetch_all(&mut **tx)
        .await
        .map_err(|_| Failure::Storage)?;
    if versions != [1] {
        return Err(Failure::Storage);
    }
    Ok(())
}

async fn initialize_sqlite_registry(tx: &mut Transaction<'_, Sqlite>) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO profile_registry(id,revision,profiles_json)
        VALUES(1,1,?1) ON CONFLICT DO NOTHING",
    )
    .bind("[]")
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(|_| Failure::Storage)
}
async fn delete_postgres_probe(pool: &PgPool, key: &str) -> Result<u64, Failure> {
    sqlx::query("DELETE FROM appium_hand.probe_reservations WHERE device_key=$1")
        .bind(key)
        .execute(pool)
        .await
        .map(|result| result.rows_affected())
        .map_err(|_| Failure::Storage)
}

async fn delete_sqlite_probe(pool: &SqlitePool, key: &str) -> Result<u64, Failure> {
    sqlx::query("DELETE FROM probe_reservations WHERE device_key=?1")
        .bind(key)
        .execute(pool)
        .await
        .map(|result| result.rows_affected())
        .map_err(|_| Failure::Storage)
}

async fn read_postgres_registry(pool: &PgPool) -> Result<(i64, String), Failure> {
    sqlx::query_as("SELECT revision,profiles_json FROM appium_hand.profile_registry WHERE id=1")
        .fetch_one(pool)
        .await
        .map_err(|_| Failure::Storage)
}

async fn read_sqlite_registry(pool: &SqlitePool) -> Result<(i64, String), Failure> {
    sqlx::query_as("SELECT revision,profiles_json FROM profile_registry WHERE id=1")
        .fetch_one(pool)
        .await
        .map_err(|_| Failure::Storage)
}

async fn update_postgres_registry(
    pool: &PgPool,
    revision: i64,
    json: &str,
) -> Result<Option<i64>, Failure> {
    sqlx::query_scalar(
        "UPDATE appium_hand.profile_registry
        SET revision=revision+1,profiles_json=$1
        WHERE id=1 AND revision=$2 RETURNING revision",
    )
    .bind(json)
    .bind(revision)
    .fetch_optional(pool)
    .await
    .map_err(|_| Failure::Storage)
}

async fn update_sqlite_registry(
    pool: &SqlitePool,
    revision: i64,
    json: &str,
) -> Result<Option<i64>, Failure> {
    sqlx::query_scalar(
        "UPDATE profile_registry
        SET revision=revision+1,profiles_json=?1
        WHERE id=1 AND revision=?2 RETURNING revision",
    )
    .bind(json)
    .bind(revision)
    .fetch_optional(pool)
    .await
    .map_err(|_| Failure::Storage)
}
impl RegistryStore {
    pub fn guidance_pool(&self) -> Option<PgPool> {
        match &self.backend {
            Backend::Postgres(pool) => Some(pool.clone()),
            Backend::Sqlite(_) => None,
        }
    }
    /// Owner PostgreSQL starts empty until verified administration adds a device.
    /// SQLite remains test-only; no external file seeds the registry.
    pub async fn from_env() -> Result<(Self, Snapshot), Failure> {
        let backend = match read_setting("APPIUM_DATABASE_BACKEND", "postgresql").as_str() {
            "postgresql" => Backend::Postgres(postgres_pool().await?),
            "sqlite" if read_setting("DEPLOYMENT_ENVIRONMENT", "") == "test" => {
                Backend::Sqlite(sqlite_pool().await?)
            }
            _ => return Err(Failure::Storage),
        };
        let store = Self { backend };
        store.prepare().await?;
        let snapshot = store.current().await?;
        Ok((store, snapshot))
    }
    async fn prepare(&self) -> Result<(), Failure> {
        match &self.backend {
            Backend::Postgres(pool) => prepare_postgres(pool).await,
            Backend::Sqlite(pool) => prepare_sqlite(pool).await,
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
            Backend::Postgres(pool) => delete_postgres_probe(pool, &key).await?,
            Backend::Sqlite(pool) => delete_sqlite_probe(pool, &key).await?,
        };
        if deleted != 1 {
            return Err(Failure::Storage);
        }
        Ok(())
    }
    pub async fn current(&self) -> Result<Snapshot, Failure> {
        let (revision, json) = match &self.backend {
            Backend::Postgres(pool) => read_postgres_registry(pool).await?,
            Backend::Sqlite(pool) => read_sqlite_registry(pool).await?,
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
        let next = match &self.backend {
            Backend::Postgres(pool) => update_postgres_registry(pool, revision, &json).await?,
            Backend::Sqlite(pool) => update_sqlite_registry(pool, revision, &json).await?,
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
    let profiles = parse_update_profiles(&update)?;
    let current = manager.store.current().await?;
    if current.revision != update.revision {
        return Err(Failure::Conflict);
    }
    check_update_proofs(&manager, &current, &profiles, &update)?;
    let revision = manager
        .sessions
        .apply_profiles(update.revision, profiles, &manager.store)
        .await?;
    consume_proofs(&manager, update.verifications)?;
    confirmed_snapshot(&manager, revision).await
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
fn parse_update_profiles(update: &Update) -> Result<Profiles, Failure> {
    let json = serde_json::to_string(&update.profiles).map_err(|_| Failure::Invalid)?;
    Profiles::parse(&json).map_err(|_| Failure::Invalid)
}

fn submitted_proof_is_valid(
    profile: &Profile,
    input: &Update,
    verified: &BTreeMap<String, CandidateProof>,
    now: Instant,
) -> bool {
    input.verifications.iter().any(|v| {
        v.id == profile.id
            && verified.get(&v.proof).is_some_and(|proof| {
                proof.revision == input.revision
                    && proof.profile.same_target(profile)
                    && proof.expiry > now
            })
    })
}

fn check_update_proofs(
    manager: &Management,
    current: &Snapshot,
    profiles: &Profiles,
    update: &Update,
) -> Result<(), Failure> {
    let verified = manager.proofs.lock().map_err(|_| Failure::Storage)?;
    let now = Instant::now();
    for profile in profiles.iter() {
        if current.profiles.iter().any(|old| old.same_target(profile)) {
            continue;
        }
        if !submitted_proof_is_valid(profile, update, &verified, now) {
            return Err(Failure::NotVerified);
        }
    }
    Ok(())
}

fn consume_proofs(manager: &Management, proofs: Vec<Verification>) -> Result<(), Failure> {
    let mut verified = manager.proofs.lock().map_err(|_| Failure::Storage)?;
    for item in proofs {
        verified.remove(&item.proof);
    }
    Ok(())
}

async fn confirmed_snapshot(
    manager: &Management,
    revision: i64,
) -> Result<Json<Snapshot>, Failure> {
    let snapshot = manager.store.current().await?;
    if snapshot.revision != revision {
        return Err(Failure::Storage);
    }
    Ok(Json(snapshot))
}

fn parse_candidate(profile: Profile) -> Result<Profile, Failure> {
    let json = serde_json::to_string(&[profile]).map_err(|_| Failure::Invalid)?;
    Profiles::parse(&json)
        .map_err(|_| Failure::Invalid)?
        .items()
        .into_iter()
        .next()
        .ok_or(Failure::Invalid)
}

fn insert_candidate_proof(
    manager: &Management,
    revision: i64,
    candidate: Profile,
) -> Result<String, Failure> {
    let proof = Uuid::new_v4().simple().to_string();
    let mut verified = manager.proofs.lock().map_err(|_| Failure::Storage)?;
    verified.retain(|_, entry| entry.expiry > Instant::now());
    if verified.len() >= 128 {
        return Err(Failure::Busy);
    }
    verified.insert(
        proof.clone(),
        CandidateProof {
            revision,
            profile: candidate,
            expiry: Instant::now() + Duration::from_secs(120),
        },
    );
    Ok(proof)
}

async fn verify_candidate_and_issue_proof(
    manager: &Management,
    revision: i64,
    candidate: Profile,
) -> Result<Option<String>, Failure> {
    if !manager
        .sessions
        .verify_candidate(revision, &candidate, &manager.store)
        .await?
    {
        return Ok(None);
    }
    if manager.store.current().await?.revision != revision {
        return Err(Failure::Conflict);
    }
    Ok(Some(insert_candidate_proof(manager, revision, candidate)?))
}

async fn verify(
    State(manager): State<Management>,
    Json(input): Json<VerifyCandidate>,
) -> Result<Json<VerifyResult>, Failure> {
    let candidate = parse_candidate(input.profile)?;
    let proof = verify_candidate_and_issue_proof(&manager, input.revision, candidate).await?;
    Ok(Json(VerifyResult {
        ready: proof.is_some(),
        proof,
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

async fn approved_profile(manager: &Management, id: &str) -> Result<Profile, Failure> {
    let snapshot = manager.store.current().await?;
    let json = serde_json::to_string(&snapshot.profiles).map_err(|_| Failure::Storage)?;
    let profiles = Profiles::parse(&json).map_err(|_| Failure::Storage)?;
    profiles.get(id).cloned().map_err(|_| Failure::Invalid)
}

fn appium_status_url(endpoint: &str) -> Result<reqwest::Url, Failure> {
    let mut url = reqwest::Url::parse(endpoint).map_err(|_| Failure::Storage)?;
    let path = match url.path() {
        "/wd/hub" | "/wd/hub/" => "/wd/hub/status",
        _ => "/status",
    };
    url.set_path(path);
    Ok(url)
}

async fn read_appium_ready(response: reqwest::Response) -> bool {
    if !response.status().is_success() || response.content_length().is_some_and(|size| size > 8192)
    {
        return false;
    }
    match response.bytes().await {
        Ok(bytes) if bytes.len() <= 8192 => serde_json::from_slice::<serde_json::Value>(&bytes)
            .ok()
            .is_some_and(|json| json["value"]["ready"] == true),
        _ => false,
    }
}

async fn probe_appium_status(endpoint: &str) -> Result<bool, Failure> {
    let url = appium_status_url(endpoint)?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .map_err(|_| Failure::Storage)?;
    let response = http.get(url).send().await;
    Ok(match response {
        Ok(response) => read_appium_ready(response).await,
        Err(_) => false,
    })
}

/// Explicit, bounded readiness check for an already-approved profile.
/// Never probes a caller-supplied URL and never opens a WebDriver session.
async fn check(
    State(manager): State<Management>,
    Query(query): Query<StatusQuery>,
) -> Result<Json<StatusView>, Failure> {
    let profile = approved_profile(&manager, &query.profile_id).await?;
    let ready = probe_appium_status(&profile.server_url).await?;
    Ok(Json(StatusView {
        profile_id: profile.id,
        ready,
    }))
}
