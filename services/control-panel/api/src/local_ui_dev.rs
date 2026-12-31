//! An explicitly feature-gated, loopback-only Control Panel UI integration rig.
//! The real API router and SQLite are used; identity and owner services are
//! local synthetic fixtures. This binary must never run with production data.
use crate::{
    accounts::{AccountPayload, Accounts},
    admin::{AdminState, ApiError},
    crypto::CredentialCipher,
    database::{Database, DatabaseSettings},
    dependencies::{Directory, Hands},
    events::Events,
    files::Files,
    frontend_telemetry::Telemetry,
    grafana_policy::GrafanaPolicyClient,
    identity::{GatewayIdentity, ServiceToken},
    internal::InternalState,
    policies::Policies,
    runtime,
    snapshots::{OVERVIEW, Snapshots, WORKSPACE},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use briareus_grafana_policy::{Policy, PolicyUpdate, Snapshot, UpdateError};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{net::TcpListener, sync::Mutex};
use tower::ServiceExt;

use crate::schema_fixture;
#[path = "local_guidance_fixture.rs"]
mod guidance_fixture;
#[path = "local_guidance_pg.rs"]
mod guidance_pg;

const DEMO_NODE: &str = "briareus-local-ui";
const DEMO_SUBJECT: &str = "local-ui-fixture-user";

#[derive(Clone)]
struct Credentials {
    service: String,
    caller: String,
    csrf: String,
}
impl Credentials {
    fn new() -> Self {
        Self {
            service: fernet::Fernet::generate_key()
                .trim_end_matches('=')
                .to_owned(),
            caller: format!("briareus-session.{}", uuid::Uuid::new_v4().simple()),
            csrf: fernet::Fernet::generate_key()
                .trim_end_matches('=')
                .to_owned(),
        }
    }
    fn service_authorized(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            == Some(format!("Bearer {}", self.service).as_str())
    }
    fn csrf_authorized(&self, headers: &HeaderMap) -> bool {
        headers.get("x-briareus-csrf").and_then(|v| v.to_str().ok()) == Some(self.csrf.as_str())
    }
}

#[derive(Clone)]
struct PrivateState {
    credentials: Arc<Credentials>,
    public_origin: String,
    audit: Arc<DemoAudit>,
}

#[derive(Default)]
struct DemoAudit {
    complete_latest: AtomicBool,
    unavailable: AtomicBool,
}
async fn private_metadata(State(s): State<PrivateState>, headers: HeaderMap) -> Response {
    if !s.credentials.service_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"version":1,"node_id":DEMO_NODE,"public_origin":s.public_origin})).into_response()
}
#[derive(Deserialize)]
struct VerifyBody {
    token: String,
}
async fn private_verify(
    State(s): State<PrivateState>,
    headers: HeaderMap,
    Json(input): Json<VerifyBody>,
) -> Response {
    if !s.credentials.service_authorized(&headers) || input.token != s.credentials.caller {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({
        "version":1,"node_id":DEMO_NODE,"subject":DEMO_SUBJECT,
        "username":"local-admin","display_name":"Local UI Developer",
        "roles":[DEMO_NODE],"expires_at":chrono::Utc::now().timestamp()+3600,
        "client_id":"local-ui-dev","scopes":["openid"]
    }))
    .into_response()
}
mod audit;
use audit::*;

#[derive(Clone)]
struct PolicyState {
    credentials: Arc<Credentials>,
    value: Arc<Mutex<Policy>>,
    path: PathBuf,
}
async fn policy_get(State(s): State<PolicyState>, headers: HeaderMap) -> Response {
    if !s.credentials.service_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(Snapshot::from_policy(s.value.lock().await.clone())).into_response()
}
async fn policy_put(
    State(s): State<PolicyState>,
    headers: HeaderMap,
    Json(update): Json<PolicyUpdate>,
) -> Response {
    if !s.credentials.service_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut current = s.value.lock().await;
    let next = match update.apply(&current) {
        Ok(v) => v,
        Err(UpdateError::Conflict) => return StatusCode::CONFLICT.into_response(),
        Err(UpdateError::Invalid) => return StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    };
    if persist_policy(&s.path, &next).is_err() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    *current = next.clone();
    Json(Snapshot::from_policy(next)).into_response()
}
fn commit_policy_file(
    file: &mut std::fs::File,
    temporary: &Path,
    path: &Path,
    policy: &Policy,
) -> Result<()> {
    serde_json::to_writer(&mut *file, policy)?;
    file.flush()?;
    file.sync_all()?;
    fs::rename(temporary, path)?;
    Ok(())
}

fn persist_policy(path: &Path, policy: &Policy) -> Result<()> {
    let temporary = path.with_extension("tmp");
    ensure!(
        !temporary.exists(),
        "A previous local policy write needs recovery"
    );
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = commit_policy_file(&mut file, &temporary, path, policy);
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn load_policy(path: &Path) -> Result<Policy> {
    if !path.exists() {
        return Ok(Policy::core_read_only());
    }
    ensure!(
        !fs::symlink_metadata(path)?.file_type().is_symlink(),
        "Unsafe local policy file"
    );
    let p: Policy = serde_json::from_slice(&fs::read(path)?)?;
    p.normalized().map_err(anyhow::Error::msg)
}

#[derive(Clone)]
struct LocalState {
    api: Router,
    audit: Arc<DemoAudit>,
    credentials: Arc<Credentials>,
    public_origin: String,
    signed_in: Arc<AtomicBool>,
    guidance: Arc<Mutex<guidance_fixture::FixtureGuidance>>,
    guidance_pg: Option<Arc<guidance_pg::PgGuidance>>,
}
mod proxy;
use proxy::*;

fn private_directory() -> Result<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .context("Cannot locate Briareus source root")?;
    // A Windows checkout mounted in WSL cannot guarantee Unix key permissions.
    let local_root = std::env::var_os("BRIAREUS_LOCAL_UI_STATE_ROOT").map(PathBuf::from);
    let root = local_root.as_deref().unwrap_or(root);
    ensure!(
        root.is_absolute() && root.canonicalize()? == root,
        "Unsafe state root"
    );
    prepare_ui_state(root)
}

fn prepare_ui_state(root: &Path) -> Result<PathBuf> {
    let local = root.join(".local/ui-dev");
    let mut parent = root.to_path_buf();
    for component in [".local", "ui-dev"] {
        parent.push(component);
        if let Ok(meta) = fs::symlink_metadata(&parent) {
            ensure!(
                !meta.file_type().is_symlink(),
                "Unsafe local development state"
            );
        }
    }
    fs::create_dir_all(&local)?;
    fs::set_permissions(&local, fs::Permissions::from_mode(0o700))?;
    Ok(local)
}
fn local_cipher(state: &Path) -> Result<CredentialCipher> {
    let path = state.join("encryption.key");
    if !path.exists() {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(fernet::Fernet::generate_key().as_bytes())?;
        file.sync_all()?;
    }
    let meta = fs::symlink_metadata(&path)?;
    ensure!(
        meta.is_file() && !meta.file_type().is_symlink() && meta.permissions().mode() & 0o077 == 0,
        "Local encryption key must be private"
    );
    CredentialCipher::new(&fs::read_to_string(path)?).context("Invalid local encryption key")
}
fn demo_workspace_stats() -> Value {
    json!({
        "root":"/workspace/demo","free_bytes":8_589_934_592_u64,
        "used_bytes":1_073_741_824_u64,"total_bytes":9_663_676_416_u64,
        "free_display":"8 GiB","used_display":"1 GiB","total_display":"9 GiB",
        "files":128,"size_bytes":1_073_741_824_u64,"size_display":"1 GiB"
    })
}
async fn fixture_snapshots(db: &Database) -> Result<Snapshots> {
    let snapshots = Snapshots::new(db.clone());
    snapshots
        .ensure(WORKSPACE, "workspace_stats", json!({}), 300)
        .await?;
    snapshots
        .ensure(OVERVIEW, "reverse_overview", json!({}), 30)
        .await?;
    snapshots.success(WORKSPACE, demo_workspace_stats()).await?;
    Ok(snapshots)
}

async fn seed_demo_account(accounts: &Accounts) -> Result<()> {
    if accounts.list(None).await?.count == 0 {
        let demo: AccountPayload = serde_json::from_value(json!({
            "alias":"demo-grafana","provider":"grafana","auth_type":"grafana_service_token",
            "base_url":"https://grafana.example.test","credential":"local-demo-invalid-token"
        }))?;
        accounts.create(demo).await?;
    }
    Ok(())
}

async fn fixture_database(state: &Path) -> Result<(Accounts, Policies, Snapshots)> {
    let db = Database::connect(DatabaseSettings::Sqlite(PathBuf::from(":memory:"))).await?;
    db.migrate().await?;
    // Only the disposable SQLite fixture restores legacy compatibility tables.
    schema_fixture::restore_compat_tables(&db).await;
    let cipher = local_cipher(state)?;
    let accounts = Accounts::new(db.clone(), cipher.clone());
    seed_demo_account(&accounts).await?;
    let policies = Policies::new(db.clone(), cipher);
    let snapshots = fixture_snapshots(&db).await?;
    Ok((accounts, policies, snapshots))
}

fn fixture_telemetry() -> Result<Telemetry> {
    Telemetry::new(&briareus_telemetry::TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-control-panel-ui-dev".into(),
        scope: "control-panel-api".into(),
        namespace: "briareus".into(),
        metric_interval: std::time::Duration::from_secs(30),
    })
}

fn fixture_internal_state(
    accounts: Accounts,
    policies: Policies,
    token: &ServiceToken,
    owner_origin: &str,
) -> Result<InternalState> {
    Ok(InternalState {
        accounts,
        policies,
        skills: crate::skills::SkillsClient::at(token, "http://127.0.0.1:9")?,
        grafana_policy: GrafanaPolicyClient::at(token, owner_origin)?,
        token: token.clone(),
        events: Events::local(),
    })
}

fn fixture_dependencies(
    state: &Path,
    gateway: GatewayIdentity,
    snapshots: Snapshots,
) -> Result<crate::admin::AdminDependencies> {
    fs::create_dir_all(state.join("workspace"))?;
    let active = Arc::new(Mutex::new(BTreeSet::from(["grafana".into()])));
    let directory = Directory::fixture(active.clone());
    let mut hands = Hands::fixture(directory.clone(), "http://127.0.0.1:9/mcp");
    if let Some(port) = std::env::var_os("BRIAREUS_LOCAL_GHIDRA_PORT") {
        let port = port.to_string_lossy().parse::<std::num::NonZeroU16>()?;
        let token = std::env::var("BRIAREUS_LOCAL_GHIDRA_SERVICE_TOKEN")?;
        hands.use_local_ghidra(port, &token)?;
        active.try_lock()?.insert("ghidra".into());
    }
    Ok(crate::admin::AdminDependencies {
        identity: gateway,
        directory,
        hands,
        files: Files::new(state.join("workspace"), 1024 * 1024)?,
        snapshots,
        telemetry: fixture_telemetry()?,
    })
}

async fn make_admin(
    state: &Path,
    gateway: GatewayIdentity,
    token: &ServiceToken,
    owner_origin: &str,
) -> Result<AdminState> {
    let (accounts, policies, snapshots) = fixture_database(state).await?;
    let core = fixture_internal_state(accounts, policies, token, owner_origin)?;
    let deps = fixture_dependencies(state, gateway, snapshots)?;
    Ok(AdminState::new(core, deps))
}

async fn local_listener() -> Result<TcpListener> {
    Ok(TcpListener::bind("127.0.0.1:0").await?)
}
async fn start_identity_fixture(state: PrivateState) -> Result<String> {
    let listener = local_listener().await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .route("/internal/identity/v1/metadata", get(private_metadata))
        .route("/internal/identity/v1/verify", post(private_verify))
        .route("/internal/audit/v1/recent", get(private_audit))
        .route("/internal/audit/v1/search", get(private_search))
        .route("/internal/audit/v1/detail", post(private_audit_detail))
        .route("/internal/audit/v1/actors", post(private_audit_actors))
        .with_state(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(url)
}
async fn start_policy_fixture(state: PolicyState) -> Result<String> {
    let listener = local_listener().await?;
    let url = format!("http://{}", listener.local_addr()?);
    let app = Router::new()
        .route(
            briareus_grafana_policy::MANAGEMENT_PATH,
            get(policy_get).put(policy_put),
        )
        .with_state(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(url)
}
fn local_port() -> Result<u16> {
    Ok(std::env::args()
        .nth(1)
        .map(|port| port.parse::<u16>())
        .transpose()?
        .unwrap_or(18080))
}

async fn local_admin(
    state: &Path,
    credentials: &Arc<Credentials>,
    audit: Arc<DemoAudit>,
    public_origin: &str,
) -> Result<AdminState> {
    let identity_origin = start_identity_fixture(PrivateState {
        credentials: credentials.clone(),
        audit,
        public_origin: public_origin.to_owned(),
    })
    .await?;
    let token = ServiceToken::new(&credentials.service)?;
    let gateway = GatewayIdentity::connect_at(&token, &identity_origin).await?;
    let policy_path = state.join("grafana-policy.json");
    let policy_origin = start_policy_fixture(PolicyState {
        credentials: credentials.clone(),
        value: Arc::new(Mutex::new(load_policy(&policy_path)?)),
        path: policy_path,
    })
    .await?;
    make_admin(state, gateway, &token, &policy_origin).await
}

async fn local_state(
    admin: AdminState,
    credentials: Arc<Credentials>,
    audit: Arc<DemoAudit>,
    origin: String,
) -> Result<LocalState> {
    Ok(LocalState {
        api: runtime::app(admin),
        audit,
        credentials,
        public_origin: origin,
        signed_in: Arc::new(AtomicBool::new(true)),
        guidance: Arc::new(Mutex::new(guidance_fixture::FixtureGuidance::default())),
        guidance_pg: guidance_pg::connect().await?,
    })
}

async fn local_api_routes(
    admin: AdminState,
    credentials: Arc<Credentials>,
    audit: Arc<DemoAudit>,
    origin: String,
) -> Result<Router> {
    let state = local_state(admin, credentials, audit, origin).await?;
    Ok(Router::new()
        .route("/api/identity/session", get(local_session))
        .route("/api/identity/login", get(local_login))
        .route("/api/identity/logout", post(local_logout))
        .route("/api/local-ui/diagnostics", post(diagnostic_action))
        .route(
            "/health",
            get(|| async { Json(json!({"status":"ok","mode":"local-ui-dev"})) }),
        )
        // Keep the inner router's Path extractors free of outer captures.
        .fallback(api_proxy)
        .with_state(state))
}

fn report_local_api(origin: &str, state: &Path) {
    println!("Local UI-only backend: {origin} (isolated SQLite; no OAuth)");
    println!("Set VITE_CONTROL_PANEL_DEV_BACKEND={origin} when running the UI Vite server.");
    println!(
        "Test data: {} (never use real provider credentials)",
        state.display()
    );
}

pub async fn run() -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", local_port()?)).await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let state = private_directory()?;
    let credentials = Arc::new(Credentials::new());
    let audit = Arc::new(DemoAudit::default());
    let admin = local_admin(&state, &credentials, audit.clone(), &origin).await?;
    admin.core.events.start_local_statistics()?;
    crate::runtime_reconciliation::spawn_local_ui_diagnostics(admin.clone());
    let routes = local_api_routes(admin, credentials, audit, origin.clone()).await?;
    report_local_api(&origin, &state);
    axum::serve(listener, routes)
        .await
        .context("Local UI backend exited")
}

#[cfg(test)]
mod tests;
