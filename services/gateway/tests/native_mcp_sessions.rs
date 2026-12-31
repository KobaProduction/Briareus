//! Public authenticated Gateway-to-Hand MCP session contract on real Rust Gateway.
//! Synthetic loopback OIDC and MCP providers; no Python, production credentials or network.
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::future::join_all;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::Client;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    fs,
    net::TcpListener as StdListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinHandle};

const HOST: &str = "briareus.example";
const AUDIENCE: &str = "fixture-project";
const ROLE: &str = "tambov";
const SESSION: &str = "mcp-session-id";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn unused_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct IssuerState {
    url: String,
    jwks: Value,
}
async fn discovery(State(state): State<Arc<IssuerState>>) -> Json<Value> {
    let url = &state.url;
    Json(json!({
        "issuer":url,"jwks_uri":format!("{url}/keys"),
        "authorization_endpoint":format!("{url}/authorize"),
        "token_endpoint":format!("{url}/token"),
        "response_types_supported":["code"], "subject_types_supported":["public"],
        "id_token_signing_alg_values_supported":["RS256"],
        "token_endpoint_auth_methods_supported":["none"],
        "code_challenge_methods_supported":["S256"]
    }))
}
async fn keys(State(state): State<Arc<IssuerState>>) -> Json<Value> {
    Json(state.jwks.clone())
}
struct Issuer {
    url: String,
    signing: EncodingKey,
    task: JoinHandle<()>,
}
impl Issuer {
    fn fixture_key() -> (EncodingKey, Value) {
        let private = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let signing = EncodingKey::from_rsa_der(private.to_pkcs1_der().unwrap().as_bytes());
        let public = private.to_public_key();
        let jwks = json!({"keys":[{
            "kty":"RSA","kid":"fixture-key-1","alg":"RS256","use":"sig",
            "n":URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),
            "e":URL_SAFE_NO_PAD.encode(public.e().to_bytes_be())
        }]});
        (signing, jwks)
    }

    async fn start() -> Self {
        let (signing, jwks) = Self::fixture_key();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(IssuerState {
            url: url.clone(),
            jwks,
        });
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(discovery))
            .route("/keys", get(keys))
            .with_state(state);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, signing, task }
    }
    fn token(&self) -> String {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("fixture-key-1".to_owned());
        encode(
            &header,
            &json!({
                "iss":self.url,"aud":AUDIENCE,"sub":"fixture-user",
                "client_id":"fixture-client","iat":now()-10,"exp":now()+240,
                "roles":[ROLE]
            }),
            &self.signing,
        )
        .unwrap()
    }
}
impl Drop for Issuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct HandState {
    name: &'static str,
    serial: AtomicUsize,
    active: Mutex<HashSet<String>>,
    tool_calls: AtomicUsize,
}

fn assert_private_hand_headers(headers: &HeaderMap) {
    for private in [header::AUTHORIZATION, header::COOKIE, header::ORIGIN] {
        assert!(
            !headers.contains_key(private),
            "public caller header reached Hand"
        );
    }
    assert!(headers.contains_key(header::HOST));
}

fn session_header(headers: &HeaderMap) -> Option<String> {
    headers
        .get(SESSION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

fn delete_hand_session(state: &HandState, session: Option<String>) -> Response {
    if let Some(session) = session
        && state.active.lock().unwrap().remove(&session)
    {
        return StatusCode::OK.into_response();
    }
    StatusCode::NOT_FOUND.into_response()
}

fn initialize_hand(state: &HandState, input: &Value) -> Response {
    let id = state.serial.fetch_add(1, Ordering::SeqCst);
    let session = format!("fixture-{}-{id}", state.name.replace(' ', "-"));
    state.active.lock().unwrap().insert(session.clone());
    let body = json!({
        "jsonrpc":"2.0","id":input["id"],
        "result":{"protocolVersion":input["params"]["protocolVersion"],
            "capabilities":{"tools":{},"resources":{},"prompts":{}},
            "serverInfo":{"name":state.name,"version":"1"}}
    });
    Response::builder()
        .status(200)
        .header("content-type", "application/json")
        .header(SESSION, session)
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn synthetic_number_addition(state: &HandState, input: &Value) -> Value {
    state.tool_calls.fetch_add(1, Ordering::SeqCst);
    let left = input["params"]["arguments"]["left"].as_i64().unwrap();
    let right = input["params"]["arguments"]["right"].as_i64().unwrap();
    json!({
        "content":[{"type":"text","text":(left+right).to_string()}],
        "structuredContent":{"result":left+right},"isError":false
    })
}

fn synthetic_tool_result(state: &HandState, input: &Value) -> Result<Value, Box<Response>> {
    match input["params"]["name"].as_str() {
        Some("identify_fixture") => Ok(json!({
            "content":[{"type":"text","text":state.name}],
            "structuredContent":{"provider":state.name},"isError":false
        })),
        Some("add_numbers") => Ok(synthetic_number_addition(state, input)),
        _ => Err(Box::new(
            Json(json!({
                "jsonrpc":"2.0","id":input["id"],
                "error":{"code":-32602,"message":"Unknown synthetic tool"}
            }))
            .into_response(),
        )),
    }
}

fn synthetic_prompt(state: &HandState) -> Value {
    json!({
        "description":format!("Prompt from {}",state.name),
        "messages":[{
            "role":"user","content":{"type":"text","text":state.name}
        }]
    })
}

fn synthetic_resource(state: &HandState) -> Value {
    json!({"contents":[{
        "uri":"fixture://marker","mimeType":"text/plain",
        "text":format!("Resource from {}",state.name)
    }]})
}

fn synthetic_result(
    state: &HandState,
    input: &Value,
    method: &str,
) -> Result<Value, Box<Response>> {
    Ok(match method {
        "tools/list" => json!({"tools":[
            {"name":"identify_fixture","inputSchema":{"type":"object"}},
            {"name":"add_numbers","inputSchema":{"type":"object"}}
        ]}),
        "tools/call" => return synthetic_tool_result(state, input),
        "resources/list" => json!({"resources":[
            {"uri":"fixture://marker","name":"Fixture marker"}
        ]}),
        "resources/read" => synthetic_resource(state),
        "prompts/list" => json!({"prompts":[{
            "name":"fixture_prompt","description":"Synthetic prompt"
        }]}),
        "prompts/get" => synthetic_prompt(state),
        other => panic!("unsupported synthetic MCP method {other}"),
    })
}

fn synthetic_rpc_response(input: &Value, result: Value) -> Response {
    Json(json!({"jsonrpc":"2.0","id":input["id"],"result":result})).into_response()
}

async fn hand_post(state: &HandState, req: Request<Body>, session: Option<String>) -> Response {
    let bytes = to_bytes(req.into_body(), 65536).await.unwrap();
    let input: Value = serde_json::from_slice(&bytes).unwrap();
    let method = input["method"].as_str().unwrap_or("");
    if method == "initialize" {
        assert!(session.is_none());
        return initialize_hand(state, &input);
    }
    if !session.is_some_and(|s| state.active.lock().unwrap().contains(&s)) {
        return StatusCode::NOT_FOUND.into_response();
    }
    if method == "notifications/initialized" {
        return StatusCode::ACCEPTED.into_response();
    }
    match synthetic_result(state, &input, method) {
        Ok(result) => synthetic_rpc_response(&input, result),
        Err(response) => *response,
    }
}

async fn mcp(State(state): State<Arc<HandState>>, req: Request<Body>) -> Response {
    assert_private_hand_headers(req.headers());
    let session = session_header(req.headers());
    if req.method() == Method::DELETE {
        return delete_hand_session(&state, session);
    }
    assert_eq!(req.method(), Method::POST);
    hand_post(&state, req, session).await
}

struct Hand {
    origin: String,
    state: Arc<HandState>,
    task: JoinHandle<()>,
}
impl Hand {
    async fn start(name: &'static str) -> Self {
        Self::with_routes(name, Router::new()).await
    }

    async fn with_routes(name: &'static str, extra: Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(HandState {
            name,
            serial: AtomicUsize::new(0),
            active: Mutex::new(HashSet::new()),
            tool_calls: AtomicUsize::new(0),
        });
        let app = Router::new()
            .route("/mcp", any(mcp))
            .with_state(state.clone())
            .merge(extra);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            origin,
            state,
            task,
        }
    }
}
impl Drop for Hand {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn gateway_test_home(port: u16) -> PathBuf {
    std::env::temp_dir().join(format!(
        "briareus-mcp-sessions-{}-{port}",
        std::process::id()
    ))
}

fn gateway_targets(github: &Hand, signoz: &Hand, appium: Option<&str>) -> Value {
    let mut targets = json!({"github":github.origin,"signoz":signoz.origin});
    if let Some(origin) = appium {
        targets["appium"] = json!(origin);
    }
    targets
}

fn gateway_variables(
    issuer: &Issuer,
    targets: Value,
    port: u16,
    home: &Path,
) -> Vec<(&'static str, String)> {
    vec![
        ("GATEWAY_TEST_MODE", "true".to_owned()),
        ("BIND_HOST", "127.0.0.1".to_owned()),
        ("PORT", port.to_string()),
        ("BRIAREUS_NODE_ID", ROLE.to_owned()),
        ("DEPLOYMENT_ENVIRONMENT", "test".to_owned()),
        ("HOME", home.to_string_lossy().to_string()),
        ("CONTROL_PANEL_URL", "http://127.0.0.1:1".to_owned()),
        ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1".to_owned()),
        ("OIDC_ISSUER_URL", issuer.url.clone()),
        ("OIDC_AUDIENCE", AUDIENCE.to_owned()),
        ("SERVICE_URL_GATEWAY", "https://briareus.example".to_owned()),
        ("OIDC_TOKEN_VERIFICATION", "jwt".to_owned()),
        ("OIDC_ROLES_ORGANIZATION_ID", String::new()),
        ("OIDC_JWT_ALGORITHMS", "RS256".to_owned()),
        ("GATEWAY_TEST_TARGETS_JSON", targets.to_string()),
    ]
}

fn spawn_test_gateway(vars: Vec<(&'static str, String)>) -> Child {
    Command::new(env!("CARGO_BIN_EXE_briareus-gateway"))
        .env_clear()
        .envs(vars)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("built Gateway binary")
}

fn gateway_test_http() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}

struct RpcInvocation<'a> {
    id: i64,
    method: &'a str,
    params: Value,
}

impl<'a> RpcInvocation<'a> {
    fn new(id: i64, method: &'a str, params: Value) -> Self {
        Self { id, method, params }
    }
}

struct Gateway {
    process: Child,
    home: PathBuf,
    origin: String,
    http: Client,
}
impl Gateway {
    async fn start(issuer: &Issuer, github: &Hand, signoz: &Hand) -> Self {
        Self::start_with_appium(issuer, github, signoz, None).await
    }

    async fn healthy(&self) -> bool {
        self.http
            .get(format!("{}/health", self.origin))
            .header(header::HOST, HOST)
            .send()
            .await
            .is_ok_and(|response| response.status() == StatusCode::OK)
    }

    async fn wait_ready(&mut self) {
        let start = Instant::now();
        loop {
            assert!(
                self.process.try_wait().unwrap().is_none(),
                "Gateway exited before readiness"
            );
            if self.healthy().await {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "Gateway readiness deadline"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn start_with_appium(
        issuer: &Issuer,
        github: &Hand,
        signoz: &Hand,
        appium: Option<&str>,
    ) -> Self {
        let port = unused_port();
        let home = gateway_test_home(port);
        fs::create_dir_all(&home).unwrap();
        let targets = gateway_targets(github, signoz, appium);
        let vars = gateway_variables(issuer, targets, port, &home);
        let mut gateway = Self {
            process: spawn_test_gateway(vars),
            home,
            origin: format!("http://127.0.0.1:{port}"),
            http: gateway_test_http(),
        };
        gateway.wait_ready().await;
        gateway
    }

    fn request_builder(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}{path}", self.origin))
            .header(header::HOST, HOST)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header(header::CONTENT_TYPE, "application/json")
            .header("mcp-protocol-version", "2025-03-26")
    }

    async fn request(
        &self,
        path: &str,
        bearer: Option<&str>,
        session: Option<&str>,
        call: RpcInvocation<'_>,
    ) -> reqwest::Response {
        let mut request = self.request_builder(path);
        if let Some(token) = bearer {
            request = request.bearer_auth(token);
        }
        if let Some(session) = session {
            request = request.header(SESSION, session);
        }
        request
            .json(&json!({
                "jsonrpc":"2.0","id":call.id,"method":call.method,"params":call.params
            }))
            .send()
            .await
            .unwrap()
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[path = "native_mcp_sessions/appium.rs"]
mod appium;
#[path = "native_mcp_sessions/live.rs"]
mod live;
#[path = "native_mcp_sessions/peer.rs"]
mod peer;
