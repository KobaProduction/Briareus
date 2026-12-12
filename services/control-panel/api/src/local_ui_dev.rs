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
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post},
};
use briareus_grafana_policy::{Policy, PolicyUpdate, Snapshot, UpdateError};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio::{net::TcpListener, sync::Mutex};
use tower::ServiceExt;

use crate::schema_fixture;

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
async fn private_audit(State(s): State<PrivateState>, headers: HeaderMap) -> Response {
    if !s.credentials.service_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({
        "version":1,"records":[],"total_calls":0,"limit":100,
        "scan_limited":false,"has_more":false,"next_before":null
    }))
    .into_response()
}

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
    let result = (|| -> Result<()> {
        serde_json::to_writer(&mut file, policy)?;
        file.flush()?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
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
    credentials: Arc<Credentials>,
    public_origin: String,
    signed_in: Arc<AtomicBool>,
}
async fn local_session(State(s): State<LocalState>) -> Response {
    if !s.signed_in.load(Ordering::Acquire) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({
        "authenticated":true,"subject":DEMO_SUBJECT,
        "display_name":"Local UI Developer","locale":"ru",
        "expires_at":chrono::Utc::now().timestamp()+3600,
        "csrf_token":s.credentials.csrf
    }))
    .into_response()
}
async fn local_login(State(s): State<LocalState>) -> Redirect {
    s.signed_in.store(true, Ordering::Release);
    Redirect::to("/admin/")
}
async fn local_logout(State(s): State<LocalState>, headers: HeaderMap) -> Response {
    if !s.credentials.csrf_authorized(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    s.signed_in.store(false, Ordering::Release);
    StatusCode::NO_CONTENT.into_response()
}
fn enforce_local_session(s: &LocalState, req: &mut Request) -> bool {
    if !s.signed_in.load(Ordering::Acquire)
        || req.headers().contains_key(header::AUTHORIZATION)
        || req.headers().contains_key(header::COOKIE)
    {
        return false;
    }
    let ws = req
        .headers()
        .get(header::UPGRADE)
        .is_some_and(|v| v == "websocket");
    if ws {
        let presented = req
            .headers()
            .get(header::SEC_WEBSOCKET_PROTOCOL)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !presented
            .split(',')
            .map(str::trim)
            .any(|value| value == format!("session.{}", s.credentials.csrf))
        {
            return false;
        }
        let accepted = format!("briareus.v1, bearer.{}", s.credentials.caller);
        let Ok(value) = HeaderValue::from_str(&accepted) else {
            return false;
        };
        req.headers_mut()
            .insert(header::SEC_WEBSOCKET_PROTOCOL, value);
    } else if !s.credentials.csrf_authorized(req.headers()) {
        return false;
    }
    true
}
async fn api_proxy(State(s): State<LocalState>, mut req: Request) -> Response {
    let original = req.uri().path().to_owned();
    if !original.starts_with("/api/") || !enforce_local_session(&s, &mut req) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Never contact arbitrary real providers from the synthetic local fixture.
    if original.starts_with("/api/accounts/") && original.ends_with("/verify")
        || original == "/api/accounts/verify-candidate"
    {
        return ApiError::unavailable().into_response();
    }
    let mut path = format!("/admin{original}");
    if let Some(q) = req.uri().query() {
        path.push('?');
        path.push_str(q);
    }
    let Ok(target) = path.parse::<Uri>() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    *req.uri_mut() = target;
    let Ok(auth) = HeaderValue::from_str(&format!("Bearer {}", s.credentials.caller)) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    req.headers_mut().insert(header::AUTHORIZATION, auth);
    let Ok(origin) = HeaderValue::from_str(&s.public_origin) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    req.headers_mut().insert(header::ORIGIN, origin);
    s.api
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

fn private_directory() -> Result<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .context("Cannot locate Briareus source root")?;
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
async fn make_admin(
    state: &Path,
    gateway: GatewayIdentity,
    token: &ServiceToken,
    owner_origin: &str,
) -> Result<AdminState> {
    let db = Database::connect(DatabaseSettings::Sqlite(PathBuf::from(":memory:"))).await?;
    db.migrate().await?;
    // Legacy compatibility tables are rebuilt only inside this disposable
    // in-memory test database; no production schema or historic data returns.
    schema_fixture::restore_compat_tables(&db).await;
    let cipher = local_cipher(state)?;
    let accounts = Accounts::new(db.clone(), cipher.clone());
    if accounts.list(None).await?.count == 0 {
        let demo: AccountPayload = serde_json::from_value(json!({
            "alias":"demo-grafana","provider":"grafana","auth_type":"grafana_service_token",
            "base_url":"https://grafana.example.test","credential":"local-demo-invalid-token"
        }))?;
        accounts.create(demo).await?;
    }
    let snapshots = Snapshots::new(db.clone());
    snapshots
        .ensure(WORKSPACE, "workspace_stats", json!({}), 300)
        .await?;
    snapshots
        .ensure(OVERVIEW, "reverse_overview", json!({}), 30)
        .await?;
    fs::create_dir_all(state.join("workspace"))?;
    let directory = Directory::fixture(Arc::new(Mutex::new(BTreeSet::from(["grafana".into()]))));
    let hands = Hands::fixture(directory.clone(), "http://127.0.0.1:9/mcp");
    let config = briareus_telemetry::TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-control-panel-ui-dev".into(),
        scope: "control-panel-api".into(),
        namespace: "briareus".into(),
        metric_interval: std::time::Duration::from_secs(30),
    };
    let admin = AdminState::new(
        InternalState {
            accounts,
            policies: Policies::new(db.clone(), cipher),
            skills: crate::skills::SkillsClient::at(token, "http://127.0.0.1:9")?,
            grafana_policy: GrafanaPolicyClient::at(token, owner_origin)?,
            token: token.clone(),
            events: Events::local(),
        },
        gateway,
        directory,
        hands,
        Files::new(state.join("workspace"), 1024 * 1024)?,
        snapshots,
        Telemetry::new(&config)?,
    );
    Ok(admin)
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
pub async fn run() -> Result<()> {
    let port = std::env::args()
        .nth(1)
        .map(|p| p.parse::<u16>())
        .transpose()?
        .unwrap_or(18080);
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let public_origin = format!("http://{}", listener.local_addr()?);
    let state = private_directory()?;
    let credentials = Arc::new(Credentials::new());
    let private = PrivateState {
        credentials: credentials.clone(),
        public_origin: public_origin.clone(),
    };
    let gateway_origin = start_identity_fixture(private).await?;
    let service_token = ServiceToken::new(&credentials.service)?;
    let gateway = GatewayIdentity::connect_at(&service_token, &gateway_origin).await?;
    let policy = PolicyState {
        credentials: credentials.clone(),
        value: Arc::new(Mutex::new(load_policy(&state.join("grafana-policy.json"))?)),
        path: state.join("grafana-policy.json"),
    };
    let owner = start_policy_fixture(policy).await?;
    let admin = make_admin(&state, gateway, &service_token, &owner).await?;
    let app = Router::new()
        .route("/api/identity/session", get(local_session))
        .route("/api/identity/login", get(local_login))
        .route("/api/identity/logout", post(local_logout))
        .route(
            "/health",
            get(|| async { Json(json!({"status":"ok","mode":"local-ui-dev"})) }),
        )
        .route("/api/{*path}", any(api_proxy))
        .with_state(LocalState {
            api: runtime::app(admin),
            credentials,
            public_origin: public_origin.clone(),
            signed_in: Arc::new(AtomicBool::new(true)),
        });
    println!("Local UI-only backend: {public_origin} (isolated SQLite; no OAuth)");
    println!("Set VITE_CONTROL_PANEL_DEV_BACKEND={public_origin} when running the UI Vite server.");
    println!(
        "Test data: {} (never use real provider credentials)",
        state.display()
    );
    axum::serve(listener, app)
        .await
        .context("Local UI backend exited")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn in_memory_credentials_are_distinct_and_well_formed() {
        let c = Credentials::new();
        assert_eq!(c.csrf.len(), 43);
        assert!(c.caller.starts_with("briareus-session."));
        assert_ne!(c.csrf, c.service);
    }
    #[tokio::test]
    async fn policy_revisions_are_checked_before_persisting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("policy.json");
        let p = Policy::core_read_only();
        persist_policy(&path, &p).unwrap();
        assert_eq!(load_policy(&path).unwrap().revision, 1);
        assert_eq!(load_policy(&path).unwrap().published_tools().len(), 31);
        let mut p = p;
        p.revision = 2;
        persist_policy(&path, &p).unwrap();
        assert_eq!(load_policy(&path).unwrap().revision, 2);
    }

    async fn request(
        app: &Router,
        csrf: Option<&str>,
        method: axum::http::Method,
        path: &str,
        body: Option<serde_json::Value>,
    ) -> Response {
        let mut builder = axum::http::Request::builder().method(method).uri(path);
        if let Some(token) = csrf {
            builder = builder.header("X-Briareus-CSRF", token);
        }
        if body.is_some() {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
        }
        let bytes = body.map_or_else(Vec::new, |value| serde_json::to_vec(&value).unwrap());
        app.clone()
            .oneshot(builder.body(axum::body::Body::from(bytes)).unwrap())
            .await
            .unwrap()
    }
    #[tokio::test]
    async fn real_local_api_requires_session_and_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let credentials = Arc::new(Credentials::new());
        let public_origin = "http://127.0.0.1:18080".to_owned();
        let private = PrivateState {
            credentials: credentials.clone(),
            public_origin: public_origin.clone(),
        };
        let identity_origin = start_identity_fixture(private).await.unwrap();
        let token = ServiceToken::new(&credentials.service).unwrap();
        let gateway = GatewayIdentity::connect_at(&token, &identity_origin)
            .await
            .unwrap();
        let policy_path = dir.path().join("grafana-policy.json");
        let policy_origin = start_policy_fixture(PolicyState {
            credentials: credentials.clone(),
            value: Arc::new(Mutex::new(Policy::core_read_only())),
            path: policy_path.clone(),
        })
        .await
        .unwrap();
        let admin = make_admin(dir.path(), gateway, &token, &policy_origin)
            .await
            .unwrap();
        let app = Router::new()
            .route("/api/identity/session", get(local_session))
            .route("/api/{*path}", any(api_proxy))
            .with_state(LocalState {
                api: runtime::app(admin),
                credentials: credentials.clone(),
                public_origin,
                signed_in: Arc::new(AtomicBool::new(true)),
            });
        let path = "/api/settings/grafana";
        let denied = request(&app, None, axum::http::Method::GET, path, None).await;
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        let invalid = request(&app, Some("invalid"), axum::http::Method::GET, path, None).await;
        assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
        let csrf = credentials.csrf.as_str();
        let initial = request(&app, Some(csrf), axum::http::Method::GET, path, None).await;
        assert_eq!(initial.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(initial.into_body(), 262144)
            .await
            .unwrap();
        let current: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(current["revision"], 1);
        assert_eq!(current["published_tools"].as_array().unwrap().len(), 31);
        let updated = serde_json::json!({
            "revision":1,"enabled_categories":current["enabled_categories"],
            "default_write_permission":"ask",
            "inline_approval_enabled":current["inline_approval_enabled"],
            "inline_approval_minutes":current["inline_approval_minutes"],
            "write_permissions":current["write_permissions"],
            "disabled_tools":current["disabled_tools"]
        });
        let saved = request(
            &app,
            Some(csrf),
            axum::http::Method::PUT,
            path,
            Some(updated.clone()),
        )
        .await;
        assert_eq!(saved.status(), StatusCode::OK);
        assert_eq!(load_policy(&policy_path).unwrap().revision, 2);
        assert_eq!(
            load_policy(&policy_path).unwrap().default_write_permission,
            briareus_grafana_policy::WritePermission::Ask
        );
        let stale = request(
            &app,
            Some(csrf),
            axum::http::Method::PUT,
            path,
            Some(updated),
        )
        .await;
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        assert_eq!(load_policy(&policy_path).unwrap().revision, 2);
    }
}
