//! Executable Gateway OIDC contract against independent signed RSA, EC and Ed25519
//! loopback issuers. All keys and services are disposable; no production identity.
use aws_lc_rs::{
    rand::SystemRandom,
    signature::{
        ECDSA_P256_SHA256_FIXED_SIGNING, ECDSA_P384_SHA384_FIXED_SIGNING,
        ECDSA_P521_SHA512_FIXED_SIGNING, EcdsaKeyPair, EcdsaSigningAlgorithm, Ed25519KeyPair,
        KeyPair,
    },
};
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{Client, Response};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpListener as StdListener,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{Arc, RwLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{net::TcpListener, task::JoinHandle};

const PUBLIC_ORIGIN: &str = "https://briareus.example";
const PUBLIC_HOST: &str = "briareus.example";
const PRIVATE_HOST: &str = "gateway:8000";
const SERVICE_TOKEN: &str = "synthetic-private-service";
const AUDIENCE: &str = "fixture-project";
const ROLE: &str = "tambov";
const RESOURCE: &str = "/observability/signoz/mcp";
const ALGORITHMS: &[&str] = &[
    "RS256", "RS384", "RS512", "ES256", "ES384", "ES512", "EdDSA",
];

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
fn port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// The issuer and signer are independent of Gateway's verifier implementation.
enum Signer {
    Rsa(EncodingKey, Algorithm),
    Ec(EcdsaKeyPair, &'static str),
    Ed(Ed25519KeyPair),
}
struct TestKey {
    signer: Signer,
    public: Value,
    kid: String,
}
fn generate_rsa(alg: &str) -> (Signer, Value) {
    let private = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
    let encoding = EncodingKey::from_rsa_der(private.to_pkcs1_der().unwrap().as_bytes());
    let algo = match alg {
        "RS256" => Algorithm::RS256,
        "RS384" => Algorithm::RS384,
        _ => Algorithm::RS512,
    };
    let pubkey = private.to_public_key();
    (
        Signer::Rsa(encoding, algo),
        json!({
            "kty":"RSA", "n":URL_SAFE_NO_PAD.encode(pubkey.n().to_bytes_be()),
            "e":URL_SAFE_NO_PAD.encode(pubkey.e().to_bytes_be())
        }),
    )
}

fn generate_ec(alg: &'static str) -> (Signer, Value) {
    let (curve, name, size): (&'static EcdsaSigningAlgorithm, &str, usize) = match alg {
        "ES256" => (&ECDSA_P256_SHA256_FIXED_SIGNING, "P-256", 32),
        "ES384" => (&ECDSA_P384_SHA384_FIXED_SIGNING, "P-384", 48),
        _ => (&ECDSA_P521_SHA512_FIXED_SIGNING, "P-521", 66),
    };
    let signer = EcdsaKeyPair::generate(curve).unwrap();
    let point = signer.public_key().as_ref();
    assert_eq!(point.len(), 1 + 2 * size);
    let public = json!({
        "kty":"EC", "crv":name,
        "x":URL_SAFE_NO_PAD.encode(&point[1..size+1]),
        "y":URL_SAFE_NO_PAD.encode(&point[size+1..]),
    });
    (Signer::Ec(signer, alg), public)
}

fn generate_ed() -> (Signer, Value) {
    let signer = Ed25519KeyPair::generate().unwrap();
    let point = signer.public_key().as_ref();
    let public = json!({"kty":"OKP", "crv":"Ed25519", "x":URL_SAFE_NO_PAD.encode(point)});
    (Signer::Ed(signer), public)
}

impl TestKey {
    fn generate(alg: &'static str, kid: &str) -> Self {
        let (signer, mut public) = match alg {
            "RS256" | "RS384" | "RS512" => generate_rsa(alg),
            "ES256" | "ES384" | "ES512" => generate_ec(alg),
            "EdDSA" => generate_ed(),
            other => panic!("unsupported synthetic algorithm: {other}"),
        };
        public["kid"] = json!(kid);
        public["alg"] = json!(alg);
        public["use"] = json!("sig");
        public["key_ops"] = json!(["verify"]);
        Self {
            signer,
            public,
            kid: kid.to_owned(),
        }
    }
    fn sign(&self, claims: &Value) -> String {
        match &self.signer {
            Signer::Rsa(key, alg) => {
                let mut header = Header::new(*alg);
                header.kid = Some(self.kid.clone());
                encode(&header, claims, key).unwrap()
            }
            Signer::Ec(key, alg) => self.sign_raw(alg, claims, |input| {
                key.sign(&SystemRandom::new(), input)
                    .unwrap()
                    .as_ref()
                    .to_vec()
            }),
            Signer::Ed(key) => {
                self.sign_raw("EdDSA", claims, |input| key.sign(input).as_ref().to_vec())
            }
        }
    }
    fn sign_raw(&self, alg: &str, claims: &Value, sign: impl FnOnce(&[u8]) -> Vec<u8>) -> String {
        let header =
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({"alg":alg,"kid":self.kid})).unwrap());
        let body = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
        let input = format!("{header}.{body}");
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(sign(input.as_bytes())))
    }
}

struct IssuerState {
    url: String,
    jwks: RwLock<Value>,
    algorithm: &'static str,
}
async fn metadata(State(state): State<Arc<IssuerState>>) -> Json<Value> {
    let url = &state.url;
    Json(json!({
        "issuer":url,"jwks_uri":format!("{url}/keys"),
        "authorization_endpoint":format!("{url}/authorize"),
        "token_endpoint":format!("{url}/token"),
        "response_types_supported":["code"], "subject_types_supported":["public"],
        "id_token_signing_alg_values_supported":[state.algorithm],
        "token_endpoint_auth_methods_supported":["none", "private_key_jwt"],
        "code_challenge_methods_supported":["S256"],
    }))
}
async fn jwks(State(state): State<Arc<IssuerState>>) -> Json<Value> {
    Json(state.jwks.read().unwrap().clone())
}
struct Issuer {
    state: Arc<IssuerState>,
    key: TestKey,
    task: JoinHandle<()>,
}
impl Issuer {
    async fn start(alg: &'static str) -> Self {
        let key = TestKey::generate(alg, "fixture-key-1");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(IssuerState {
            url,
            jwks: RwLock::new(json!({"keys":[key.public]})),
            algorithm: alg,
        });
        let app = Router::new()
            .route("/.well-known/openid-configuration", get(metadata))
            .route("/keys", get(jwks))
            .with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { state, key, task }
    }
    fn url(&self) -> &str {
        &self.state.url
    }
    fn publish(&self, entries: Vec<Value>) {
        *self.state.jwks.write().unwrap() = json!({"keys":entries});
    }
    fn claims(&self) -> Value {
        json!({"iss":self.url(),"aud":AUDIENCE,"sub":"fixture-user",
            "client_id":"fixture-client","iat":now()-10,"exp":now()+240,
            "roles":[ROLE],"scope":"openid offline_access"})
    }
    fn token(&self, claims: &Value) -> String {
        self.key.sign(claims)
    }
}
impl Drop for Issuer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn hand(Json(input): Json<Value>) -> Json<Value> {
    if input["method"] == "tools/call" {
        return Json(json!({"jsonrpc":"2.0","id":input["id"],
            "result":{"isError":false,"structuredContent":{"count":3,"private":"never-retain"}}}));
    }
    Json(json!({"jsonrpc":"2.0","id":input["id"],
        "result":{"protocolVersion":"2025-03-26","capabilities":{},
            "serverInfo":{"name":"Synthetic SigNoz","version":"1"}}}))
}
struct Hand {
    url: String,
    task: JoinHandle<()>,
}
impl Hand {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, Router::new().route("/mcp", post(hand)))
                .await
                .unwrap()
        });
        Self { url, task }
    }
}
impl Drop for Hand {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type GatewaySettings<'a> = (&'a str, &'a str, bool, Option<&'a str>);

fn start_gateway_process(
    issuer: &Issuer,
    hand: &Hand,
    settings: GatewaySettings<'_>,
    home: &std::path::Path,
    port: u16,
) -> Child {
    let (algorithm, organization, identity, detail) = settings;
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-gateway"));
    command.env_clear().envs(base_env(home, port));
    command.envs(oidc_env(issuer, hand, algorithm, organization));
    if identity {
        command.env("BRIAREUS_SERVICE_TOKEN", SERVICE_TOKEN);
        command.env("OIDC_CLIENT_ID", "fixture-panel-client");
    }
    if let Some(detail) = detail {
        command.env("GATEWAY_MCP_DETAIL_CAPTURE", detail);
    }
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

fn base_env(home: &std::path::Path, port: u16) -> [(&'static str, String); 8] {
    [
        ("GATEWAY_TEST_MODE", "true".into()),
        ("BIND_HOST", "127.0.0.1".into()),
        ("PORT", port.to_string()),
        ("BRIAREUS_NODE_ID", ROLE.into()),
        ("DEPLOYMENT_ENVIRONMENT", "test".into()),
        ("HOME", home.to_string_lossy().to_string()),
        ("CONTROL_PANEL_URL", "http://127.0.0.1:1".into()),
        ("CONTROL_PANEL_UI_URL", "http://127.0.0.1:1".into()),
    ]
}

fn oidc_env(
    issuer: &Issuer,
    hand: &Hand,
    algorithm: &str,
    organization: &str,
) -> [(&'static str, String); 7] {
    [
        ("OIDC_ISSUER_URL", issuer.url().into()),
        ("OIDC_AUDIENCE", AUDIENCE.into()),
        ("SERVICE_URL_GATEWAY", PUBLIC_ORIGIN.into()),
        ("OIDC_TOKEN_VERIFICATION", "jwt".into()),
        ("OIDC_ROLES_ORGANIZATION_ID", organization.into()),
        ("OIDC_JWT_ALGORITHMS", algorithm.into()),
        (
            "GATEWAY_TEST_TARGETS_JSON",
            json!({"signoz":hand.url}).to_string(),
        ),
    ]
}

fn gateway_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap()
}

async fn gateway_is_ready(gateway: &Gateway) -> bool {
    gateway
        .http
        .get(format!("{}/health", gateway.url))
        .header("host", PUBLIC_HOST)
        .send()
        .await
        .is_ok_and(|response| response.status() == StatusCode::OK)
}

struct Gateway {
    proc: Child,
    home: PathBuf,
    url: String,
    http: Client,
}
impl Gateway {
    async fn start(
        issuer: &Issuer,
        hand: &Hand,
        algorithm: &str,
        organization: &str,
        identity: bool,
    ) -> Self {
        Self::start_with(issuer, hand, (algorithm, organization, identity, None)).await
    }

    async fn start_with(issuer: &Issuer, hand: &Hand, settings: GatewaySettings<'_>) -> Self {
        let p = port();
        let home =
            std::env::temp_dir().join(format!("briareus-oidc-native-{}-{p}", std::process::id()));
        fs::create_dir_all(&home).unwrap();
        let proc = start_gateway_process(issuer, hand, settings, &home, p);
        let mut gateway = Self {
            proc,
            home,
            url: format!("http://127.0.0.1:{p}"),
            http: gateway_client(),
        };
        gateway.wait_for_health().await;
        gateway
    }

    async fn wait_for_health(&mut self) {
        let since = Instant::now();
        loop {
            assert!(
                self.proc.try_wait().unwrap().is_none(),
                "Gateway exited before OIDC readiness"
            );
            if gateway_is_ready(self).await {
                return;
            }
            assert!(
                since.elapsed() < Duration::from_secs(10),
                "Gateway OIDC readiness timed out"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    fn private(&self, path: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}{path}", self.url))
            .header("host", PRIVATE_HOST)
            .bearer_auth(SERVICE_TOKEN)
    }
    async fn verify(&self, token: &str) -> Response {
        self.private("/internal/identity/v1/verify")
            .json(&json!({"token":token}))
            .send()
            .await
            .unwrap()
    }
    async fn public(&self, token: Option<&str>) -> Response {
        let mut req = self
            .http
            .post(format!("{}{RESOURCE}", self.url))
            .header("host", PUBLIC_HOST)
            .header("accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"initialize",
                "params":{"protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"oidc-fixture","version":"1"}}}));
        if let Some(token) = token {
            req = req.bearer_auth(token);
        }
        req.send().await.unwrap()
    }
}
impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.proc.kill();
        let _ = self.proc.wait();
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn overrides(source: &Value, changes: Value) -> Value {
    let mut result = source.clone();
    for (key, value) in changes.as_object().unwrap() {
        if value.is_null() {
            result.as_object_mut().unwrap().remove(key);
        } else {
            result[key] = value.clone();
        }
    }
    result
}
fn corrupt(token: &str) -> String {
    let (front, signature) = token.rsplit_once('.').unwrap();
    let mut raw = URL_SAFE_NO_PAD.decode(signature).unwrap();
    *raw.last_mut().unwrap() ^= 1;
    format!("{front}.{}", URL_SAFE_NO_PAD.encode(raw))
}

#[tokio::test]
async fn private_identity_authorizes_only_exact_service_boundary_and_projects_verified_fields() {
    let issuer = Issuer::start("RS256").await;
    let hand = Hand::start().await;
    let gateway = Gateway::start(&issuer, &hand, "RS256", "", true).await;
    let claims = private_claims(&issuer);
    let token = issuer.token(&claims);
    assert_private_metadata(&gateway).await;
    assert_private_projection(&gateway, &token, &claims).await;
    assert_browser_admission(&gateway).await;
    assert_private_transport_denials(&gateway, &token).await;
    assert_private_claim_denials(&gateway, &issuer, &claims).await;
    assert_wrong_service(&gateway).await;
}

fn private_claims(issuer: &Issuer) -> Value {
    overrides(
        &issuer.claims(),
        json!({
            "client_id":"external-client", "roles":[ROLE,"viewer"],
            "preferred_username":"operator","name":"Verified operator",
            "scope":"openid profile","private_claim":"must-not-cross-boundary",
            "exp":now()+120,
        }),
    )
}

async fn assert_private_metadata(gateway: &Gateway) {
    let metadata = gateway
        .http
        .get(format!("{}/internal/identity/v1/metadata", gateway.url))
        .header("host", PRIVATE_HOST)
        .bearer_auth(SERVICE_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(metadata.status(), StatusCode::OK);
    assert_eq!(
        metadata.json::<Value>().await.unwrap(),
        json!({
            "version":1,"node_id":ROLE,"public_origin":PUBLIC_ORIGIN
        })
    );
}

async fn assert_private_projection(gateway: &Gateway, token: &str, claims: &Value) {
    let proof = gateway.verify(token).await;
    assert_eq!(proof.status(), StatusCode::OK);
    assert_eq!(
        proof.json::<Value>().await.unwrap(),
        json!({
            "version":1,"node_id":ROLE,"subject":"fixture-user",
            "username":"operator","display_name":"Verified operator",
            "roles":[ROLE,"viewer"],"scopes":["openid","profile"],
            "client_id":"external-client","expires_at":claims["exp"]
        })
    );
}

async fn identity_get(gateway: &Gateway, path: &str) -> Response {
    gateway
        .http
        .get(format!("{}{path}", gateway.url))
        .header("host", PUBLIC_HOST)
        .send()
        .await
        .unwrap()
}

async fn assert_browser_admission(gateway: &Gateway) {
    let config = identity_get(gateway, "/api/identity/config").await;
    assert_eq!(config.status(), StatusCode::NOT_FOUND);
    let session = identity_get(gateway, "/api/identity/session").await;
    assert_eq!(session.status(), StatusCode::UNAUTHORIZED);
    let login = identity_get(gateway, "/api/identity/login").await;
    assert_eq!(login.status(), StatusCode::SEE_OTHER);
    assert_browser_redirect(&login);
    let cookie = login.headers().get("set-cookie").unwrap().to_str().unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("Secure"));
}

fn assert_browser_redirect(login: &Response) {
    let location = login.headers().get("location").unwrap().to_str().unwrap();
    let url = url::Url::parse(location).unwrap();
    let params: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(
        params.get("client_id").map(String::as_str),
        Some("fixture-panel-client")
    );
    assert_eq!(
        params.get("redirect_uri").map(String::as_str),
        Some("https://briareus.example/admin/")
    );
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert!(!location.contains("s3cret"));
}

async fn verify_without_service_auth(gateway: &Gateway, host: &str, token: &str) -> StatusCode {
    gateway
        .http
        .post(format!("{}/internal/identity/v1/verify", gateway.url))
        .header("host", host)
        .json(&json!({"token":token}))
        .send()
        .await
        .unwrap()
        .status()
}

async fn assert_private_transport_denials(gateway: &Gateway, token: &str) {
    assert_eq!(
        verify_without_service_auth(gateway, PUBLIC_HOST, token).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        verify_without_service_auth(gateway, PRIVATE_HOST, token).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        gateway
            .private("/internal/identity/v1/verify")
            .json(&json!({"token":token,"forged":true}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
}

async fn assert_private_claim_denials(gateway: &Gateway, issuer: &Issuer, claims: &Value) {
    for (patch, expected) in [
        (json!({"aud":"other"}), StatusCode::UNAUTHORIZED),
        (json!({"roles":["other"]}), StatusCode::FORBIDDEN),
        (json!({"exp":1}), StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(
            gateway
                .verify(&issuer.token(&overrides(claims, patch)))
                .await
                .status(),
            expected
        );
    }
}

async fn assert_wrong_service(gateway: &Gateway) {
    let wrong = gateway
        .http
        .get(format!("{}/internal/identity/v1/metadata", gateway.url))
        .header("host", PRIVATE_HOST)
        .bearer_auth("wrong-service")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn public_resource_metadata_and_jwt_claims_are_enforced_for_both_node_role_formats() {
    let issuer = Issuer::start("RS256").await;
    let hand = Hand::start().await;
    for org in ["", "fixture-org"] {
        let gateway = Gateway::start(&issuer, &hand, "RS256", org, false).await;
        let base = public_claims(&issuer, org);
        let scopes = public_scopes(org);
        assert_resource_metadata(&gateway, &issuer, &scopes).await;
        assert_public_challenge(&gateway, &scopes).await;
        assert_public_claims(&gateway, &issuer, &base, org).await;
    }
}

const ROLE_CLAIM: &str = "urn:zitadel:iam:org:project:fixture-project:roles";

fn public_claims(issuer: &Issuer, org: &str) -> Value {
    let mut base = issuer.claims();
    if !org.is_empty() {
        base.as_object_mut().unwrap().remove("roles");
        base[ROLE_CLAIM] = json!({ROLE:{org:AUDIENCE}});
    }
    base
}

fn public_scopes(org: &str) -> Vec<&'static str> {
    if org.is_empty() {
        vec!["openid", "profile", "email", "offline_access"]
    } else {
        vec![
            "openid",
            "profile",
            "email",
            "offline_access",
            "urn:zitadel:iam:org:projects:roles",
            "urn:zitadel:iam:org:project:id:fixture-project:aud",
        ]
    }
}

async fn assert_resource_metadata(gateway: &Gateway, issuer: &Issuer, scopes: &[&str]) {
    let resource = format!("{PUBLIC_ORIGIN}{RESOURCE}");
    let path = format!("/.well-known/oauth-protected-resource{RESOURCE}");
    let meta = identity_get(gateway, &path).await;
    assert_eq!(meta.status(), StatusCode::OK);
    assert_eq!(
        meta.json::<Value>().await.unwrap(),
        json!({
            "resource":resource,"authorization_servers":[issuer.url()],
            "scopes_supported":scopes,"bearer_methods_supported":["header"],
            "resource_name":"Briareus SigNoz"
        })
    );
}

async fn assert_public_challenge(gateway: &Gateway, scopes: &[&str]) {
    let challenge = identity_get(gateway, RESOURCE).await;
    assert_eq!(challenge.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        challenge
            .headers()
            .get("www-authenticate")
            .unwrap()
            .to_str()
            .unwrap(),
        format!(
            "Bearer scope=\"{}\", resource_metadata=\"{PUBLIC_ORIGIN}/.well-known/oauth-protected-resource{RESOURCE}\"",
            scopes.join(" ")
        )
    );
}

fn public_claim_cases(org: &str) -> [(&'static str, Value, bool); 9] {
    let wrong_role = wrong_public_role(org);
    [
        ("valid", json!({}), true),
        ("expired", json!({"exp":now()-10}), false),
        ("future_nbf", json!({"nbf":now()+300}), false),
        ("future_iat", json!({"iat":now()+300}), false),
        (
            "wrong_issuer",
            json!({"iss":"https://untrusted.invalid"}),
            false,
        ),
        ("wrong_audience", json!({"aud":"different-project"}), false),
        ("wrong_role", wrong_role, false),
        ("wrong_azp", json!({"azp":"different-client"}), false),
        ("no_client", json!({"client_id":null}), false),
    ]
}

fn wrong_public_role(org: &str) -> Value {
    if org.is_empty() {
        json!({"roles":["access"]})
    } else {
        json!({ROLE_CLAIM:{ROLE:{"other-org":AUDIENCE}}})
    }
}

async fn assert_public_claims(gateway: &Gateway, issuer: &Issuer, base: &Value, org: &str) {
    for (case, patch, accepted) in public_claim_cases(org) {
        let token = issuer.token(&overrides(base, patch));
        let response = gateway.public(Some(&token)).await;
        let expected = public_expected(case, accepted);
        assert_eq!(response.status(), expected, "{org} {case}");
    }
}

fn public_expected(case: &str, accepted: bool) -> StatusCode {
    if case == "wrong_role" {
        StatusCode::FORBIDDEN
    } else if accepted {
        StatusCode::OK
    } else {
        StatusCode::UNAUTHORIZED
    }
}

#[tokio::test]
async fn all_seven_asymmetric_jwa_algorithms_verify_independent_signatures_and_reject_bad_claims() {
    let hand = Hand::start().await;
    for alg in ALGORITHMS {
        let issuer = Issuer::start(alg).await;
        let gateway = Gateway::start(&issuer, &hand, alg, "", true).await;
        let claims = algorithm_claims(&issuer);
        assert_algorithm_claims(&gateway, &issuer, &claims, alg).await;
        assert_invalid_signature(&gateway, &issuer, &claims, alg).await;
    }
}

fn algorithm_claims(issuer: &Issuer) -> Value {
    overrides(
        &issuer.claims(),
        json!({"aud":[AUDIENCE,"another-resource"]}),
    )
}

fn algorithm_cases() -> [(&'static str, Value, StatusCode); 8] {
    let deny = StatusCode::UNAUTHORIZED;
    [
        ("valid", json!({}), StatusCode::OK),
        ("wrong_issuer", json!({"iss":"https://other.invalid"}), deny),
        ("wrong_audience", json!({"aud":"other-project"}), deny),
        ("expired", json!({"exp":now()-1}), deny),
        ("future_nbf", json!({"nbf":now()+300}), deny),
        ("future_iat", json!({"iat":now()+300}), deny),
        (
            "wrong_role",
            json!({"roles":["other"]}),
            StatusCode::FORBIDDEN,
        ),
        ("wrong_azp", json!({"azp":"other-client"}), deny),
    ]
}

async fn assert_algorithm_claims(gateway: &Gateway, issuer: &Issuer, claims: &Value, alg: &str) {
    for (label, patch, expected) in algorithm_cases() {
        let token = issuer.token(&overrides(claims, patch));
        assert_eq!(
            gateway.verify(&token).await.status(),
            expected,
            "{alg} {label}"
        );
    }
}

async fn assert_invalid_signature(gateway: &Gateway, issuer: &Issuer, claims: &Value, alg: &str) {
    assert_eq!(
        gateway
            .verify(&corrupt(&issuer.token(claims)))
            .await
            .status(),
        StatusCode::UNAUTHORIZED,
        "{alg} invalid signature"
    );
}

#[tokio::test]
async fn es512_jwk_policy_and_rotation_refuse_bad_keys_and_revoked_kids() {
    let issuer = Issuer::start("ES512").await;
    let hand = Hand::start().await;
    let original = &issuer.key.public;
    let claims = issuer.claims();
    let valid = issuer.token(&claims);
    assert_rejected_keys(&issuer, &hand, original, &valid).await;
    assert_duplicate_keys(&issuer, &hand, original, &valid).await;
    issuer.publish(vec![original.clone()]);
    let gateway = Gateway::start(&issuer, &hand, "ES512", "", true).await;
    assert_eq!(gateway.verify(&valid).await.status(), StatusCode::OK);
    assert_rotation(&issuer, &gateway, &claims, &valid).await;
}

fn invalid_key_patches() -> [(&'static str, Value); 6] {
    [
        ("wrong_alg", json!({"alg":"ES256"})),
        ("wrong_curve", json!({"crv":"P-256"})),
        ("encryption_use", json!({"use":"enc"})),
        ("sign_only", json!({"key_ops":["sign"]})),
        ("invalid_x", json!({"x":"AA"})),
        ("invalid_y", json!({"y":"AA"})),
    ]
}

async fn assert_rejected_keys(issuer: &Issuer, hand: &Hand, original: &Value, valid: &str) {
    for (label, patch) in invalid_key_patches() {
        issuer.publish(vec![overrides(original, patch)]);
        let gateway = Gateway::start(issuer, hand, "ES512", "", false).await;
        assert_eq!(
            gateway.public(Some(valid)).await.status(),
            StatusCode::UNAUTHORIZED,
            "{label}"
        );
    }
}

async fn assert_duplicate_keys(issuer: &Issuer, hand: &Hand, original: &Value, valid: &str) {
    issuer.publish(vec![original.clone(), original.clone()]);
    let dup = Gateway::start(issuer, hand, "ES512", "", false).await;
    assert_eq!(
        dup.public(Some(valid)).await.status(),
        StatusCode::UNAUTHORIZED,
        "duplicate key ids"
    );
    drop(dup);
}

async fn assert_rotation(issuer: &Issuer, gateway: &Gateway, claims: &Value, valid: &str) {
    let next = TestKey::generate("ES512", "fixture-key-2");
    issuer.publish(vec![next.public.clone()]);
    let rotated = next.sign(claims);
    assert_eq!(
        gateway.verify(&rotated).await.status(),
        StatusCode::OK,
        "new key id forces refresh"
    );
    assert_eq!(
        gateway.verify(valid).await.status(),
        StatusCode::UNAUTHORIZED,
        "old key revoked after refresh"
    );
}

const DETAIL_POLICY: &str = r#"{"node":"tambov","scope":"node"}"#;

fn selected_tool(limit: u32) -> &'static str {
    if limit == 5 {
        "list_fixture"
    } else {
        "another_tool"
    }
}

async fn selected_call(gateway: &Gateway, token: &str, limit: u32) {
    let resp = gateway
        .http
        .post(format!("{}{RESOURCE}", gateway.url))
        .header("host", PUBLIC_HOST)
        .bearer_auth(token)
        .json(&json!({"jsonrpc":"2.0","id":limit,"method":"tools/call",
        "params":{"name":selected_tool(limit),"arguments":{"limit":limit,"secret":"never-retain"}}}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let response: Value = resp.json().await.unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["private"],
        "never-retain"
    );
}

async fn selected_rows(gateway: &Gateway) -> Vec<Value> {
    let resp = gateway
        .http
        .get(format!("{}/internal/audit/v1/recent", gateway.url))
        .header("host", PRIVATE_HOST)
        .bearer_auth(SERVICE_TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let data: Value = resp.json().await.unwrap();
    data["records"].as_array().unwrap().clone()
}

async fn call_detail(gateway: &Gateway, node: &str, id: u64, token: &str) -> Response {
    gateway
        .private(&format!("/internal/audit/v1/detail?id={id}&node={node}"))
        .json(&json!({"token":token}))
        .send()
        .await
        .unwrap()
}

async fn assert_node_call(gateway: &Gateway, viewer: &str, id: u64, limit: u32) -> Value {
    let response = call_detail(gateway, ROLE, id, viewer).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let detail: Value = response.json().await.unwrap();
    assert_eq!(detail["id"], id);
    assert_eq!(detail["node"], ROLE);
    assert_eq!(
        detail.pointer("/request/value/params/arguments/limit"),
        Some(&json!(limit))
    );
    assert_eq!(
        detail.pointer("/response/value/result/structuredContent/count"),
        Some(&json!(3))
    );
    assert_eq!(detail.pointer("/request/filtered"), Some(&json!(true)));
    assert!(!detail.to_string().contains("never-retain"));
    detail["actor"].clone()
}

async fn assert_call_rejections(gateway: &Gateway, viewer: &str, foreign: &str) {
    assert_eq!(
        call_detail(gateway, "other", 0, viewer).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        call_detail(gateway, ROLE, 0, foreign).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        detail_without_service_token(gateway, viewer).await,
        StatusCode::UNAUTHORIZED
    );
}

async fn detail_without_service_token(gateway: &Gateway, viewer: &str) -> StatusCode {
    gateway
        .http
        .post(format!(
            "{}/internal/audit/v1/detail?id=0&node={ROLE}",
            gateway.url
        ))
        .header("host", PRIVATE_HOST)
        .json(&json!({"token":viewer}))
        .send()
        .await
        .unwrap()
        .status()
}

fn actor(issuer: &Issuer, subject: &str, client: &str, role: &str) -> String {
    issuer.token(&overrides(
        &issuer.claims(),
        json!({"sub":subject,"client_id":client,"roles":[role]}),
    ))
}

#[tokio::test]
async fn node_detail_shows_two_actors_to_admitted_node_operator_only() {
    let issuer = Issuer::start("RS256").await;
    let hand = Hand::start().await;
    let gateway =
        Gateway::start_with(&issuer, &hand, ("RS256", "", true, Some(DETAIL_POLICY))).await;
    selected_call(&gateway, &actor(&issuer, "actor-a", "client-a", ROLE), 5).await;
    selected_call(&gateway, &actor(&issuer, "actor-b", "client-b", ROLE), 6).await;
    let rows = selected_rows(&gateway).await;
    assert_eq!(rows.len(), 2);
    let viewer = actor(&issuer, "viewer", "panel-client", ROLE);
    assert_two_actors(&gateway, &viewer, &rows).await;
    let foreign = actor(&issuer, "foreign", "panel-client", "other");
    assert_call_rejections(&gateway, &viewer, &foreign).await;
    assert_actor_batch_rejections(&gateway, &viewer, &foreign).await;
}

async fn actor_batch(gateway: &Gateway, node: &str, token: &str, ids: &[u64]) -> Response {
    gateway
        .private(&format!("/internal/audit/v1/actors?node={node}"))
        .json(&json!({"token":token,"ids":ids}))
        .send()
        .await
        .unwrap()
}

async fn assert_two_actors(gateway: &Gateway, viewer: &str, rows: &[Value]) {
    let ids = [
        rows[0]["id"].as_u64().unwrap(),
        rows[1]["id"].as_u64().unwrap(),
    ];
    assert!(rows.iter().all(|row| row.get("actor").is_none()));
    let first = assert_node_call(gateway, viewer, ids[0], 6).await;
    let second = assert_node_call(gateway, viewer, ids[1], 5).await;
    assert_ne!(first, second);
    assert_eq!(first["kind"], "oidc_account");
    assert_eq!(first["label"].as_str().unwrap().len(), 40);
    let response = actor_batch(gateway, ROLE, viewer, &[ids[0], ids[1], u64::MAX]).await;
    assert_eq!(response.headers()["cache-control"], "no-store");
    let batch: Value = response.json().await.unwrap();
    assert_batch_payload(&batch, ids, [first, second]);
}

fn assert_batch_payload(batch: &Value, ids: [u64; 2], actors: [Value; 2]) {
    assert_eq!(
        batch["records"],
        json!([
      {"id":ids[0],"actor":actors[0]},{"id":ids[1],"actor":actors[1]},{"id":u64::MAX,"actor":null}])
    );
    assert!(!batch.to_string().contains("actor-a"));
    assert!(!batch.to_string().contains("response"));
}

async fn assert_actor_batch_rejections(gateway: &Gateway, viewer: &str, foreign: &str) {
    for (node, token, ids, status) in [
        ("other", viewer, &[0][..], StatusCode::NOT_FOUND),
        (ROLE, foreign, &[0][..], StatusCode::FORBIDDEN),
        (ROLE, viewer, &[0, 0][..], StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(
            actor_batch(gateway, node, token, ids).await.status(),
            status
        );
    }
}
