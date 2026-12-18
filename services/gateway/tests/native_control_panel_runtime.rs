//! Native cross-process Gateway/Control Panel contract with independently signed
//! ZITADEL-compatible JWTs, node-role provisioning and disposable SQLite state.
//! Executed explicitly after the Gateway and API binaries are built. No Python,
//! live users, production credentials, Docker or external network required.
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Query, State},
    http::{HeaderMap, Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{
    Engine as _,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::Client;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    net::TcpListener as StdListener,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::header as ws_header, protocol::Message},
};

const SERVICE_TOKEN: &str = "synthetic-runtime-service-token";
const PROVISIONER: &str = "synthetic-runtime-provisioner";
const CLIENT: &str = "registered-public-client";
const AUDIENCE: &str = "briareus-project";
const NODE: &str = "access";
const ORGANIZATION: &str = "briareus-organization";
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
fn free_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
fn origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

#[derive(Default)]
struct Mutable {
    role_exists: bool,
    role_checks: usize,
    role_creations: usize,
    authorizations: HashMap<String, String>,
    nonce: String,
    pkce: String,
    code_exchanges: usize,
    refresh_exchanges: usize,
    refresh_token: String,
}
struct IdentityIssuer {
    origin: String,
    signing: EncodingKey,
    n: String,
    e: String,
    state: Mutex<Mutable>,
    appium_checked: tokio::sync::Notify,
}
impl IdentityIssuer {
    fn sign(&self, updates: Value) -> String {
        let mut claims = json!({
            "iss":self.origin,"aud":[AUDIENCE,CLIENT],"sub":"user-1",
            "client_id":CLIENT,"iat":now()-1,"exp":now()+3600,"nbf":now()-1,
            "jti":"synthetic-access-token",format!("urn:zitadel:iam:org:project:{AUDIENCE}:roles"):{
                NODE:{ORGANIZATION:"example.test"}
            }
        });
        for (k, v) in updates.as_object().unwrap() {
            if v.is_null() {
                claims.as_object_mut().unwrap().remove(k);
            } else {
                claims[k] = v.clone();
            }
        }
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("fixture-key".into());
        encode(&header, &claims, &self.signing).unwrap()
    }
}
async fn discovery(State(s): State<Arc<IdentityIssuer>>) -> Json<Value> {
    let url = &s.origin;
    Json(
        json!({"issuer":url,"jwks_uri":format!("{url}/oauth/v2/keys"),
        "introspection_endpoint":format!("{url}/introspect"),
        "authorization_endpoint":format!("{url}/authorize"),
        "token_endpoint":format!("{url}/token"),
        "response_types_supported":["code"], "subject_types_supported":["public"],
        "id_token_signing_alg_values_supported":["RS256"],
        "token_endpoint_auth_methods_supported":["none","private_key_jwt"],
        "code_challenge_methods_supported":["S256"]}),
    )
}
async fn jwks(State(s): State<Arc<IdentityIssuer>>) -> Json<Value> {
    Json(
        json!({"keys":[{"kty":"RSA","kid":"fixture-key","alg":"RS256","use":"sig", "n":s.n,"e":s.e}]}),
    )
}
async fn auth_get(State(s): State<Arc<IdentityIssuer>>, request: Request<Body>) -> Response {
    let Some(query) = request.uri().query() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let args = parse_form(query.as_bytes());
    if !valid_authorize_form(&args) {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let url = args.get("redirect_uri").cloned().unwrap_or_default();
    let mut state = s.state.lock().unwrap();
    let target = format!(
        "{url}?code=synthetic-browser-code&state={}&iss={}",
        args["state"], s.origin
    );
    state.remember_authorization(args);
    authorization_redirect(target)
}

fn authorization_redirect(target: String) -> Response {
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header("location", target)
        .header("cache-control", "no-store")
        .body(Body::empty())
        .unwrap()
}

type Form = HashMap<String, String>;

fn parse_form(bytes: &[u8]) -> Form {
    url::form_urlencoded::parse(bytes).into_owned().collect()
}

fn valid_authorize_form(args: &Form) -> bool {
    args.get("client_id").map(String::as_str) == Some(CLIENT)
        && args.get("response_type").map(String::as_str) == Some("code")
        && args.get("code_challenge_method").map(String::as_str) == Some("S256")
        && ["code_challenge", "nonce", "state"]
            .iter()
            .all(|key| args.contains_key(*key))
}

impl Mutable {
    fn remember_authorization(&mut self, args: Form) {
        self.nonce = args["nonce"].clone();
        self.pkce = args["code_challenge"].clone();
        self.authorizations = args;
    }

    fn exchange_code(&mut self, args: &Form) -> Result<u64, StatusCode> {
        let verifier = args.get("code_verifier").map(String::as_str).unwrap_or("");
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        if args.get("code").map(String::as_str) != Some("synthetic-browser-code")
            || self.code_exchanges > 0
            || args.get("redirect_uri") != self.authorizations.get("redirect_uri")
            || challenge != self.pkce
        {
            return Err(StatusCode::BAD_REQUEST);
        }
        self.code_exchanges += 1;
        Ok(30)
    }

    fn exchange_refresh(&mut self, args: &Form) -> Result<u64, StatusCode> {
        if args.get("refresh_token") != Some(&self.refresh_token) {
            return Err(StatusCode::BAD_REQUEST);
        }
        self.refresh_exchanges += 1;
        self.refresh_token = format!("rotated-refresh-{}", self.refresh_exchanges);
        Ok(300)
    }

    fn refresh_value(&mut self) -> String {
        if self.refresh_token.is_empty() {
            self.refresh_token = "initial-refresh".into();
        }
        self.refresh_token.clone()
    }
}

async fn issuer_post(State(s): State<Arc<IdentityIssuer>>, request: Request<Body>) -> Response {
    let path = request.uri().path().to_owned();
    let headers = request.headers().clone();
    let Ok(bytes) = to_bytes(request.into_body(), 65536).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    issuer_response(&s, &path, &headers, &bytes)
}

fn issuer_response(
    s: &IdentityIssuer,
    path: &str,
    headers: &axum::http::HeaderMap,
    bytes: &[u8],
) -> Response {
    if path == "/token" {
        return issue_token(s, headers, &parse_form(bytes))
            .unwrap_or_else(IntoResponse::into_response);
    }
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Bearer synthetic-runtime-provisioner")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let body = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    provision_project_role(s, path, &body)
}

fn issue_token(
    s: &IdentityIssuer,
    headers: &axum::http::HeaderMap,
    args: &Form,
) -> Result<Response, StatusCode> {
    if headers.contains_key("authorization")
        || args.get("client_id").map(String::as_str) != Some(CLIENT)
        || args.contains_key("client_secret")
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let mut state = s.state.lock().unwrap();
    let kind = args.get("grant_type").map(String::as_str);
    let lifetime = match kind {
        Some("authorization_code") => state.exchange_code(args)?,
        Some("refresh_token") => state.exchange_refresh(args)?,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    let nonce = state.nonce.clone();
    let refresh = state.refresh_value();
    drop(state);
    Ok(token_response(s, lifetime, refresh, kind, &nonce))
}

fn token_response(
    s: &IdentityIssuer,
    lifetime: u64,
    refresh: String,
    kind: Option<&str>,
    nonce: &str,
) -> Response {
    let access = s.sign(json!({"iat":now(),"exp":now()+lifetime}));
    let mut response = json!({
        "access_token":access,"refresh_token":refresh,"token_type":"Bearer","expires_in":lifetime
    });
    if kind == Some("authorization_code") {
        response["id_token"] = json!(sign_browser_identity(s, nonce, &access));
    }
    Json(response).into_response()
}

fn sign_browser_identity(s: &IdentityIssuer, nonce: &str, access: &str) -> String {
    let claims = json!({"iss":s.origin,"aud":[CLIENT,"runtime-resource",AUDIENCE],
        "azp":CLIENT,"sub":"user-1","iat":now(),"exp":now()+300,
        "nonce":nonce,"locale":"ru",
        "at_hash":URL_SAFE_NO_PAD.encode(&Sha256::digest(access.as_bytes())[..16])});
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("fixture-key".into());
    encode(&header, &claims, &s.signing).unwrap()
}

fn provision_project_role(s: &IdentityIssuer, path: &str, body: &Value) -> Response {
    if path.ends_with("ListProjectRoles") {
        return list_project_roles(s, body);
    }
    if path.ends_with("AddProjectRole") {
        return add_project_role(s, body);
    }
    StatusCode::NOT_FOUND.into_response()
}

fn list_project_roles(s: &IdentityIssuer, body: &Value) -> Response {
    if body["projectId"] != AUDIENCE || body["filters"][0]["roleKeyFilter"]["key"] != NODE {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut state = s.state.lock().unwrap();
    state.role_checks += 1;
    let roles = if state.role_exists {
        json!([{"projectId":AUDIENCE,"key":NODE}])
    } else {
        json!([])
    };
    Json(json!({"projectRoles":roles})).into_response()
}

fn add_project_role(s: &IdentityIssuer, body: &Value) -> Response {
    if body["projectId"] != AUDIENCE || body["roleKey"] != NODE || body["group"] != "Nodes" {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut state = s.state.lock().unwrap();
    state.role_creations += 1;
    state.role_exists = true;
    Json(json!({"creationDate":"2026-11-01T00:00:00Z"})).into_response()
}

fn fixture_service_authorized(headers: &HeaderMap) -> bool {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.strip_prefix("Bearer ") == Some(SERVICE_TOKEN))
}

async fn fixture_appium_profiles(headers: HeaderMap) -> Response {
    if !fixture_service_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"revision": 1, "profiles": [{
        "id": "fixture-appium",
        "platform": "android",
        "server_url": "http://127.0.0.1:1",
        "device_id": "fixture-device",
        "device_name": "Synthetic device",
        "app_id": "fixture.app",
        "activity": null
    }]}))
    .into_response()
}

async fn fixture_appium_check(
    State(state): State<Arc<IdentityIssuer>>,
    headers: HeaderMap,
    Query(args): Query<HashMap<String, String>>,
) -> Response {
    if !fixture_service_authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if args.get("profile_id").map(String::as_str) != Some("fixture-appium") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    state.appium_checked.notify_one();
    Json(json!({"profile_id": "fixture-appium", "ready": true})).into_response()
}

struct Issuer {
    state: Arc<IdentityIssuer>,
    task: JoinHandle<()>,
}
impl Issuer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let state = Arc::new(issuer_identity(listener.local_addr().unwrap()));
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/oauth/v2/keys", get(jwks))
            .route("/authorize", get(auth_get))
            .route("/token", post(issuer_post))
            .route("/internal/appium/profiles", get(fixture_appium_profiles))
            .route("/internal/appium/profiles/check", get(fixture_appium_check))
            .fallback(post(issuer_post))
            .with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { state, task }
    }

    fn token(&self) -> String {
        self.state.sign(json!({}))
    }
}

fn issuer_identity(address: std::net::SocketAddr) -> IdentityIssuer {
    let private = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
    let signing = EncodingKey::from_rsa_der(private.to_pkcs1_der().unwrap().as_bytes());
    let pubkey = private.to_public_key();
    IdentityIssuer {
        origin: format!("http://{address}"),
        signing,
        n: URL_SAFE_NO_PAD.encode(pubkey.n().to_bytes_be()),
        e: URL_SAFE_NO_PAD.encode(pubkey.e().to_bytes_be()),
        state: Mutex::new(Mutable::default()),
        appium_checked: tokio::sync::Notify::new(),
    }
}

impl Drop for Issuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Process {
    child: Child,
}
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
async fn start_process(
    binary: &str,
    env: &[(&str, String)],
    port: u16,
    client: &Client,
) -> Process {
    let child = Command::new(binary)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (*k, v)))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("native binary");
    let mut process = Process { child };
    await_ready(&mut process, binary, port, client).await;
    process
}

async fn await_ready(process: &mut Process, binary: &str, port: u16, client: &Client) {
    let since = Instant::now();
    loop {
        assert!(
            process.child.try_wait().unwrap().is_none(),
            "native fixture exited before readiness: {binary}"
        );
        if health_is_ready(port, client).await {
            return;
        }
        assert!(
            since.elapsed() < Duration::from_secs(20),
            "native fixture readiness timed out: {binary}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

async fn health_is_ready(port: u16, client: &Client) -> bool {
    client
        .get(format!("http://127.0.0.1:{port}/health"))
        .send()
        .await
        .is_ok_and(|response| response.status() == StatusCode::OK)
}

type Env = Vec<(&'static str, String)>;

fn common_env(dir: &std::path::Path) -> Env {
    let workspace = dir.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let valkey_port = free_port();
    vec![
        (
            "PATH",
            std::env::var("PATH").unwrap_or("/usr/bin:/bin".into()),
        ),
        ("HOME", dir.to_string_lossy().to_string()),
        ("DEPLOYMENT_ENVIRONMENT", "test".into()),
        ("BRIAREUS_SERVICE_TOKEN", SERVICE_TOKEN.into()),
        ("VALKEY_URL", format!("redis://127.0.0.1:{valkey_port}/0")),
        ("VALKEY_PASSWORD", "synthetic-cache-password".into()),
        ("VALKEY_NAMESPACE", "briareus:runtime-test".into()),
        ("SERVER_MOUNT_PATH", workspace.to_string_lossy().to_string()),
    ]
}

fn api_env(mut env: Env, dir: &std::path::Path, ports: (u16, u16), issuer: &Issuer) -> Env {
    let (gateway_port, api_port) = ports;
    let key: [u8; 32] = rand::random();
    env.extend([
        ("CONTROL_PANEL_DATABASE_BACKEND", "sqlite".into()),
        (
            "CONTROL_PANEL_SQLITE_PATH",
            dir.join("api.sqlite3").to_string_lossy().to_string(),
        ),
        ("BRIAREUS_ENCRYPTION_KEY", URL_SAFE.encode(key)),
        ("CONTROL_PANEL_TEST_GATEWAY_ORIGIN", origin(gateway_port)),
        (
            "CONTROL_PANEL_TEST_APPIUM_ORIGIN",
            issuer.state.origin.clone(),
        ),
        ("BIND_HOST", "127.0.0.1".into()),
        ("PORT", api_port.to_string()),
    ]);
    env
}

fn gateway_env(mut env: Env, issuer: &Issuer, gateway_port: u16, api_port: u16) -> Env {
    env.extend([
        ("GATEWAY_TEST_MODE", "true".into()),
        ("BIND_HOST", "127.0.0.1".into()),
        ("PORT", gateway_port.to_string()),
        ("CONTROL_PANEL_URL", origin(api_port)),
        ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1".into()),
        ("SERVICE_URL_GATEWAY", origin(gateway_port)),
        ("BRIAREUS_NODE_ID", NODE.into()),
        ("OIDC_ISSUER_URL", issuer.state.origin.clone()),
        ("OIDC_AUDIENCE", AUDIENCE.into()),
        ("OIDC_ROLES_ORGANIZATION_ID", ORGANIZATION.into()),
        ("OIDC_CLIENT_ID", CLIENT.into()),
        ("OIDC_PROVISIONING_TOKEN", PROVISIONER.into()),
        ("OIDC_TOKEN_VERIFICATION", "jwt".into()),
    ]);
    env
}

fn fixture_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(12))
        .build()
        .unwrap()
}

struct Fixture {
    _dir: tempfile::TempDir,
    issuer: Issuer,
    client: Client,
    gateway_env: Vec<(&'static str, String)>,
    api_env: Vec<(&'static str, String)>,
    gateway_port: u16,
    api_port: u16,
}
impl Fixture {
    async fn start() -> Self {
        let issuer = Issuer::start().await;
        let dir = tempfile::tempdir().unwrap();
        let gateway_port = free_port();
        let api_port = free_port();
        let common = common_env(dir.path());
        let ports = (gateway_port, api_port);
        let api_env = api_env(common.clone(), dir.path(), ports, &issuer);
        let gateway_env = gateway_env(common, &issuer, gateway_port, api_port);
        Self {
            _dir: dir,
            issuer,
            client: fixture_client(),
            gateway_env,
            api_env,
            gateway_port,
            api_port,
        }
    }

    async fn gateway(&self) -> Process {
        start_process(
            env!("CARGO_BIN_EXE_briareus-gateway"),
            &self.gateway_env,
            self.gateway_port,
            &self.client,
        )
        .await
    }
    async fn api(&self) -> Process {
        let bin = std::env::var("BRIAREUS_TEST_API_BINARY")
            .expect("Prebuilt API binary is mandatory for isolated cross-runtime acceptance");
        let process = start_process(&bin, &self.api_env, self.api_port, &self.client).await;
        tokio::time::timeout(
            Duration::from_secs(5),
            self.issuer.state.appium_checked.notified(),
        )
        .await
        .expect("API worker did not contact the synthetic Appium fixture");
        process
    }
    async fn get(&self, route: &str, token: Option<&str>) -> reqwest::Response {
        let mut req = self
            .client
            .get(format!("{}{route}", origin(self.gateway_port)));
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        req.send().await.unwrap()
    }
}

#[tokio::test]
#[ignore = "requires prebuilt native API binary and explicit cross-owner fixture acceptance"]
async fn gateway_and_api_recover_identity_after_independent_restarts_without_losing_state() {
    let fixture = Fixture::start().await;
    let token = fixture.issuer.token();
    let gateway = fixture.gateway().await;
    let api = fixture.api().await;
    assert_initial_identity(&fixture, &token).await;
    drop(gateway);
    assert_api_survives_without_gateway(&fixture, &token).await;
    let gateway = fixture.gateway().await;
    assert_identity_status(&fixture, &token).await;
    drop(api);
    let api = fixture.api().await;
    assert_bootstrap(&fixture, &token).await;
    assert_role_provisioning(&fixture);
    drop(api);
    drop(gateway);
    assert!(fixture._dir.path().join("api.sqlite3").is_file());
}

async fn assert_identity_status(fixture: &Fixture, token: &str) {
    let identity = fixture.get("/api/identity", Some(token)).await;
    assert_eq!(identity.status(), StatusCode::OK);
}

async fn assert_initial_identity(fixture: &Fixture, token: &str) {
    let identity = fixture.get("/api/identity", Some(token)).await;
    assert_eq!(identity.status(), StatusCode::OK);
    assert_eq!(identity.json::<Value>().await.unwrap()["subject"], "user-1");
    assert_eq!(
        fixture.get("/api/identity", None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_bootstrap(fixture, token).await;
}

async fn assert_bootstrap(fixture: &Fixture, token: &str) {
    assert_eq!(
        fixture.get("/api/bootstrap", Some(token)).await.status(),
        StatusCode::OK
    );
}

async fn assert_api_survives_without_gateway(fixture: &Fixture, token: &str) {
    let offline = fixture
        .client
        .get(format!("{}/admin/api/identity", origin(fixture.api_port)))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(offline.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(health_is_ready(fixture.api_port, &fixture.client).await);
}

fn assert_role_provisioning(fixture: &Fixture) {
    let state = fixture.issuer.state.state.lock().unwrap();
    assert_eq!(
        state.role_creations, 1,
        "role provisioning must not recreate existing node role"
    );
    assert_eq!(
        state.role_checks, 2,
        "each new Gateway process checks provisioning"
    );
}

struct BrowserLogin {
    root: String,
    callback: String,
    init_cookie: String,
}

struct BrowserSession {
    cookie: String,
}

async fn start_browser_login(fixture: &Fixture) -> BrowserLogin {
    let root = origin(fixture.gateway_port);
    let login = fixture
        .get("/api/identity/login?return_to=%2Fadmin%2F%23overview", None)
        .await;
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    let params = browser_authorization(&login, &root);
    let callback = format!(
        "/admin/?code=synthetic-browser-code&state={}",
        params["state"],
    );
    // Accept the Gateway-issued transaction as the synthetic /authorize would.
    remember_browser_authorization(fixture, params);
    let init_cookie = cookie_value(login.headers().get("set-cookie").unwrap().to_str().unwrap());
    BrowserLogin {
        root,
        callback,
        init_cookie,
    }
}

fn remember_browser_authorization(fixture: &Fixture, params: Form) {
    fixture
        .issuer
        .state
        .state
        .lock()
        .unwrap()
        .remember_authorization(params);
}

fn browser_authorization(login: &reqwest::Response, root: &str) -> Form {
    let authorization = login.headers().get("location").unwrap().to_str().unwrap();
    let params: Form = url::Url::parse(authorization)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    assert_eq!(params.get("client_id").map(String::as_str), Some(CLIENT));
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        params.get("redirect_uri").map(String::as_str),
        Some(format!("{root}/admin/").as_str()),
    );
    params
}

fn cookie_value(header: &str) -> String {
    header.split(';').next().unwrap().to_owned()
}

async fn reject_callback_without_login_cookie(fixture: &Fixture, login: &BrowserLogin) {
    let response = fixture
        .client
        .get(format!("{}{}", login.root, login.callback))
        .send()
        .await
        .unwrap();
    assert!(
        response
            .headers()
            .get("location")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("identity_error")
    );
}

async fn complete_browser_login(fixture: &Fixture, login: &BrowserLogin) -> BrowserSession {
    let callback = fixture
        .client
        .get(format!("{}{}", login.root, login.callback))
        .header("cookie", &login.init_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(callback.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        callback.headers().get("location").unwrap(),
        "/admin/#overview"
    );
    BrowserSession {
        cookie: session_cookie(&callback),
    }
}

fn session_cookie(callback: &reqwest::Response) -> String {
    let cookie_fields = callback.headers().get_all("set-cookie");
    let session_fields = || {
        cookie_fields
            .iter()
            .filter_map(|header| header.to_str().ok())
            .filter(|header| header.starts_with("briareus-local-session="))
    };
    let cookie = session_fields()
        .next()
        .expect("Gateway issued the actual browser session cookie");
    assert!(session_fields().any(|header| header.contains("HttpOnly")));
    cookie_value(cookie)
}

async fn browser_session_csrf(
    fixture: &Fixture,
    login: &BrowserLogin,
    session: &BrowserSession,
) -> String {
    let response = fixture
        .client
        .get(format!("{}/api/identity/session", login.root))
        .header("cookie", &session.cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let view = response.json::<Value>().await.unwrap();
    assert_eq!(view["subject"], "user-1");
    assert_eq!(view["locale"], "ru");
    let csrf = view["csrf_token"].as_str().unwrap().to_owned();
    assert_eq!(csrf.len(), 43);
    csrf
}

async fn assert_csrf_protection(
    fixture: &Fixture,
    login: &BrowserLogin,
    session: &BrowserSession,
    csrf: &str,
) {
    assert_missing_logout_csrf(fixture, login, session).await;
    assert_eq!(
        delete_calls(fixture, login, session, &"z".repeat(43)).await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        delete_calls(fixture, login, session, csrf).await,
        StatusCode::NOT_FOUND
    );
}

async fn assert_missing_logout_csrf(
    fixture: &Fixture,
    login: &BrowserLogin,
    session: &BrowserSession,
) {
    let response = fixture
        .client
        .post(format!("{}/api/identity/logout", login.root))
        .header("cookie", &session.cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

async fn delete_calls(
    fixture: &Fixture,
    login: &BrowserLogin,
    session: &BrowserSession,
    csrf: &str,
) -> StatusCode {
    fixture
        .client
        .delete(format!("{}/api/calls", login.root))
        .header("cookie", &session.cookie)
        .header("origin", &login.root)
        .header("X-Briareus-CSRF", csrf)
        .send()
        .await
        .unwrap()
        .status()
}

async fn assert_browser_realtime(
    fixture: &Fixture,
    login: &BrowserLogin,
    session: &BrowserSession,
    csrf: &str,
) {
    let request = realtime_request(fixture.gateway_port, login, session, csrf);
    let (mut socket, _) = connect_async(request)
        .await
        .expect("authorized browser realtime");
    let _ready = socket.next().await.unwrap().unwrap();
    socket
        .send(Message::Text(r#"{"type":"ping"}"#.into()))
        .await
        .unwrap();
    let pong = socket.next().await.unwrap().unwrap().into_text().unwrap();
    assert!(pong.contains("pong"));
}

fn realtime_request(
    gateway_port: u16,
    login: &BrowserLogin,
    session: &BrowserSession,
    csrf: &str,
) -> tokio_tungstenite::tungstenite::handshake::client::Request {
    let ws_url = format!("ws://127.0.0.1:{gateway_port}/api/realtime");
    let mut request = ws_url.into_client_request().unwrap();
    request
        .headers_mut()
        .insert(ws_header::ORIGIN, login.root.parse().unwrap());
    request
        .headers_mut()
        .insert(ws_header::COOKIE, session.cookie.parse().unwrap());
    request.headers_mut().insert(
        ws_header::SEC_WEBSOCKET_PROTOCOL,
        format!("briareus.v1, session.{csrf}").parse().unwrap(),
    );
    request
}

async fn logout_browser_session(
    fixture: &Fixture,
    login: &BrowserLogin,
    session: &BrowserSession,
    csrf: &str,
) {
    let logout = fixture
        .client
        .post(format!("{}/api/identity/logout", login.root))
        .header("cookie", &session.cookie)
        .header("origin", &login.root)
        .header("X-Briareus-CSRF", csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::NO_CONTENT);
    assert_logged_out(fixture, login, session).await;
}

async fn assert_logged_out(fixture: &Fixture, login: &BrowserLogin, session: &BrowserSession) {
    assert_eq!(
        fixture
            .client
            .get(format!("{}/api/identity/session", login.root))
            .header("cookie", &session.cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
    );
}

#[tokio::test]
#[ignore = "requires prebuilt native API binary and explicit cross-owner fixture acceptance"]
async fn gateway_browser_code_pkce_session_csrf_refresh_and_logout_preserve_private_authority() {
    let fixture = Fixture::start().await;
    let _gateway = fixture.gateway().await;
    let _api = fixture.api().await;
    let login = start_browser_login(&fixture).await;
    reject_callback_without_login_cookie(&fixture, &login).await;
    let session = complete_browser_login(&fixture, &login).await;
    let csrf = browser_session_csrf(&fixture, &login, &session).await;
    assert_csrf_protection(&fixture, &login, &session, &csrf).await;
    assert_browser_realtime(&fixture, &login, &session, &csrf).await;
    logout_browser_session(&fixture, &login, &session, &csrf).await;
    assert_eq!(fixture.issuer.state.state.lock().unwrap().code_exchanges, 1);
}
