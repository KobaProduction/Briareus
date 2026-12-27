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
    routing::{any, get, post},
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
// Synthetic Gateway audit is provided only by the loopback local-ui-dev binary.
// The full App.vue consumes it through the real Panel API and realtime bridge.
static DEMO_AUDIT_EPOCH: OnceLock<i64> = OnceLock::new();
fn demo_outcome(index: u64, processing: bool) -> Value {
    if processing {
        Value::Null
    } else if index == 125 {
        json!("interrupted")
    } else if index.is_multiple_of(7) {
        json!("tool_error")
    } else {
        json!("succeeded")
    }
}
fn demo_call(audit: &DemoAudit, index: u64, epoch: i64) -> Value {
    let failed = index.is_multiple_of(7);
    let processing = index == 131 && !audit.complete_latest.load(Ordering::Acquire);
    let interrupted = index == 125;
    let outcome = demo_outcome(index, processing);
    json!({
        "id": 1000 + index * 10,
        "service": if index.is_multiple_of(3) { "playwright" } else { "server" },
        "tool": if index.is_multiple_of(3) { "browser_open" } else { "terminal_exec" },
        "occurred_at_ms": epoch - ((131-index) as i64 * 24_000),
        "phase": if processing { "processing" } else if interrupted { "interrupted" } else { "finished" },
        "http_status": if processing || interrupted { Value::Null } else if failed { json!(500) } else { json!(200) },
        "mcp_outcome": outcome,
        "duration_ms": if processing || interrupted { Value::Null } else { json!(10 + index) },
    })
}
fn demo_calls(audit: &DemoAudit) -> Vec<Value> {
    let epoch = *DEMO_AUDIT_EPOCH.get_or_init(|| chrono::Utc::now().timestamp_millis());
    (0..132_u64)
        .rev()
        .map(|index| demo_call(audit, index, epoch))
        .collect()
}

#[derive(Deserialize)]
struct DemoRecentQuery {
    before: Option<u64>,
    limit: Option<usize>,
}
async fn private_audit(
    State(s): State<PrivateState>,
    headers: HeaderMap,
    Query(query): Query<DemoRecentQuery>,
) -> Response {
    if !s.credentials.service_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let limit = query.limit.unwrap_or(100);
    if !(1..=100).contains(&limit) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if s.audit.unavailable.load(Ordering::Acquire) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(demo_recent(&s.audit, query, limit)).into_response()
}
fn demo_matching(audit: &DemoAudit, before: Option<u64>) -> Vec<Value> {
    demo_calls(audit)
        .into_iter()
        .filter(|row| before.is_none_or(|cursor| row["id"].as_u64().is_some_and(|id| id < cursor)))
        .collect()
}
fn demo_recent(audit: &DemoAudit, query: DemoRecentQuery, limit: usize) -> Value {
    let matching = demo_matching(audit, query.before);
    let has_more = matching.len() > limit;
    let records: Vec<_> = matching.into_iter().take(limit).collect();
    let next_before = if has_more {
        records.last().and_then(|row| row["id"].as_u64())
    } else {
        None
    };
    json!({
        "version":1,"records":records,"total_calls":132,"limit":limit,
        "scan_limited":false,"has_more":has_more,"next_before":next_before,
        "journal_bytes":4096,"journal_limit_bytes":268435456
    })
}
#[cfg(test)]
mod audit_fixture_tests {
    use super::*;

    fn private_test_app() -> (Router, Arc<Credentials>) {
        let credentials = Arc::new(Credentials::new());
        let state = PrivateState {
            credentials: credentials.clone(),
            public_origin: "http://127.0.0.1:18080".into(),
            audit: Arc::new(DemoAudit::default()),
        };
        let app = Router::new()
            .route("/internal/audit/v1/recent", get(private_audit))
            .route("/internal/audit/v1/detail", post(private_audit_detail))
            .route("/internal/audit/v1/actors", post(private_audit_actors))
            .with_state(state);
        (app, credentials)
    }

    fn audit_request(
        credentials: &Credentials,
        node: &str,
    ) -> axum::http::Request<axum::body::Body> {
        axum::http::Request::builder()
            .method("POST")
            .uri(format!("/internal/audit/v1/detail?id=2310&node={node}"))
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", credentials.service),
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                json!({"token":credentials.caller}).to_string(),
            ))
            .unwrap()
    }

    fn recent_request(credentials: Option<&Credentials>) -> axum::http::Request<axum::body::Body> {
        let mut builder = axum::http::Request::builder().uri("/internal/audit/v1/recent?limit=100");
        if let Some(credentials) = credentials {
            builder = builder.header(
                header::AUTHORIZATION,
                format!("Bearer {}", credentials.service),
            );
        }
        builder.body(axum::body::Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn private_audit_recent_requires_service_auth() {
        let (app, credentials) = private_test_app();
        let unauthorized = app.clone().oneshot(recent_request(None)).await.unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let authorized = app
            .oneshot(recent_request(Some(&credentials)))
            .await
            .unwrap();
        assert_eq!(authorized.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn private_audit_recent_paginates_without_actor_data() {
        let (app, credentials) = private_test_app();
        let page = app
            .oneshot(recent_request(Some(&credentials)))
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(page.into_body(), 65536).await.unwrap();
        let recent: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(recent["records"].as_array().unwrap().len(), 100);
        assert_eq!(recent["total_calls"], 132);
        assert!(recent["records"][0].get("actor").is_none());
    }

    async fn response_json(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), 65536)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn private_audit_detail_enforces_node_and_filters_request() {
        let (app, credentials) = private_test_app();
        let wrong = app
            .clone()
            .oneshot(audit_request(&credentials, "wrong-node"))
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::NOT_FOUND);
        let detail = app
            .oneshot(audit_request(&credentials, DEMO_NODE))
            .await
            .unwrap();
        assert_eq!(detail.status(), StatusCode::OK);
        let value = response_json(detail).await;
        assert_eq!(value["actor"]["login"], "local-operator");
        assert_eq!(value["request"]["filtered"], true);
        assert_eq!(value["summary"]["id"], 2310);
    }

    #[test]
    fn synthetic_history_is_bounded_sorted_and_contains_only_diagnostic_fields() {
        let audit = DemoAudit::default();
        let calls = demo_calls(&audit);
        assert_eq!(calls.len(), 132);
        assert!(
            calls
                .windows(2)
                .all(|pair| pair[0]["id"].as_u64() > pair[1]["id"].as_u64())
        );
        assert_eq!(calls[0]["phase"], "processing");
        assert!(calls.iter().all(|call| call.get("arguments").is_none()
            && call.get("subject").is_none()
            && call.get("actor").is_none()));
    }
}

fn demo_actor(id: u64) -> Value {
    json!({"kind":"oidc_account","label":if id.is_multiple_of(20) {
        "account-0123456789abcdef0123456789abcdef"
    } else {
        "account-fedcba9876543210fedcba9876543210"
    },"login":if id.is_multiple_of(20) {"local-admin"} else {"local-operator"}})
}
#[derive(Deserialize)]
struct DemoDetailQuery {
    id: u64,
    node: String,
}
async fn private_audit_detail(
    State(s): State<PrivateState>,
    headers: HeaderMap,
    Query(query): Query<DemoDetailQuery>,
    Json(body): Json<VerifyBody>,
) -> Response {
    if !s.credentials.service_authorized(&headers) || body.token != s.credentials.caller {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if query.node != DEMO_NODE {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(summary) = demo_calls(&s.audit)
        .into_iter()
        .find(|row| row["id"] == query.id)
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(demo_detail(query.id, summary)).into_response()
}
fn demo_detail(id: u64, summary: Value) -> Value {
    let completed = summary["phase"] != "processing";
    json!({
        "version":1,"node":DEMO_NODE,"id":id,
        "actor":demo_actor(id),"summary":summary,"signature":null,
        "request":{"state":"recorded","filtered":true,"value":{
            "jsonrpc":"2.0","method":"tools/call",
            "params":{"name":summary["tool"],"arguments":{"limit":5}}
        }},
        "response":if completed { json!({"state":"recorded","filtered":true,"value":{"isError":summary["mcp_outcome"]=="tool_error"}}) }
            else { json!({"state":"not_recorded"}) }
    })
}
#[derive(Deserialize)]
struct DemoActorsBody {
    token: String,
    ids: Vec<u64>,
}
#[derive(Deserialize)]
struct DemoNodeQuery {
    node: String,
}
async fn private_audit_actors(
    State(s): State<PrivateState>,
    headers: HeaderMap,
    Query(query): Query<DemoNodeQuery>,
    Json(body): Json<DemoActorsBody>,
) -> Response {
    if !s.credentials.service_authorized(&headers) || body.token != s.credentials.caller {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if query.node != DEMO_NODE || body.ids.is_empty() || body.ids.len() > 100 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let known: BTreeSet<_> = demo_calls(&s.audit)
        .into_iter()
        .filter_map(|row| row["id"].as_u64())
        .collect();
    if body.ids.iter().any(|id| !known.contains(id)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    Json(json!({"version":1,"node":DEMO_NODE,"records":body.ids.into_iter().map(|id| json!({"id":id,"actor":demo_actor(id)})).collect::<Vec<_>>()})).into_response()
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
#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum DiagnosticAction {
    CompleteLatest,
    Reset,
    GatewayUnavailable,
    GatewayAvailable,
}

async fn diagnostic_action(
    State(s): State<LocalState>,
    headers: HeaderMap,
    Json(action): Json<DiagnosticAction>,
) -> Response {
    if !s.signed_in.load(Ordering::Acquire) || !s.credentials.csrf_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match action {
        DiagnosticAction::CompleteLatest => s.audit.complete_latest.store(true, Ordering::Release),
        DiagnosticAction::Reset => {
            s.audit.complete_latest.store(false, Ordering::Release);
            s.audit.unavailable.store(false, Ordering::Release);
        }
        DiagnosticAction::GatewayUnavailable => s.audit.unavailable.store(true, Ordering::Release),
        DiagnosticAction::GatewayAvailable => s.audit.unavailable.store(false, Ordering::Release),
    }
    StatusCode::NO_CONTENT.into_response()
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
fn local_request_allowed(state: &LocalState, req: &Request) -> bool {
    state.signed_in.load(Ordering::Acquire)
        && !req.headers().contains_key(header::AUTHORIZATION)
        && !req.headers().contains_key(header::COOKIE)
}

fn websocket_upgrade_requested(req: &Request) -> bool {
    req.headers()
        .get(header::UPGRADE)
        .is_some_and(|value| value == "websocket")
}

fn valid_local_websocket_session(state: &LocalState, req: &Request) -> bool {
    let presented = req
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    presented
        .split(',')
        .map(str::trim)
        .any(|value| value == format!("session.{}", state.credentials.csrf))
}

fn authorize_local_websocket(state: &LocalState, req: &mut Request) -> bool {
    if !valid_local_websocket_session(state, req) {
        return false;
    }
    let accepted = format!("briareus.v1, bearer.{}", state.credentials.caller);
    let Ok(value) = HeaderValue::from_str(&accepted) else {
        return false;
    };
    req.headers_mut()
        .insert(header::SEC_WEBSOCKET_PROTOCOL, value);
    true
}

fn enforce_local_session(state: &LocalState, req: &mut Request) -> bool {
    if !local_request_allowed(state, req) {
        return false;
    }
    if websocket_upgrade_requested(req) {
        return authorize_local_websocket(state, req);
    }
    state.credentials.csrf_authorized(req.headers())
}

fn verification_requires_real_provider(path: &str) -> bool {
    (path.starts_with("/api/accounts/") && path.ends_with("/verify"))
        || path == "/api/accounts/verify-candidate"
}

fn forwarded_uri(req: &Request) -> Result<Uri, StatusCode> {
    let mut path = format!("/admin{}", req.uri().path());
    if let Some(query) = req.uri().query() {
        path.push('?');
        path.push_str(query);
    }
    path.parse().map_err(|_| StatusCode::BAD_REQUEST)
}

fn inject_private_identity(state: &LocalState, req: &mut Request) -> Result<(), StatusCode> {
    let bearer = format!("Bearer {}", state.credentials.caller);
    let auth = HeaderValue::from_str(&bearer).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let origin = HeaderValue::from_str(&state.public_origin)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    req.headers_mut().insert(header::AUTHORIZATION, auth);
    req.headers_mut().insert(header::ORIGIN, origin);
    Ok(())
}

async fn forward_local_api(state: &LocalState, mut req: Request) -> Response {
    let target = match forwarded_uri(&req) {
        Ok(uri) => uri,
        Err(status) => return status.into_response(),
    };
    *req.uri_mut() = target;
    if let Err(status) = inject_private_identity(state, &mut req) {
        return status.into_response();
    }
    state
        .api
        .clone()
        .oneshot(req)
        .await
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

async fn api_proxy(State(state): State<LocalState>, mut req: Request) -> Response {
    let path = req.uri().path().to_owned();
    if !path.starts_with("/api/") || !enforce_local_session(&state, &mut req) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // Never contact arbitrary real providers from the synthetic local fixture.
    if verification_requires_real_provider(&path) {
        return ApiError::unavailable().into_response();
    }
    if path.starts_with("/api/guidance/") {
        if let Some(pg) = &state.guidance_pg {
            return guidance_pg::handle(pg, req).await;
        }
        return guidance_fixture::handle(&state.guidance, req).await;
    }
    forward_local_api(&state, req).await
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
    let directory = Directory::fixture(Arc::new(Mutex::new(BTreeSet::from(["grafana".into()]))));
    let hands = Hands::fixture(directory.clone(), "http://127.0.0.1:9/mcp");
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
        .route("/api/{*path}", any(api_proxy))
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
    crate::runtime_reconciliation::spawn_local_ui_diagnostics(admin.clone());
    let routes = local_api_routes(admin, credentials, audit, origin.clone()).await?;
    report_local_api(&origin, &state);
    axum::serve(listener, routes)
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
        assert_eq!(load_policy(&path).unwrap().published_tools().len(), 35);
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
    async fn assert_session_guard(app: &Router, path: &str) {
        let denied = request(app, None, axum::http::Method::GET, path, None).await;
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        let invalid = request(app, Some("invalid"), axum::http::Method::GET, path, None).await;
        assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
    }

    async fn read_grafana_policy(app: &Router, csrf: &str, path: &str) -> serde_json::Value {
        let initial = request(app, Some(csrf), axum::http::Method::GET, path, None).await;
        assert_eq!(initial.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(initial.into_body(), 262144)
            .await
            .unwrap();
        let current: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(current["revision"], 1);
        assert_eq!(current["published_tools"].as_array().unwrap().len(), 35);
        current
    }

    fn grafana_policy_update(current: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "revision":1,"enabled_categories":current["enabled_categories"],
            "default_write_permission":"ask",
            "inline_approval_enabled":current["inline_approval_enabled"],
            "inline_approval_minutes":current["inline_approval_minutes"],
            "write_permissions":current["write_permissions"],
            "disabled_tools":current["disabled_tools"]
        })
    }

    async fn assert_saved_policy(
        app: &Router,
        csrf: &str,
        path: &str,
        update: &serde_json::Value,
        disk: &Path,
    ) {
        let saved = request(
            app,
            Some(csrf),
            axum::http::Method::PUT,
            path,
            Some(update.clone()),
        )
        .await;
        assert_eq!(saved.status(), StatusCode::OK);
        assert_eq!(load_policy(disk).unwrap().revision, 2);
        assert_eq!(
            load_policy(disk).unwrap().default_write_permission,
            briareus_grafana_policy::WritePermission::Ask
        );
    }

    async fn assert_stale_policy(
        app: &Router,
        csrf: &str,
        path: &str,
        update: serde_json::Value,
        disk: &Path,
    ) {
        let stale = request(app, Some(csrf), axum::http::Method::PUT, path, Some(update)).await;
        assert_eq!(stale.status(), StatusCode::CONFLICT);
        assert_eq!(load_policy(disk).unwrap().revision, 2);
    }

    async fn diagnostics_test_app() -> (tempfile::TempDir, Router, Arc<Credentials>, Arc<DemoAudit>)
    {
        let dir = tempfile::tempdir().unwrap();
        let credentials = Arc::new(Credentials::new());
        let audit = Arc::new(DemoAudit::default());
        let origin = "http://127.0.0.1:18080";
        let admin = local_admin(dir.path(), &credentials, audit.clone(), origin)
            .await
            .unwrap();
        let app = local_api_routes(admin, credentials.clone(), audit.clone(), origin.into())
            .await
            .unwrap();
        (dir, app, credentials, audit)
    }

    async fn diagnostic_status(app: &Router, csrf: Option<&str>, action: &str) -> StatusCode {
        request(
            app,
            csrf,
            axum::http::Method::POST,
            "/api/local-ui/diagnostics",
            Some(json!(action)),
        )
        .await
        .status()
    }

    #[tokio::test]
    async fn full_app_diagnostics_control_requires_csrf() {
        let (_dir, app, credentials, _audit) = diagnostics_test_app().await;
        assert_eq!(
            diagnostic_status(&app, None, "complete_latest").await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            diagnostic_status(&app, Some("wrong"), "complete_latest").await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            diagnostic_status(&app, Some(&credentials.csrf), "complete_latest").await,
            StatusCode::NO_CONTENT
        );
    }

    #[tokio::test]
    async fn full_app_diagnostics_reconcile_gateway_state() {
        let (_dir, app, credentials, audit) = diagnostics_test_app().await;
        let csrf = Some(credentials.csrf.as_str());
        assert_eq!(demo_calls(&audit)[0]["phase"], "processing");
        assert_eq!(
            diagnostic_status(&app, csrf, "complete_latest").await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(demo_calls(&audit)[0]["phase"], "finished");
        assert_eq!(
            diagnostic_status(&app, csrf, "reset").await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(demo_calls(&audit)[0]["phase"], "processing");
    }

    #[tokio::test]
    async fn full_app_diagnostics_gateway_unavailable_and_reset() {
        let (_dir, app, credentials, audit) = diagnostics_test_app().await;
        let csrf = Some(credentials.csrf.as_str());
        assert_eq!(
            diagnostic_status(&app, csrf, "gateway_unavailable").await,
            StatusCode::NO_CONTENT
        );
        assert!(audit.unavailable.load(Ordering::Acquire));
        assert_eq!(
            diagnostic_status(&app, csrf, "reset").await,
            StatusCode::NO_CONTENT
        );
        assert!(!audit.unavailable.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn real_local_api_requires_session_and_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let credentials = Arc::new(Credentials::new());
        let origin = "http://127.0.0.1:18080";
        let audit = Arc::new(DemoAudit::default());
        let admin = local_admin(dir.path(), &credentials, audit.clone(), origin)
            .await
            .unwrap();
        let app = local_api_routes(admin, credentials.clone(), audit, origin.into())
            .await
            .unwrap();
        let path = "/api/settings/grafana";
        assert_session_guard(&app, path).await;
        let csrf = credentials.csrf.as_str();
        let current = read_grafana_policy(&app, csrf, path).await;
        let update = grafana_policy_update(&current);
        let disk = dir.path().join("grafana-policy.json");
        assert_saved_policy(&app, csrf, path, &update, &disk).await;
        assert_stale_policy(&app, csrf, path, update, &disk).await;
    }
}
