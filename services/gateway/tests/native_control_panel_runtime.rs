//! Native cross-process Gateway/Control Panel contract with independently signed
//! ZITADEL-compatible JWTs, node-role provisioning and disposable SQLite state.
//! Executed explicitly after the Gateway and API binaries are built. No Python,
//! live users, production credentials, Docker or external network required.
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{Request, StatusCode},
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
    let args: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    let url = args.get("redirect_uri").cloned().unwrap_or_default();
    if args.get("client_id").map(String::as_str) != Some(CLIENT)
        || args.get("response_type").map(String::as_str) != Some("code")
        || args.get("code_challenge_method").map(String::as_str) != Some("S256")
        || !args.contains_key("code_challenge")
        || !args.contains_key("nonce")
        || !args.contains_key("state")
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let mut state = s.state.lock().unwrap();
    state.nonce = args["nonce"].clone();
    state.pkce = args["code_challenge"].clone();
    state.authorizations = args;
    let target = format!(
        "{url}?code=synthetic-browser-code&state={}&iss={}",
        state.authorizations["state"], s.origin
    );
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header("location", target)
        .header("cache-control", "no-store")
        .body(Body::empty())
        .unwrap()
}
async fn issuer_post(State(s): State<Arc<IdentityIssuer>>, request: Request<Body>) -> Response {
    let path = request.uri().path().to_owned();
    let headers = request.headers().clone();
    let bytes = match to_bytes(request.into_body(), 65536).await {
        Ok(v) => v,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    if path == "/token" {
        let args: HashMap<String, String> =
            url::form_urlencoded::parse(&bytes).into_owned().collect();
        let mut state = s.state.lock().unwrap();
        if headers.contains_key("authorization")
            || args.get("client_id").map(String::as_str) != Some(CLIENT)
            || args.contains_key("client_secret")
        {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let kind = args.get("grant_type").map(String::as_str);
        let lifetime = match kind {
            Some("authorization_code") => {
                let verifier = args.get("code_verifier").map(String::as_str).unwrap_or("");
                let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                if args.get("code").map(String::as_str) != Some("synthetic-browser-code")
                    || state.code_exchanges > 0
                    || args.get("redirect_uri") != state.authorizations.get("redirect_uri")
                    || challenge != state.pkce
                {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                state.code_exchanges += 1;
                30
            }
            Some("refresh_token") => {
                if args.get("refresh_token") != Some(&state.refresh_token) {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                state.refresh_exchanges += 1;
                state.refresh_token = format!("rotated-refresh-{}", state.refresh_exchanges);
                300
            }
            _ => return StatusCode::BAD_REQUEST.into_response(),
        };
        let nonce = state.nonce.clone();
        if state.refresh_token.is_empty() {
            state.refresh_token = "initial-refresh".into()
        }
        let refresh = state.refresh_token.clone();
        drop(state);
        let access = s.sign(json!({"iat":now(),"exp":now()+lifetime}));
        let mut response = json!({"access_token":access,"refresh_token":refresh,"token_type":"Bearer","expires_in":lifetime});
        if kind == Some("authorization_code") {
            let id_claims = json!({"iss":s.origin,"aud":[CLIENT,"runtime-resource",AUDIENCE],
                "azp":CLIENT,"sub":"user-1","iat":now(),"exp":now()+300,
                "nonce":nonce,"locale":"ru",
                "at_hash":URL_SAFE_NO_PAD.encode(&Sha256::digest(access.as_bytes())[..16])});
            let mut h = Header::new(Algorithm::RS256);
            h.kid = Some("fixture-key".into());
            response["id_token"] = json!(encode(&h, &id_claims, &s.signing).unwrap());
        }
        return Json(response).into_response();
    }
    if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some("Bearer synthetic-runtime-provisioner")
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if path.ends_with("ListProjectRoles") {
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
        return Json(json!({"projectRoles":roles})).into_response();
    }
    if path.ends_with("AddProjectRole") {
        if body["projectId"] != AUDIENCE || body["roleKey"] != NODE || body["group"] != "Nodes" {
            return StatusCode::BAD_REQUEST.into_response();
        }
        let mut state = s.state.lock().unwrap();
        state.role_creations += 1;
        state.role_exists = true;
        return Json(json!({"creationDate":"2026-11-01T00:00:00Z"})).into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}
struct Issuer {
    state: Arc<IdentityIssuer>,
    task: JoinHandle<()>,
}
impl Issuer {
    async fn start() -> Self {
        let private = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let signing = EncodingKey::from_rsa_der(private.to_pkcs1_der().unwrap().as_bytes());
        let pubkey = private.to_public_key();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let state = Arc::new(IdentityIssuer {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            signing,
            n: URL_SAFE_NO_PAD.encode(pubkey.n().to_bytes_be()),
            e: URL_SAFE_NO_PAD.encode(pubkey.e().to_bytes_be()),
            state: Mutex::new(Mutable::default()),
        });
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/oauth/v2/keys", get(jwks))
            .route("/authorize", get(auth_get))
            .route("/token", post(issuer_post))
            .fallback(post(issuer_post))
            .with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { state, task }
    }
    fn token(&self) -> String {
        self.state.sign(json!({}))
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
    let since = Instant::now();
    loop {
        assert!(
            process.child.try_wait().unwrap().is_none(),
            "native fixture exited before readiness: {binary}"
        );
        if let Ok(resp) = client
            .get(format!("http://127.0.0.1:{port}/health"))
            .send()
            .await
            && resp.status() == StatusCode::OK
        {
            return process;
        }
        assert!(
            since.elapsed() < Duration::from_secs(20),
            "native fixture readiness timed out: {binary}"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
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
        let valkey_port = free_port();
        let home = dir.path().to_string_lossy().to_string();
        fs::create_dir_all(dir.path().join("workspace")).unwrap();
        let mut common = vec![
            (
                "PATH",
                std::env::var("PATH").unwrap_or("/usr/bin:/bin".into()),
            ),
            ("HOME", home.clone()),
            ("DEPLOYMENT_ENVIRONMENT", "test".into()),
            ("BRIAREUS_SERVICE_TOKEN", SERVICE_TOKEN.into()),
            ("VALKEY_URL", format!("redis://127.0.0.1:{valkey_port}/0")),
            ("VALKEY_PASSWORD", "synthetic-cache-password".into()),
            ("VALKEY_NAMESPACE", "briareus:runtime-test".into()),
            (
                "SERVER_MOUNT_PATH",
                dir.path().join("workspace").to_string_lossy().to_string(),
            ),
        ];
        let mut api_env = common.clone();
        let key: [u8; 32] = rand::random();
        api_env.extend([
            ("CONTROL_PANEL_DATABASE_BACKEND", "sqlite".into()),
            (
                "CONTROL_PANEL_SQLITE_PATH",
                dir.path().join("api.sqlite3").to_string_lossy().to_string(),
            ),
            ("BRIAREUS_ENCRYPTION_KEY", URL_SAFE.encode(key)),
            ("CONTROL_PANEL_TEST_GATEWAY_ORIGIN", origin(gateway_port)),
            ("BIND_HOST", "127.0.0.1".into()),
            ("PORT", api_port.to_string()),
        ]);
        common.extend([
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
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(12))
            .build()
            .unwrap();
        Self {
            _dir: dir,
            issuer,
            client,
            gateway_env: common,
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
        start_process(&bin, &self.api_env, self.api_port, &self.client).await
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
    let mut gateway = fixture.gateway().await;
    let mut api = fixture.api().await;
    let identity = fixture.get("/api/identity", Some(&token)).await;
    assert_eq!(identity.status(), StatusCode::OK);
    assert_eq!(identity.json::<Value>().await.unwrap()["subject"], "user-1");
    assert_eq!(
        fixture.get("/api/identity", None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        fixture.get("/api/bootstrap", Some(&token)).await.status(),
        StatusCode::OK
    );
    drop(gateway);
    let offline = fixture
        .client
        .get(format!("{}/admin/api/identity", origin(fixture.api_port)))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(offline.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        fixture
            .client
            .get(format!("{}/health", origin(fixture.api_port)))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    gateway = fixture.gateway().await;
    assert_eq!(
        fixture.get("/api/identity", Some(&token)).await.status(),
        StatusCode::OK
    );
    drop(api);
    api = fixture.api().await;
    assert_eq!(
        fixture.get("/api/bootstrap", Some(&token)).await.status(),
        StatusCode::OK
    );
    let state = fixture.issuer.state.state.lock().unwrap();
    assert_eq!(
        state.role_creations, 1,
        "role provisioning must not recreate existing node role"
    );
    assert_eq!(
        state.role_checks, 2,
        "each new Gateway process checks provisioning"
    );
    drop(state);
    drop(api);
    drop(gateway);
    assert!(fixture._dir.path().join("api.sqlite3").is_file());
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
    let authorization = login.headers().get("location").unwrap().to_str().unwrap();
    let params: HashMap<String, String> = url::Url::parse(authorization)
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
    {
        // The synthetic provider accepts the Gateway-issued authorization
        // transaction exactly as the real /authorize endpoint would.
        let mut state = fixture.issuer.state.state.lock().unwrap();
        state.nonce = params["nonce"].clone();
        state.pkce = params["code_challenge"].clone();
        state.authorizations = params.clone();
    }
    let init_cookie = login
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let callback = format!(
        "/admin/?code=synthetic-browser-code&state={}",
        params["state"],
    );
    BrowserLogin {
        root,
        callback,
        init_cookie,
    }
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
    let session_cookie = callback
        .headers()
        .get_all("set-cookie")
        .iter()
        .filter_map(|header| header.to_str().ok())
        .find(|header| header.starts_with("briareus-local-session="))
        .expect("Gateway issued the actual browser session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    assert!(
        callback
            .headers()
            .get_all("set-cookie")
            .iter()
            .any(|header| {
                header
                    .to_str()
                    .unwrap_or("")
                    .starts_with("briareus-local-session=")
                    && header.to_str().unwrap_or("").contains("HttpOnly")
            })
    );
    BrowserSession {
        cookie: session_cookie,
    }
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
    assert_eq!(
        fixture
            .client
            .post(format!("{}/api/identity/logout", login.root))
            .header("cookie", &session.cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN,
    );
    let invalid = fixture
        .client
        .delete(format!("{}/api/calls", login.root))
        .header("cookie", &session.cookie)
        .header("origin", &login.root)
        .header("X-Briareus-CSRF", "z".repeat(43))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::CONFLICT);
    let valid = fixture
        .client
        .delete(format!("{}/api/calls", login.root))
        .header("cookie", &session.cookie)
        .header("origin", &login.root)
        .header("X-Briareus-CSRF", csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(valid.status(), StatusCode::NOT_FOUND);
}

async fn assert_browser_realtime(
    fixture: &Fixture,
    login: &BrowserLogin,
    session: &BrowserSession,
    csrf: &str,
) {
    let ws_url = format!("ws://127.0.0.1:{}/api/realtime", fixture.gateway_port);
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
    let (mut socket, _) = connect_async(request)
        .await
        .expect("authorized browser realtime");
    let _ready = socket.next().await.unwrap().unwrap();
    socket
        .send(Message::Text(r#"{"type":"ping"}"#.into()))
        .await
        .unwrap();
    assert!(
        socket
            .next()
            .await
            .unwrap()
            .unwrap()
            .into_text()
            .unwrap()
            .contains("pong")
    );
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
