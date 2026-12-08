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
    let Some(assertion) = form.get("client_assertion") else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if headers.contains_key(header::AUTHORIZATION)
        || form.get("client_assertion_type").map(String::as_str)
            != Some("urn:ietf:params:oauth:client-assertion-type:jwt-bearer")
        || form.get("token_type_hint").map(String::as_str) != Some("access_token")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&[MACHINE_CLIENT]);
    validation.set_audience(&[state.origin.as_str()]);
    let Ok(decoded) = decode::<Value>(assertion, &state.public_key, &validation) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let claims = decoded.claims;
    let issued = claims["iat"].as_u64();
    let expires = claims["exp"].as_u64();
    let Some(jti) = claims["jti"].as_str().filter(|value| !value.is_empty()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    if decoded.header.kid.as_deref() != Some(MACHINE_KEY_ID)
        || claims["sub"] != MACHINE_CLIENT
        || issued.is_none_or(|iat| iat > now())
        || issued.and_then(|iat| iat.checked_add(60)) != expires
        || !state
            .records
            .accepted_assertions
            .lock()
            .unwrap()
            .insert(jti.to_string())
    {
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
        let machine_credential = json!({
            "type":"application", "clientId":MACHINE_CLIENT,
            "keyId":MACHINE_KEY_ID, "appId":"fixture-machine-app", "key":key.pem.as_str()
        })
        .to_string();
        let records = Arc::new(IssuerRecords::default());
        let state = Arc::new(IssuerState {
            origin: origin.clone(),
            public_key: Arc::clone(&key.decoding),
            records: Arc::clone(&records),
            delay,
        });
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(metadata))
            .route("/introspect", post(introspect))
            .with_state(state);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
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
        let vars = [
            ("GATEWAY_TEST_MODE", "true".to_string()),
            ("BIND_HOST", "127.0.0.1".to_string()),
            ("PORT", port.to_string()),
            ("BRIAREUS_NODE_ID", NODE_ROLE.to_string()),
            ("DEPLOYMENT_ENVIRONMENT", "test".to_string()),
            ("HOME", home.to_string_lossy().to_string()),
            ("CONTROL_PANEL_URL", "http://127.0.0.1:1".to_string()),
            ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1".to_string()),
            ("OIDC_ISSUER_URL", issuer.origin.clone()),
            ("OIDC_AUDIENCE", AUDIENCE.to_string()),
            (
                "SERVICE_URL_GATEWAY",
                "https://briareus.example".to_string(),
            ),
            ("OIDC_TOKEN_VERIFICATION", "introspection".to_string()),
            ("OIDC_ROLES_ORGANIZATION_ID", organization.to_string()),
            (
                "MACHINE_OAUTH_CLIENT_JWT_CREDENTIAL",
                issuer.machine_credential.clone(),
            ),
            (
                "GATEWAY_TEST_TARGETS_JSON",
                json!({"signoz":provider.origin}).to_string(),
            ),
        ];
        let process = Command::new(env!("CARGO_BIN_EXE_briareus-gateway"))
            .env_clear()
            .envs(vars)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("built Gateway binary");
        let http = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap();
        let mut gateway = Self {
            process,
            home,
            base,
            http,
        };
        let start = Instant::now();
        loop {
            assert!(
                gateway.process.try_wait().unwrap().is_none(),
                "Gateway exited before OIDC fixture readiness"
            );
            if let Ok(resp) = gateway
                .http
                .get(format!("{}/health", gateway.base))
                .send()
                .await
                && resp.status() == StatusCode::OK
            {
                return gateway;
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
    let valid = json!({
        "active":true,"iss":issuer.origin,"aud":AUDIENCE,
        "sub":"fixture-user", "client_id":"fixture-client",
        "exp":now()+180, "iat":now()-5,"roles":[NODE_ROLE]
    });
    issuer.set("concurrent-token", valid);
    let gateway = Gateway::start(&issuer, &provider, "").await;
    let requests = (0..8).map(|id| gateway.initialize("concurrent-token", id));
    let statuses = join_all(requests).await;
    assert!(
        statuses.iter().all(|status| *status == StatusCode::OK),
        "unexpected concurrent statuses: {statuses:?}"
    );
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

#[tokio::test]
async fn issuer_audience_node_roles_expiry_and_azp_fail_closed_for_both_supported_role_formats() {
    let issuer = Issuer::start(Duration::ZERO).await;
    let provider = Provider::start().await;
    for (mode, organization) in [("list", ""), ("organization_grants", "fixture-org")] {
        let role_key = format!("urn:zitadel:iam:org:project:{AUDIENCE}:roles");
        let role = if organization.is_empty() {
            json!({"roles":[NODE_ROLE]})
        } else {
            let mut grants = serde_json::Map::new();
            grants.insert(organization.to_string(), json!(AUDIENCE));
            let mut roles = serde_json::Map::new();
            roles.insert(NODE_ROLE.into(), Value::Object(grants));
            let mut fields = serde_json::Map::new();
            fields.insert(role_key.clone(), Value::Object(roles));
            Value::Object(fields)
        };
        let wrong_role = if organization.is_empty() {
            json!({"roles":["other-node"]})
        } else {
            let mut grants = serde_json::Map::new();
            grants.insert("wrong-org".into(), json!(AUDIENCE));
            let mut roles = serde_json::Map::new();
            roles.insert(NODE_ROLE.into(), Value::Object(grants));
            let mut fields = serde_json::Map::new();
            fields.insert(role_key, Value::Object(roles));
            Value::Object(fields)
        };
        let mut base = json!({
            "active":true,"iss":issuer.origin,"aud":AUDIENCE,
            "sub":"fixture-user", "client_id":"fixture-client",
            "exp":now()+180,"iat":now()-5
        });
        for (key, value) in role.as_object().unwrap() {
            base[key] = value.clone();
        }
        let mut bad_role = base.clone();
        for (key, value) in wrong_role.as_object().unwrap() {
            bad_role[key] = value.clone();
        }
        let mut no_client = base.clone();
        no_client.as_object_mut().unwrap().remove("client_id");
        let scenarios = [
            ("valid", base.clone(), true),
            (
                "wrong_audience",
                override_fields(&base, json!({"aud":"not-project"})),
                false,
            ),
            (
                "wrong_issuer",
                override_fields(&base, json!({"iss":"https://other.example"})),
                false,
            ),
            ("wrong_role", bad_role, false),
            (
                "expired",
                override_fields(&base, json!({"exp":now()-5})),
                false,
            ),
            (
                "future_nbf",
                override_fields(&base, json!({"nbf":now()+60})),
                false,
            ),
            (
                "future_iat",
                override_fields(&base, json!({"iat":now()+60})),
                false,
            ),
            (
                "wrong_azp",
                override_fields(&base, json!({"azp":"another-client"})),
                false,
            ),
            ("no_client", no_client, false),
            ("inactive", json!({"active":false}), false),
        ];
        for (label, payload, _) in &scenarios {
            issuer.set(&format!("opaque-{mode}-{label}"), payload.clone());
        }
        let gateway = Gateway::start(&issuer, &provider, organization).await;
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
        assert_eq!(
            gateway
                .initialize(&format!("opaque-{mode}-valid"), 20)
                .await,
            StatusCode::OK
        );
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
