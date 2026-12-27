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
            .with_state(state.clone());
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

struct HandRoute<'a> {
    path: &'static str,
    name: &'static str,
    state: &'a HandState,
}

async fn hand_initialize_request(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
) -> reqwest::Response {
    gateway
        .request(
            route.path,
            Some(token),
            None,
            RpcInvocation::new(
                1,
                "initialize",
                json!({
                    "protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"rust-native-session-fixture","version":"1"}
                }),
            ),
        )
        .await
}

async fn assert_hand_initialized_notification(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let response = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(2, "notifications/initialized", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

fn session_from_hand_response(response: &reqwest::Response) -> String {
    response
        .headers()
        .get(SESSION)
        .expect("session set by Hand")
        .to_str()
        .unwrap()
        .to_owned()
}

async fn initialize_hand_session(gateway: &Gateway, token: &str, route: &HandRoute<'_>) -> String {
    let response = hand_initialize_request(gateway, token, route).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "{} initialize",
        route.name
    );
    let session = session_from_hand_response(&response);
    assert_eq!(
        response.json::<Value>().await.unwrap()["result"]["serverInfo"]["name"],
        route.name,
    );
    assert_hand_initialized_notification(gateway, token, route, &session).await;
    session
}

fn listed_tool_names(body: &Value) -> Vec<&str> {
    body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect()
}

async fn assert_hand_catalog_list(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let response = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(3, "tools/list", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.json::<Value>().await.unwrap();
    assert_eq!(
        listed_tool_names(&body),
        ["identify_fixture", "add_numbers"]
    );
}

async fn assert_hand_identify(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let identified = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(
                4,
                "tools/call",
                json!({"name":"identify_fixture","arguments":{}}),
            ),
        )
        .await;
    assert_eq!(identified.status(), StatusCode::OK);
    assert_eq!(
        identified.json::<Value>().await.unwrap()["result"]["structuredContent"]["provider"],
        route.name,
    );
}

async fn assert_hand_tool_catalog(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    assert_hand_catalog_list(gateway, token, route, session).await;
    assert_hand_identify(gateway, token, route, session).await;
}

fn has_catalog_entry(body: &Value, key: &str, expected: &str) -> bool {
    body["result"][key].as_array().unwrap().iter().any(|entry| {
        entry["uri"].as_str() == Some(expected) || entry["name"].as_str() == Some(expected)
    })
}

async fn assert_hand_resource_and_prompt_lists(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    for (number, method, key, expected) in [
        (5, "resources/list", "resources", "fixture://marker"),
        (6, "prompts/list", "prompts", "fixture_prompt"),
    ] {
        let response = gateway
            .request(
                route.path,
                Some(token),
                Some(session),
                RpcInvocation::new(number, method, json!({})),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.json::<Value>().await.unwrap();
        assert!(has_catalog_entry(&body, key, expected));
    }
}

async fn assert_hand_resource_read(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let response = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(7, "resources/read", json!({"uri":"fixture://marker"})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let result = response.json::<Value>().await.unwrap()["result"].to_string();
    assert!(result.contains(route.name));
}

async fn assert_hand_prompt_get(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let response = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(
                8,
                "prompts/get",
                json!({"name":"fixture_prompt","arguments":{}}),
            ),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let result = response.json::<Value>().await.unwrap()["result"].to_string();
    assert!(result.contains(route.name));
}

async fn assert_hand_resources_and_prompts(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    assert_hand_resource_and_prompt_lists(gateway, token, route, session).await;
    assert_hand_resource_read(gateway, token, route, session).await;
    assert_hand_prompt_get(gateway, token, route, session).await;
}

async fn assert_parallel_results(route: &HandRoute<'_>, responses: Vec<reqwest::Response>) {
    for (id, response) in responses.into_iter().enumerate() {
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "parallel request {id} on {}",
            route.name
        );
        let body = response.json::<Value>().await.unwrap();
        assert_eq!(body["result"]["structuredContent"]["result"], id + 3);
    }
    assert_eq!(route.state.tool_calls.load(Ordering::SeqCst), 12);
}

async fn assert_parallel_hand_calls(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let calls = (0..12).map(|id| {
        gateway.request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(
                100 + id,
                "tools/call",
                json!({"name":"add_numbers","arguments":{"left":id,"right":3}}),
            ),
        )
    });
    assert_parallel_results(route, join_all(calls).await).await;
}

async fn assert_rpc_error(response: reqwest::Response) {
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .json::<Value>()
            .await
            .unwrap()
            .get("error")
            .is_some()
    );
}

async fn assert_unknown_tool_rejected(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    let invalid = gateway
        .request(
            route.path,
            Some(token),
            Some(session),
            RpcInvocation::new(
                250,
                "tools/call",
                json!({"name":"does_not_exist","arguments":{}}),
            ),
        )
        .await;
    assert_rpc_error(invalid).await;
}

async fn assert_bearer_rejected(
    gateway: &Gateway,
    route: &HandRoute<'_>,
    session: &str,
    bearer: Option<&str>,
    id: i64,
) {
    let response = gateway
        .request(
            route.path,
            bearer,
            Some(session),
            RpcInvocation::new(id, "tools/list", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

async fn assert_hand_rejections(
    gateway: &Gateway,
    token: &str,
    route: &HandRoute<'_>,
    session: &str,
) {
    assert_unknown_tool_rejected(gateway, token, route, session).await;
    assert_bearer_rejected(gateway, route, session, Some("invalid"), 251).await;
    assert_bearer_rejected(gateway, route, session, None, 252).await;
}

async fn exercise_authenticated_hand_route(gateway: &Gateway, token: &str, route: HandRoute<'_>) {
    let session = initialize_hand_session(gateway, token, &route).await;
    assert_hand_tool_catalog(gateway, token, &route, &session).await;
    assert_hand_resources_and_prompts(gateway, token, &route, &session).await;
    assert_parallel_hand_calls(gateway, token, &route, &session).await;
    assert_hand_rejections(gateway, token, &route, &session).await;
}

fn fixture_hand_routes<'a>(github: &'a Hand, signoz: &'a Hand) -> [HandRoute<'a>; 2] {
    [
        HandRoute {
            path: "/svc/github/mcp",
            name: "GitHub Synthetic",
            state: &github.state,
        },
        HandRoute {
            path: "/observability/signoz/mcp",
            name: "SigNoz Synthetic",
            state: &signoz.state,
        },
    ]
}

async fn assert_root_mcp_is_not_a_hand(gateway: &Gateway, token: &str) {
    let response = gateway
        .request(
            "/mcp",
            Some(token),
            None,
            RpcInvocation::new(900, "initialize", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn authenticated_frontend_sessions_relay_real_mcp_tools_resources_prompts_and_isolate_hands()
{
    let issuer = Issuer::start().await;
    let github = Hand::start("GitHub Synthetic").await;
    let signoz = Hand::start("SigNoz Synthetic").await;
    let gateway = Gateway::start(&issuer, &github, &signoz).await;
    let token = issuer.token();
    for route in fixture_hand_routes(&github, &signoz) {
        exercise_authenticated_hand_route(&gateway, &token, route).await;
    }
    assert_root_mcp_is_not_a_hand(&gateway, &token).await;
}

fn has_successful_audit_completion(
    records: &[Value],
    started_ids: &HashSet<u64>,
    tool: &str,
) -> bool {
    records.iter().any(|record| {
        record["event"] == "completed"
            && record["tool"] == tool
            && record["mcp_outcome"] == "succeeded"
            && record["id"]
                .as_u64()
                .is_some_and(|id| started_ids.contains(&id))
    })
}

fn synthetic_appium_profile(webdriver: &str) -> Value {
    json!({
        "id":"avd","platform":"android","server_url":webdriver,
        "device_id":"emulator-5554","device_name":"Android fixture",
        "app_id":"org.example.fixture","activity":".Main"
    })
}

async fn verify_appium_profile(
    client: &Client,
    origin: &str,
    token: &str,
    profile: &Value,
) -> String {
    let checked = client
        .post(format!("{origin}/internal/appium/profiles/verify"))
        .bearer_auth(token)
        .json(&json!({"revision":1,"profile":profile}))
        .send()
        .await
        .unwrap();
    assert_eq!(checked.status(), StatusCode::OK);
    let response: Value = checked.json().await.unwrap();
    response["proof"]
        .as_str()
        .expect("verified W3C proof")
        .to_owned()
}

async fn register_appium_fixture(client: &Client, origin: &str, webdriver: &str, token: &str) {
    let profile = synthetic_appium_profile(webdriver);
    let proof = verify_appium_profile(client, origin, token, &profile).await;
    let saved = client
        .put(format!("{origin}/internal/appium/profiles"))
        .bearer_auth(token)
        .json(&json!({
            "revision":1,"profiles":[profile],
            "verifications":[{"id":"avd","proof":proof}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(saved.json::<Value>().await.unwrap()["revision"], 2);
}

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn synthetic_webdriver_session(body: &Value) -> Value {
    let capabilities = &body["capabilities"]["alwaysMatch"];
    assert_eq!(capabilities["platformName"], "Android");
    assert_eq!(capabilities["appium:automationName"], "UiAutomator2");
    assert_eq!(capabilities["appium:udid"], "emulator-5554");
    assert!(capabilities.get("appium:app").is_none());
    json!({"sessionId":"fixture-1","capabilities":capabilities})
}

fn synthetic_webdriver_element(body: &Value) -> Value {
    assert_eq!(body["using"], "accessibility id");
    assert_eq!(body["value"], "open");
    json!({"element-6066-11e4-a52e-4f735466cecf":"button-1"})
}

fn synthetic_webdriver_result(method: Method, path: &str, body: &Value) -> Value {
    match (method, path) {
        (Method::POST, "/session") => synthetic_webdriver_session(body),
        (Method::GET, "/session/fixture-1/source") => {
            json!("<hierarchy><button text=\"Open\"/></hierarchy>")
        }
        (Method::GET, "/session/fixture-1/screenshot") => json!(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL+nAAAAABJRU5ErkJggg=="
        ),
        (Method::POST, "/session/fixture-1/element") => synthetic_webdriver_element(body),
        (Method::POST, "/session/fixture-1/element/button-1/click")
        | (Method::POST, "/session/fixture-1/back")
        | (Method::DELETE, "/session/fixture-1") => Value::Null,
        (method, path) => panic!("unexpected fixture WebDriver operation: {method} {path}"),
    }
}

async fn webdriver_request(
    State(calls): State<Arc<AtomicUsize>>,
    request: Request<Body>,
) -> Json<Value> {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let payload = to_bytes(request.into_body(), 8192).await.unwrap();
    let body: Value = if payload.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&payload).unwrap()
    };
    let value = synthetic_webdriver_result(method, &path, &body);
    calls.fetch_add(1, Ordering::SeqCst);
    Json(json!({"value":value}))
}

async fn start_webdriver_fixture() -> (String, Arc<AtomicUsize>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .fallback(any(webdriver_request))
        .with_state(calls.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (origin, calls, task)
}

fn appium_http_client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}

fn launch_appium_process(
    executable: &str,
    port: u16,
    reservations: &PathBuf,
    database: PathBuf,
    admin_token: &str,
) -> OwnedChild {
    OwnedChild(
        Command::new(executable)
            .env_clear()
            .env("PORT", port.to_string())
            .env("BIND_HOST", "127.0.0.1")
            .env("DEPLOYMENT_ENVIRONMENT", "test")
            .env("RUST_MCP_DISCOVERY_ENABLED", "false")
            .env("APPIUM_STATE_PATH", reservations)
            .env("APPIUM_DATABASE_BACKEND", "sqlite")
            .env("APPIUM_SQLITE_PATH", database)
            .env("BRIAREUS_SERVICE_TOKEN", admin_token)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("launch real Appium process with no Control Panel configuration"),
    )
}

async fn wait_for_appium(child: &mut OwnedChild, client: &Client, origin: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(
            child.0.try_wait().unwrap().is_none(),
            "Appium exited before readiness"
        );
        if let Ok(response) = client.get(format!("{origin}/health")).send().await
            && response.status() == StatusCode::OK
        {
            return;
        }
        assert!(Instant::now() < deadline, "Appium readiness deadline");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

fn appium_initialize_call() -> RpcInvocation<'static> {
    RpcInvocation::new(
        1,
        "initialize",
        json!({
            "protocolVersion":"2025-03-26","capabilities":{},
            "clientInfo":{"name":"native-appium-no-panel","version":"1"}
        }),
    )
}

async fn assert_appium_initialize(gateway: &Gateway, token: &str, path: &str) {
    let init = gateway
        .request(path, Some(token), None, appium_initialize_call())
        .await;
    assert_eq!(init.status(), StatusCode::OK);
    let response: Value = init.json().await.unwrap();
    assert_eq!(response["result"]["serverInfo"]["name"], "appium");
}

async fn assert_appium_tool_catalog(gateway: &Gateway, token: &str, path: &str) {
    let list = gateway
        .request(
            path,
            Some(token),
            None,
            RpcInvocation::new(2, "tools/list", json!({})),
        )
        .await;
    assert_eq!(list.status(), StatusCode::OK);
    let response: Value = list.json().await.unwrap();
    let tools = response["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 9);
    assert!(tools.iter().any(|tool| tool["name"] == "get_help"));
}

async fn assert_retired_appium_route(gateway: &Gateway, token: &str) {
    let response = gateway
        .request(
            "/mobile/appium/mcp",
            Some(token),
            None,
            RpcInvocation::new(
                12,
                "initialize",
                json!({
                    "protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"retired-route","version":"1"}
                }),
            ),
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

async fn assert_anonymous_appium_denied(gateway: &Gateway, path: &str) {
    let response = gateway
        .request(
            path,
            None,
            None,
            RpcInvocation::new(3, "tools/list", json!({})),
        )
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

async fn assert_appium_gateway_surface(gateway: &Gateway, token: &str, path: &str) {
    assert_appium_initialize(gateway, token, path).await;
    assert_appium_tool_catalog(gateway, token, path).await;
    assert_retired_appium_route(gateway, token).await;
    assert_anonymous_appium_denied(gateway, path).await;
}

struct AppiumToolCommand {
    id: i64,
    name: &'static str,
    arguments: Value,
}

impl AppiumToolCommand {
    fn new(id: i64, name: &'static str, arguments: Value) -> Self {
        Self {
            id,
            name,
            arguments,
        }
    }
}

async fn appium_tool_call(
    gateway: &Gateway,
    token: &str,
    path: &str,
    command: AppiumToolCommand,
) -> reqwest::Response {
    gateway
        .request(
            path,
            Some(token),
            None,
            RpcInvocation::new(
                command.id,
                "tools/call",
                json!({"name":command.name,"arguments":command.arguments}),
            ),
        )
        .await
}

async fn assert_appium_profiles(gateway: &Gateway, token: &str, path: &str) {
    let profiles = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(4, "list_mobile_profiles", json!({})),
    )
    .await;
    assert_eq!(profiles.status(), StatusCode::OK);
    let response: Value = profiles.json().await.unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["profiles"][0]["profile_id"],
        "avd"
    );
}

async fn create_mobile_lease(gateway: &Gateway, token: &str, path: &str) -> String {
    assert_appium_profiles(gateway, token, path).await;
    let created = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(5, "create_mobile_session", json!({"profile_id":"avd"})),
    )
    .await;
    assert_eq!(created.status(), StatusCode::OK);
    let response: Value = created.json().await.unwrap();
    assert_eq!(response["result"]["structuredContent"]["created"], true);
    response["result"]["structuredContent"]["lease_id"]
        .as_str()
        .expect("Appium session lease")
        .to_owned()
}

fn owned_mobile(lease: &str) -> Value {
    json!({"profile_id":"avd","lease_id":lease})
}

async fn assert_mobile_xml(gateway: &Gateway, token: &str, path: &str, lease: &str) {
    let xml = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(6, "get_mobile_ui", owned_mobile(lease)),
    )
    .await;
    assert_eq!(xml.status(), StatusCode::OK);
    let response: Value = xml.json().await.unwrap();
    assert!(
        response["result"]["structuredContent"]["xml"]
            .as_str()
            .unwrap()
            .contains("<hierarchy>")
    );
}

async fn assert_mobile_screenshot(gateway: &Gateway, token: &str, path: &str, lease: &str) {
    let image = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(7, "get_mobile_screenshot", owned_mobile(lease)),
    )
    .await;
    assert_eq!(image.status(), StatusCode::OK);
    let response: Value = image.json().await.unwrap();
    assert_eq!(response["result"]["content"][0]["mimeType"], "image/png");
}

fn mobile_find_arguments(lease: &str) -> Value {
    json!({
        "profile_id":"avd","lease_id":lease,
        "strategy":"accessibility id","selector":"open"
    })
}

async fn assert_mobile_find(gateway: &Gateway, token: &str, path: &str, lease: &str) -> String {
    let found = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(8, "find_mobile_element", mobile_find_arguments(lease)),
    )
    .await;
    assert_eq!(found.status(), StatusCode::OK);
    let response: Value = found.json().await.unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["elementId"],
        "button-1"
    );
    "button-1".into()
}

async fn assert_mobile_observation(
    gateway: &Gateway,
    token: &str,
    path: &str,
    lease: &str,
) -> String {
    assert_mobile_xml(gateway, token, path, lease).await;
    assert_mobile_screenshot(gateway, token, path, lease).await;
    assert_mobile_find(gateway, token, path, lease).await
}

async fn assert_mobile_tap(
    gateway: &Gateway,
    token: &str,
    path: &str,
    lease: &str,
    element_id: &str,
) {
    let tapped = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(
            9,
            "tap_mobile_element",
            json!({
                "profile_id":"avd","lease_id":lease,"element_id":element_id
            }),
        ),
    )
    .await;
    assert_eq!(tapped.status(), StatusCode::OK);
}

async fn assert_mobile_back(gateway: &Gateway, token: &str, path: &str, lease: &str) {
    let back = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(10, "mobile_back", owned_mobile(lease)),
    )
    .await;
    assert_eq!(back.status(), StatusCode::OK);
}

async fn assert_mobile_close(gateway: &Gateway, token: &str, path: &str, lease: &str) {
    let closed = appium_tool_call(
        gateway,
        token,
        path,
        AppiumToolCommand::new(11, "close_mobile_session", owned_mobile(lease)),
    )
    .await;
    assert_eq!(closed.status(), StatusCode::OK);
    let response: Value = closed.json().await.unwrap();
    assert_eq!(response["result"]["structuredContent"]["closed"], true);
}

async fn assert_mobile_controls(
    gateway: &Gateway,
    token: &str,
    path: &str,
    lease: &str,
    element_id: &str,
) {
    assert_mobile_tap(gateway, token, path, lease, element_id).await;
    assert_mobile_back(gateway, token, path, lease).await;
    assert_mobile_close(gateway, token, path, lease).await;
}

async fn exercise_mobile_session(gateway: &Gateway, token: &str, path: &str) {
    let lease = create_mobile_lease(gateway, token, path).await;
    let element = assert_mobile_observation(gateway, token, path, &lease).await;
    assert_mobile_controls(gateway, token, path, &lease, &element).await;
}

fn gateway_audit_path(gateway: &Gateway) -> PathBuf {
    gateway
        .home
        .join(".local/state/briareus/gateway/audit")
        .join(gateway.origin.rsplit(':').next().unwrap())
        .join("events.ndjson")
}

fn appium_audit_complete(audit: &str) -> bool {
    let records = audit
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let started_ids = records
        .iter()
        .filter(|entry| entry["event"] == "started" && entry["service"] == "appium")
        .filter_map(|entry| entry["id"].as_u64())
        .collect::<HashSet<_>>();
    // Completion omits principal/service; durable ID correlates the admitted call.
    !started_ids.is_empty()
        && ["close_mobile_session", "get_mobile_screenshot"]
            .iter()
            .all(|tool| has_successful_audit_completion(&records, &started_ids, tool))
}

async fn assert_appium_audit(gateway: &Gateway) {
    let record_path = gateway_audit_path(gateway);
    // Gateway completion follows response EOF; wait only for bounded durable visibility.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let audit = fs::read_to_string(&record_path).unwrap();
        if appium_audit_complete(&audit) {
            assert!(!audit.contains("fixture-1") && !audit.contains("button-1"));
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Appium audit was not complete: {audit}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn assert_appium_reservations_empty(path: &PathBuf) {
    assert!(
        fs::read_to_string(path)
            .unwrap()
            .contains("\"reserved\":[]"),
    );
}

async fn ready_appium_hand(
    executable: &str,
    webdriver_origin: &str,
    home: &tempfile::TempDir,
) -> (OwnedChild, String, PathBuf) {
    let reservations = home.path().join("reservations.json");
    let port = unused_port();
    let origin = format!("http://127.0.0.1:{port}");
    let token = "appium-fixture-management-token-0000000000000001";
    let mut child = launch_appium_process(
        executable,
        port,
        &reservations,
        home.path().join("profiles.sqlite"),
        token,
    );
    let client = appium_http_client();
    wait_for_appium(&mut child, &client, &origin).await;
    register_appium_fixture(&client, &origin, webdriver_origin, token).await;
    (child, origin, reservations)
}

async fn exercise_appium_gateway(
    appium_origin: &str,
    remote_calls: &Arc<AtomicUsize>,
    reservations: &PathBuf,
) {
    let issuer = Issuer::start().await;
    let github = Hand::start("GitHub Synthetic").await;
    let signoz = Hand::start("SigNoz Synthetic").await;
    // Both Control Panel origins remain unreachable; Gateway owns OAuth and audit.
    let gateway = Gateway::start_with_appium(&issuer, &github, &signoz, Some(appium_origin)).await;
    let token = issuer.token();
    let path = "/virtualization/appium/mcp";
    assert_appium_gateway_surface(&gateway, &token, path).await;
    exercise_mobile_session(&gateway, &token, path).await;
    assert_eq!(remote_calls.load(Ordering::SeqCst), 10);
    assert_appium_audit(&gateway).await;
    assert_appium_reservations_empty(reservations);
}

#[tokio::test]
#[ignore = "requires BRIAREUS_APPIUM_BIN built from the Appium owner"]
async fn authenticated_gateway_calls_real_appium_without_running_control_panel() {
    let executable = std::env::var("BRIAREUS_APPIUM_BIN")
        .expect("Set BRIAREUS_APPIUM_BIN to the validated native Appium Hand executable");
    let (webdriver_origin, remote_calls, webdriver_task) = start_webdriver_fixture().await;
    let home = tempfile::tempdir().unwrap();
    let (_appium_child, origin, reservations) =
        ready_appium_hand(&executable, &webdriver_origin, &home).await;
    exercise_appium_gateway(&origin, &remote_calls, &reservations).await;
    webdriver_task.abort();
}
