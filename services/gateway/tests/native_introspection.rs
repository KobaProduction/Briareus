//! RFC 7662 bearer introspection against a real Gateway, an independently
//! verified RSA machine-client assertion and disposable local HTTP fixtures.
//! No Python, production identity service, real user tokens or Docker.
use axum::{
    Json, Router,
    extract::{Form, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::future::join_all;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use reqwest::Client;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    fs,
    net::TcpListener as StdListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinHandle};

const MACHINE_CLIENT: &str = "fixture-machine";
const MACHINE_KEY_ID: &str = "fixture-machine-key";
const AUDIENCE: &str = "fixture-project";
const NODE_ROLE: &str = "tambov";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn override_fields(source: &Value, changes: Value) -> Value {
    let mut result = source.clone();
    for (key, value) in changes.as_object().expect("object overrides") {
        result[key] = value.clone();
    }
    result
}

struct TestMachineKey {
    pem: String,
    decoding: Arc<DecodingKey>,
}

// Both independent issuer fixtures reuse one in-memory synthetic key: RSA key
// generation is CPU-bound, and running separate generators concurrently could
// starve the bounded loopback HTTP test clients. Each issuer and JWT JTI remains
// independently validated; the test key is never written to disk.
fn test_machine_key() -> &'static TestMachineKey {
    static KEY: OnceLock<TestMachineKey> = OnceLock::new();
    KEY.get_or_init(|| {
        let private = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let pem = private.to_pkcs1_pem(rsa::pkcs1::LineEnding::LF).unwrap();
        let public = private.to_public_key();
        let decoding = DecodingKey::from_rsa_components(
            &URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),
            &URL_SAFE_NO_PAD.encode(public.e().to_bytes_be()),
        )
        .unwrap();
        TestMachineKey {
            pem: pem.to_string(),
            decoding: Arc::new(decoding),
        }
    })
}

#[derive(Default)]
struct IssuerRecords {
    replies: Mutex<HashMap<String, Value>>,
    accepted_assertions: Mutex<HashSet<String>>,
    introspections: AtomicUsize,
}
struct IssuerState {
    origin: String,
    public_key: Arc<DecodingKey>,
    records: Arc<IssuerRecords>,
    delay: Duration,
}
async fn metadata(State(state): State<Arc<IssuerState>>) -> Json<Value> {
    let issuer = &state.origin;
    Json(json!({
        "issuer": issuer,
        "jwks_uri": format!("{issuer}/keys"),
        "introspection_endpoint": format!("{issuer}/introspect"),
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["RS256"],
        "token_endpoint_auth_methods_supported": ["none", "private_key_jwt"],
        "code_challenge_methods_supported": ["S256"]
    }))
}
async fn introspect(
    State(state): State<Arc<IssuerState>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    if !valid_client_assertion(&state, &headers, &form) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    state.records.introspections.fetch_add(1, Ordering::SeqCst);
    if !state.delay.is_zero() {
        tokio::time::sleep(state.delay).await;
    }
    let response = form
        .get("token")
        .and_then(|token| state.records.replies.lock().unwrap().get(token).cloned());
    Json(response.unwrap_or_else(|| json!({"active":false}))).into_response()
}

fn valid_client_assertion(
    state: &IssuerState,
    headers: &HeaderMap,
    form: &HashMap<String, String>,
) -> bool {
    if headers.contains_key(header::AUTHORIZATION)
        || form.get("client_assertion_type").map(String::as_str)
            != Some("urn:ietf:params:oauth:client-assertion-type:jwt-bearer")
        || form.get("token_type_hint").map(String::as_str) != Some("access_token")
    {
        return false;
    }
    let Some(assertion) = form.get("client_assertion") else {
        return false;
    };
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[MACHINE_CLIENT]);
    validation.set_audience(&[state.origin.as_str()]);
    decode::<Value>(assertion, &state.public_key, &validation)
        .is_ok_and(|token| accept_verified_claims(state, token))
}

fn accept_verified_claims(state: &IssuerState, token: jsonwebtoken::TokenData<Value>) -> bool {
    let claims = token.claims;
    let issued = claims["iat"].as_u64();
    let expires = claims["exp"].as_u64();
    let Some(jti) = claims["jti"].as_str().filter(|value| !value.is_empty()) else {
        return false;
    };
    token.header.kid.as_deref() == Some(MACHINE_KEY_ID)
        && claims["sub"] == MACHINE_CLIENT
        && issued.is_some_and(|iat| iat <= now())
        && issued.and_then(|iat| iat.checked_add(60)) == expires
        && state
            .records
            .accepted_assertions
            .lock()
            .unwrap()
            .insert(jti.to_string())
}

fn machine_credential(key: &TestMachineKey) -> String {
    json!({
        "type":"application", "clientId":MACHINE_CLIENT,
        "keyId":MACHINE_KEY_ID, "appId":"fixture-machine-app", "key":key.pem.as_str()
    })
    .to_string()
}

async fn serve_issuer(listener: TcpListener, state: Arc<IssuerState>) {
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(metadata))
        .route("/introspect", post(introspect))
        .with_state(state);
    axum::serve(listener, app).await.unwrap();
}

struct Issuer {
    origin: String,
    machine_credential: String,
    records: Arc<IssuerRecords>,
    task: JoinHandle<()>,
}
impl Issuer {
    async fn start(delay: Duration) -> Self {
        let key = test_machine_key();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let machine_credential = machine_credential(key);
        let records = Arc::new(IssuerRecords::default());
        let state = Arc::new(IssuerState {
            origin: origin.clone(),
            public_key: Arc::clone(&key.decoding),
            records: Arc::clone(&records),
            delay,
        });
        let task = tokio::spawn(serve_issuer(listener, state));
        Self {
            origin,
            machine_credential,
            records,
            task,
        }
    }

    fn set(&self, token: &str, value: Value) {
        self.records
            .replies
            .lock()
            .unwrap()
            .insert(token.to_string(), value);
    }
    fn verified_requests(&self) -> usize {
        self.records.introspections.load(Ordering::SeqCst)
    }
    fn unique_jtis(&self) -> usize {
        self.records.accepted_assertions.lock().unwrap().len()
    }
}
impl Drop for Issuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn mcp_provider(Json(call): Json<Value>) -> Json<Value> {
    Json(json!({
        "jsonrpc":"2.0",
        "id":call["id"],
        "result": {
            "protocolVersion":"2025-03-26",
            "capabilities":{},
            "serverInfo":{"name":"Introspection Synthetic","version":"1"}
        }
    }))
}
struct Provider {
    origin: String,
    task: JoinHandle<()>,
}
impl Provider {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route("/mcp", post(mcp_provider));
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { origin, task }
    }
}
impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn unused_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}
fn fixture_client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}

async fn gateway_is_ready(client: &Client, base: &str) -> bool {
    client
        .get(format!("{base}/health"))
        .send()
        .await
        .is_ok_and(|response| response.status() == StatusCode::OK)
}

fn spawn_gateway(
    issuer: &Issuer,
    provider: &Provider,
    organization: &str,
    home: &std::path::Path,
    port: u16,
) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-gateway"));
    command.env_clear().envs(base_gateway_env(home, port));
    command
        .envs(issuer_gateway_env(issuer, provider, organization))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("built Gateway binary")
}

fn base_gateway_env(home: &std::path::Path, port: u16) -> [(&'static str, String); 8] {
    [
        ("GATEWAY_TEST_MODE", "true".into()),
        ("BIND_HOST", "127.0.0.1".into()),
        ("PORT", port.to_string()),
        ("BRIAREUS_NODE_ID", NODE_ROLE.into()),
        ("DEPLOYMENT_ENVIRONMENT", "test".into()),
        ("HOME", home.to_string_lossy().to_string()),
        ("CONTROL_PANEL_URL", "http://127.0.0.1:1".into()),
        ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1".into()),
    ]
}

fn issuer_gateway_env(
    issuer: &Issuer,
    provider: &Provider,
    organization: &str,
) -> [(&'static str, String); 7] {
    [
        ("OIDC_ISSUER_URL", issuer.origin.clone()),
        ("OIDC_AUDIENCE", AUDIENCE.into()),
        ("SERVICE_URL_GATEWAY", "https://briareus.example".into()),
        ("OIDC_TOKEN_VERIFICATION", "introspection".into()),
        ("OIDC_ROLES_ORGANIZATION_ID", organization.into()),
        (
            "MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL",
            issuer.machine_credential.clone(),
        ),
        (
            "GATEWAY_TEST_TARGETS_JSON",
            json!({"signoz":provider.origin}).to_string(),
        ),
    ]
}

struct Gateway {
    process: Child,
    home: PathBuf,
    base: String,
    http: Client,
}
impl Gateway {
    async fn start(issuer: &Issuer, provider: &Provider, organization: &str) -> Self {
        let port = unused_port();
        let base = format!("http://127.0.0.1:{port}");
        let home = std::env::temp_dir().join(format!(
            "briareus-introspect-gateway-{}-{port}",
            std::process::id()
        ));
        fs::create_dir_all(&home).unwrap();
        let process = spawn_gateway(issuer, provider, organization, &home, port);
        let http = fixture_client();
        let mut gateway = Self {
            process,
            home,
            base,
            http,
        };
        gateway.wait_until_ready().await;
        gateway
    }

    async fn wait_until_ready(&mut self) {
        let start = Instant::now();
        loop {
            assert!(
                self.process.try_wait().unwrap().is_none(),
                "Gateway exited before OIDC fixture readiness"
            );
            if gateway_is_ready(&self.http, &self.base).await {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "Gateway OIDC fixture did not become healthy"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    async fn initialize(&self, token: &str, id: usize) -> StatusCode {
        self.http
            .post(format!("{}/observability/signoz/mcp", self.base))
            .header(header::HOST, "briareus.example")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::ACCEPT, "application/json, text/event-stream")
            .json(
                &json!({"jsonrpc":"2.0","id":id,"method":"initialize","params":{
                    "protocolVersion":"2025-03-26", "capabilities":{},
                    "clientInfo":{"name":"fixture", "version":"1"}
                }}),
            )
            .send()
            .await
            .expect("Gateway introspection authorization request")
            .status()
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        let _ = fs::remove_dir_all(&self.home);
    }
}

#[tokio::test]
async fn concurrent_same_opaque_token_shares_single_machine_assertion_and_issuer_exchange() {
    let issuer = Issuer::start(Duration::from_millis(200)).await;
    let provider = Provider::start().await;
    let valid = override_fields(&valid_reply(&issuer), role_fields("", NODE_ROLE));
    issuer.set("concurrent-token", valid);
    let gateway = Gateway::start(&issuer, &provider, "").await;
    let requests = (0..8).map(|id| gateway.initialize("concurrent-token", id));
    assert_all_authorized(&join_all(requests).await);
    assert_single_flight(&issuer);
    assert_eq!(
        gateway.initialize("concurrent-token", 10).await,
        StatusCode::OK
    );
    assert_eq!(
        issuer.verified_requests(),
        1,
        "cached valid principal avoids issuer round-trip"
    );
}

fn valid_reply(issuer: &Issuer) -> Value {
    json!({
        "active":true,"iss":issuer.origin,"aud":AUDIENCE,
        "sub":"fixture-user", "client_id":"fixture-client",
        "exp":now()+180, "iat":now()-5
    })
}

fn assert_all_authorized(statuses: &[StatusCode]) {
    assert!(
        statuses.iter().all(|status| *status == StatusCode::OK),
        "unexpected concurrent statuses: {statuses:?}"
    );
}

fn assert_single_flight(issuer: &Issuer) {
    assert_eq!(
        issuer.verified_requests(),
        1,
        "single-flight cold issuer introspection"
    );
    assert_eq!(
        issuer.unique_jtis(),
        1,
        "only one fresh signed machine assertion was sent"
    );
}

#[tokio::test]
async fn issuer_audience_node_roles_expiry_and_azp_fail_closed_for_both_supported_role_formats() {
    let issuer = Issuer::start(Duration::ZERO).await;
    let provider = Provider::start().await;
    for (mode, organization) in [("list", ""), ("organization_grants", "fixture-org")] {
        assert_role_format(&issuer, &provider, mode, organization).await;
    }
    assert_eq!(
        issuer.verified_requests(),
        20,
        "each distinct opaque token has one independently validated RFC 7523 assertion"
    );
    assert_eq!(
        issuer.unique_jtis(),
        20,
        "machine JTI non-replay across independent token requests"
    );
}

fn role_fields(organization: &str, list_role: &str) -> Value {
    if organization.is_empty() {
        return json!({"roles":[list_role]});
    }
    let role_key = format!("urn:zitadel:iam:org:project:{AUDIENCE}:roles");
    json!({role_key:{NODE_ROLE:{organization:AUDIENCE}}})
}

type TokenScenario = (&'static str, Value, bool);

fn token_scenarios(issuer: &Issuer, organization: &str) -> Vec<TokenScenario> {
    let base = override_fields(&valid_reply(issuer), role_fields(organization, NODE_ROLE));
    let mut variants = overridden_cases(&base);
    let mut cases = vec![("valid", base.clone(), true)];
    cases.extend(variants.by_ref().take(2));
    cases.push(("wrong_role", wrong_role_reply(&base, organization), false));
    cases.extend(variants);
    let mut no_client = base.clone();
    no_client.as_object_mut().unwrap().remove("client_id");
    cases.extend([
        ("no_client", no_client, false),
        ("inactive", json!({"active":false}), false),
    ]);
    cases
}

fn wrong_role_reply(base: &Value, organization: &str) -> Value {
    let wrong_org = if organization.is_empty() {
        ""
    } else {
        "wrong-org"
    };
    override_fields(base, role_fields(wrong_org, "other-node"))
}

fn overridden_cases(base: &Value) -> impl Iterator<Item = TokenScenario> + '_ {
    [
        ("wrong_audience", json!({"aud":"not-project"})),
        ("wrong_issuer", json!({"iss":"https://other.example"})),
        ("expired", json!({"exp":now()-5})),
        ("future_nbf", json!({"nbf":now()+60})),
        ("future_iat", json!({"iat":now()+60})),
        ("wrong_azp", json!({"azp":"another-client"})),
    ]
    .into_iter()
    .map(|(name, fields)| (name, override_fields(base, fields), false))
}

async fn assert_role_format(issuer: &Issuer, provider: &Provider, mode: &str, organization: &str) {
    let scenarios = token_scenarios(issuer, organization);
    for (label, payload, _) in &scenarios {
        issuer.set(&format!("opaque-{mode}-{label}"), payload.clone());
    }
    let gateway = Gateway::start(issuer, provider, organization).await;
    assert_token_statuses(&gateway, mode, &scenarios).await;
    let valid = gateway
        .initialize(&format!("opaque-{mode}-valid"), 20)
        .await;
    assert_eq!(valid, StatusCode::OK);
}

async fn assert_token_statuses(gateway: &Gateway, mode: &str, scenarios: &[TokenScenario]) {
    for (id, (name, _, is_valid)) in scenarios.iter().enumerate() {
        let status = gateway
            .initialize(&format!("opaque-{mode}-{name}"), id)
            .await;
        assert_eq!(
            status == StatusCode::OK,
            *is_valid,
            "role format {mode}, scenario {name}: status={status}"
        );
    }
}
