//! Native loopback OIDC provider with independently signed synthetic tokens.
//! The test keys are generated in memory, never saved in the repository.
use aws_lc_rs::{
    rand::SystemRandom,
    signature::{ECDSA_P521_SHA512_FIXED_SIGNING, EcdsaKeyPair, KeyPair},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use briareus_gateway::oidc_client::{
    ExchangeFailure, GatewayOidcClient, OidcBrowserRegistration, PendingLogin, UserTokens,
};
use briareus_oidc_verifier_rs::{
    ExternalTokenVerifier, JwtTokenVerifier, OidcSettings, RolesFormat,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha512};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const CLIENT: &str = "gateway-test-client";
const AUDIENCE: &str = "test-project";
const SUBJECT: &str = "user-1";
const ROLE: &str = "node-test";

#[derive(Clone, Copy, Default)]
enum Fault {
    #[default]
    None,
    Nonce,
    Audience,
    ProjectAudience,
    MissingProjectAudience,
    WrongAuthorizedParty,
    MissingAuthorizedParty,
    MissingAccessHash,
    Subject,
    Client,
    Grant,
    Hash,
    MissingId,
    BadSignature,
    ProviderUnavailable,
}

#[derive(Default)]
struct Grant {
    nonce: String,
    challenge: String,
    calls: usize,
    code_used: bool,
    refresh: String,
    fault: Fault,
}

struct Provider {
    issuer: String,
    signing: TestSigning,
    jwks: Value,
    grant: Mutex<Grant>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

enum TestSigning {
    Rsa(EncodingKey),
    Es512(EcdsaKeyPair),
}

impl TestSigning {
    fn algorithm(&self) -> &'static str {
        match self {
            Self::Rsa(_) => "RS256",
            Self::Es512(_) => "ES512",
        }
    }

    fn rsa_key() -> (Self, Value) {
        let key = RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
        let signing = EncodingKey::from_rsa_der(key.to_pkcs1_der().unwrap().as_bytes());
        let jwk = json!({"keys":[{
            "kty":"RSA","kid":"synthetic-key","alg":"RS256","use":"sig",
            "n":URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
            "e":URL_SAFE_NO_PAD.encode(key.e().to_bytes_be())
        }]});
        (Self::Rsa(signing), jwk)
    }

    fn es512_key() -> (Self, Value) {
        let key = EcdsaKeyPair::generate(&ECDSA_P521_SHA512_FIXED_SIGNING).unwrap();
        let point = key.public_key().as_ref();
        assert_eq!(point.len(), 133);
        let jwk = json!({"keys":[{
            "kty":"EC","crv":"P-521","kid":"synthetic-key","alg":"ES512","use":"sig",
            "key_ops":["verify"],"x":URL_SAFE_NO_PAD.encode(&point[1..67]),
            "y":URL_SAFE_NO_PAD.encode(&point[67..])
        }]});
        (Self::Es512(key), jwk)
    }

    fn generate(es512: bool) -> (Self, Value) {
        if es512 {
            Self::es512_key()
        } else {
            Self::rsa_key()
        }
    }

    fn access_hash(&self, access: &str) -> String {
        match self {
            Self::Rsa(_) => URL_SAFE_NO_PAD.encode(&Sha256::digest(access.as_bytes())[..16]),
            Self::Es512(_) => URL_SAFE_NO_PAD.encode(&Sha512::digest(access.as_bytes())[..32]),
        }
    }
}

impl Provider {
    fn sign(&self, claims: Value) -> String {
        match &self.signing {
            TestSigning::Rsa(key) => {
                let mut header = Header::new(Algorithm::RS256);
                header.kid = Some("synthetic-key".into());
                encode(&header, &claims, key).unwrap()
            }
            TestSigning::Es512(key) => {
                let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"ES512","kid":"synthetic-key"}"#);
                let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
                let input = format!("{header}.{payload}");
                let signature = key.sign(&SystemRandom::new(), input.as_bytes()).unwrap();
                format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
            }
        }
    }
}

async fn discovery(State(p): State<Arc<Provider>>) -> Json<Value> {
    Json(json!({
        "issuer": p.issuer,
        "authorization_endpoint": format!("{}/authorize", p.issuer),
        "token_endpoint": format!("{}/token", p.issuer),
        "jwks_uri": format!("{}/jwks", p.issuer),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": [p.signing.algorithm()],
        "token_endpoint_auth_methods_supported": ["none"],
        "code_challenge_methods_supported": ["S256"]
    }))
}

async fn jwks_handler(State(p): State<Arc<Provider>>) -> Json<Value> {
    Json(p.jwks.clone())
}

fn allowed_token_client(headers: &HeaderMap, params: &HashMap<String, String>) -> bool {
    !headers.contains_key("authorization")
        && params.get("client_id").map(String::as_str) == Some(CLIENT)
        && !params.contains_key("client_secret")
}

fn invalid_grant() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":"invalid_grant"})),
    )
        .into_response()
}

fn authorization_grant_valid(
    grant: &mut Grant,
    params: &HashMap<String, String>,
    issuer: &str,
) -> bool {
    let verifier = params
        .get("code_verifier")
        .map(String::as_str)
        .unwrap_or("");
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    if params.get("code").map(String::as_str) != Some("fixture-code")
        || params.get("redirect_uri") != Some(&format!("{issuer}/callback"))
        || digest != grant.challenge
        || grant.code_used
    {
        return false;
    }
    grant.code_used = true;
    true
}

fn refresh_grant_valid(grant: &Grant, params: &HashMap<String, String>) -> bool {
    params.get("grant_type").map(String::as_str) == Some("refresh_token")
        && params.get("refresh_token") == Some(&grant.refresh)
        && !grant.refresh.is_empty()
}

fn signed_access(provider: &Provider, grant: &Grant, current: u64) -> String {
    provider.sign(json!({
        "iss": provider.issuer, "aud": AUDIENCE,
        "sub": if matches!(grant.fault, Fault::Subject) {"other-user"} else {SUBJECT},
        "client_id": if matches!(grant.fault, Fault::Client) {"other-client"} else {CLIENT},
        "iat": current-1, "exp": current+300,
        "roles": if matches!(grant.fault, Fault::Grant) {vec!["other-node"]} else {vec![ROLE]},
        "preferred_username": "fixture", "name":"Fixture User",
        "scope":"openid offline_access"
    }))
}

fn project_audience_fault(fault: Fault) -> bool {
    matches!(
        fault,
        Fault::ProjectAudience
            | Fault::WrongAuthorizedParty
            | Fault::MissingAuthorizedParty
            | Fault::MissingProjectAudience
            | Fault::MissingAccessHash
    )
}

fn authorized_party_for_fault(fault: Fault) -> Option<&'static str> {
    match fault {
        Fault::MissingAuthorizedParty => None,
        Fault::WrongAuthorizedParty => Some("sibling-project-client"),
        _ => Some(CLIENT),
    }
}

fn apply_project_audience_fault(claims: &mut Value, fault: Fault) {
    if !project_audience_fault(fault) {
        return;
    }
    // Same multi-audience issuer behavior used by installed ZITADEL.
    claims["aud"] = if matches!(fault, Fault::MissingProjectAudience) {
        json!([CLIENT, "sibling-project-client"])
    } else {
        json!([CLIENT, "sibling-project-client", AUDIENCE])
    };
    if let Some(azp) = authorized_party_for_fault(fault) {
        claims["azp"] = json!(azp);
    }
    if matches!(fault, Fault::MissingAccessHash) {
        claims.as_object_mut().unwrap().remove("at_hash");
    }
}

fn identity_claims(provider: &Provider, grant: &Grant, access: &str, current: u64) -> Value {
    let access_hash = provider.signing.access_hash(access);
    let mut claims = json!({
        "iss": provider.issuer,
        "aud": if matches!(grant.fault, Fault::Audience) {"other-client"} else {CLIENT},
        "sub": SUBJECT, "iat": current-1, "exp": current+300,
        "nonce": if matches!(grant.fault, Fault::Nonce) {"wrong-nonce"} else {&grant.nonce},
        "at_hash": if matches!(grant.fault, Fault::Hash) {"wrong-hash"} else {&access_hash},
    });
    apply_project_audience_fault(&mut claims, grant.fault);
    claims
}

fn signed_identity(provider: &Provider, grant: &Grant, access: &str, current: u64) -> String {
    let identity = provider.sign(identity_claims(provider, grant, access, current));
    if !matches!(grant.fault, Fault::BadSignature) {
        return identity;
    }
    let (input, sig) = identity.rsplit_once('.').unwrap();
    let mut bytes = URL_SAFE_NO_PAD.decode(sig).unwrap();
    bytes[0] ^= 1;
    format!("{input}.{}", URL_SAFE_NO_PAD.encode(bytes))
}

fn token_reply(
    grant: &mut Grant,
    access: String,
    identity: String,
    code_exchange: bool,
) -> Response {
    grant.refresh = format!("rotated-refresh-{}", grant.calls);
    let mut response = json!({
        "access_token": access, "token_type": "Bearer", "expires_in": 300,
        "refresh_token": grant.refresh,
    });
    if code_exchange && !matches!(grant.fault, Fault::MissingId) {
        response["id_token"] = json!(identity);
    }
    Json(response).into_response()
}

fn issue_fixture_tokens(provider: &Provider, grant: &mut Grant, code_exchange: bool) -> Response {
    let current = now();
    let access = signed_access(provider, grant, current);
    let identity = signed_identity(provider, grant, &access, current);
    token_reply(grant, access, identity, code_exchange)
}

fn accepted_grant(
    grant: &mut Grant,
    params: &HashMap<String, String>,
    issuer: &str,
) -> Option<bool> {
    let code_exchange = params.get("grant_type").map(String::as_str) == Some("authorization_code");
    let valid = if code_exchange {
        authorization_grant_valid(grant, params, issuer)
    } else {
        refresh_grant_valid(grant, params)
    };
    valid.then_some(code_exchange)
}

async fn token(State(p): State<Arc<Provider>>, headers: HeaderMap, bytes: Bytes) -> Response {
    let params: HashMap<String, String> =
        url::form_urlencoded::parse(&bytes).into_owned().collect();
    if !allowed_token_client(&headers, &params) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut grant = p.grant.lock().unwrap();
    grant.calls += 1;
    if matches!(grant.fault, Fault::ProviderUnavailable) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let Some(code_exchange) = accepted_grant(&mut grant, &params, &p.issuer) else {
        return invalid_grant();
    };
    issue_fixture_tokens(&p, &mut grant, code_exchange)
}

#[derive(Clone, Copy)]
enum FixtureProfile {
    Standard,
    Es512,
    ProjectAudience,
}

fn fixture_router(provider: Arc<Provider>) -> Router {
    Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/jwks", get(jwks_handler))
        .route("/token", post(token))
        .with_state(provider)
}

fn fixture_verifier(issuer: &str, algorithm: &str) -> ExternalTokenVerifier {
    ExternalTokenVerifier::Jwt(
        JwtTokenVerifier::new(OidcSettings {
            issuer: issuer.to_owned(),
            audience: AUDIENCE.into(),
            required_role: ROLE.into(),
            roles_claim_path: vec!["roles".into()],
            roles_format: RolesFormat::List,
            roles_organization_id: String::new(),
            algorithms: vec![algorithm.into()],
        })
        .unwrap(),
    )
}

async fn fixture_client(
    issuer: &str,
    algorithm: &str,
    project_audience: bool,
) -> GatewayOidcClient {
    let callback = format!("{issuer}/callback");
    GatewayOidcClient::discover(
        OidcBrowserRegistration {
            issuer,
            client_id: CLIENT,
            callback: &callback,
        },
        vec!["openid".into(), "offline_access".into()],
        project_audience.then_some(AUDIENCE),
        fixture_verifier(issuer, algorithm),
    )
    .await
    .unwrap()
}

async fn fixture_provider(
    profile: FixtureProfile,
) -> (
    Arc<Provider>,
    tokio::task::JoinHandle<()>,
    String,
    &'static str,
) {
    let (signing, jwks) = TestSigning::generate(matches!(profile, FixtureProfile::Es512));
    let algorithm = signing.algorithm();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let provider = Arc::new(Provider {
        issuer: issuer.clone(),
        signing,
        jwks,
        grant: Mutex::new(Grant::default()),
    });
    let app = fixture_router(provider.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (provider, server, issuer, algorithm)
}

struct Fixture {
    provider: Arc<Provider>,
    client: GatewayOidcClient,
    server: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn start() -> Self {
        Self::start_with_profile(FixtureProfile::Standard).await
    }

    async fn start_with_es512(es512: bool) -> Self {
        let profile = if es512 {
            FixtureProfile::Es512
        } else {
            FixtureProfile::Standard
        };
        Self::start_with_profile(profile).await
    }

    async fn start_with_profile(profile: FixtureProfile) -> Self {
        let (provider, server, issuer, algorithm) = fixture_provider(profile).await;
        let client = fixture_client(
            &issuer,
            algorithm,
            matches!(profile, FixtureProfile::ProjectAudience),
        )
        .await;
        Self {
            provider,
            client,
            server,
        }
    }

    fn begin(&self, fault: Fault) -> (String, PendingLogin) {
        let (url, pending) = self.client.begin();
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!(params["response_type"], "code");
        assert_eq!(params["client_id"], CLIENT);
        assert_eq!(params["code_challenge_method"], "S256");
        assert_eq!(params["state"], pending.state());
        assert!(!params.contains_key("client_secret"));
        assert!(!params.contains_key("code_verifier"));
        let mut grant = self.provider.grant.lock().unwrap();
        grant.nonce = params["nonce"].clone();
        grant.challenge = params["code_challenge"].clone();
        grant.code_used = false;
        grant.fault = fault;
        (params["state"].clone(), pending)
    }

    fn fault(&self, fault: Fault) {
        self.provider.grant.lock().unwrap().fault = fault;
    }

    fn calls(&self) -> usize {
        self.provider.grant.lock().unwrap().calls
    }
}

async fn complete_valid_login(fixture: &Fixture) -> UserTokens {
    let (state, pending) = fixture.begin(Fault::None);
    fixture
        .client
        .complete(pending, &state, "fixture-code")
        .await
        .unwrap()
}

async fn complete_valid_login_for_fault(fixture: &Fixture, fault: Fault) -> UserTokens {
    let (state, pending) = fixture.begin(fault);
    fixture
        .client
        .complete(pending, &state, "fixture-code")
        .await
        .unwrap()
}

async fn assert_login_denied(fixture: &Fixture, fault: Fault) {
    let (state, pending) = fixture.begin(fault);
    assert!(
        fixture
            .client
            .complete(pending, &state, "fixture-code")
            .await
            .is_err()
    );
}

async fn assert_login_error(fixture: &Fixture, fault: Fault, reason: ExchangeFailure) {
    let (state, pending) = fixture.begin(fault);
    assert_eq!(
        fixture
            .client
            .complete(pending, &state, "fixture-code")
            .await
            .err(),
        Some(reason)
    );
}

const INVALID_PROJECT_CLAIMS: [(Fault, ExchangeFailure); 5] = [
    (Fault::Audience, ExchangeFailure::IdTokenAudience),
    (
        Fault::WrongAuthorizedParty,
        ExchangeFailure::IdTokenAuthorizedParty,
    ),
    (
        Fault::MissingAuthorizedParty,
        ExchangeFailure::IdTokenProjectBinding,
    ),
    (
        Fault::MissingProjectAudience,
        ExchangeFailure::IdTokenProjectBinding,
    ),
    (
        Fault::MissingAccessHash,
        ExchangeFailure::IdTokenAccessHashMissing,
    ),
];

fn invalid_project_claims() -> [(Fault, ExchangeFailure); 5] {
    INVALID_PROJECT_CLAIMS
}

#[tokio::test]
async fn authorization_code_and_rotating_refresh_are_verified_on_native_transport() {
    let fixture = Fixture::start().await;
    let (state, pending) = fixture.begin(Fault::None);
    let tokens = fixture
        .client
        .complete(pending, &state, "fixture-code")
        .await
        .unwrap();
    assert_eq!(tokens.principal().subject, SUBJECT);
    assert!(tokens.can_refresh());
    let refreshed = fixture.client.refresh(&tokens).await.unwrap();
    assert_eq!(refreshed.principal().client_id, CLIENT);
    // The provider rejects reuse of a rotated refresh token.
    assert!(fixture.client.refresh(&tokens).await.is_err());
    fixture.fault(Fault::ProviderUnavailable);
    assert!(fixture.client.refresh(&refreshed).await.is_err());
    fixture.fault(Fault::None);
    assert!(fixture.client.refresh(&refreshed).await.is_ok());
}

#[tokio::test]
async fn invalid_state_and_code_are_rejected_before_provider_call() {
    let fixture = Fixture::start().await;
    let (_, pending) = fixture.begin(Fault::None);
    assert_eq!(
        fixture
            .client
            .complete(pending, "forged-state", "fixture-code")
            .await
            .err(),
        Some(ExchangeFailure::InvalidState)
    );
    let (state, pending) = fixture.begin(Fault::None);
    assert_eq!(
        fixture.client.complete(pending, &state, "").await.err(),
        Some(ExchangeFailure::InvalidCode)
    );
    assert_eq!(fixture.calls(), 0);
}

#[tokio::test]
async fn mismatched_id_token_access_token_and_node_grant_fail_closed() {
    let fixture = Fixture::start().await;
    for fault in [
        Fault::Nonce,
        Fault::Audience,
        Fault::Subject,
        Fault::Client,
        Fault::Grant,
        Fault::Hash,
        Fault::MissingId,
        Fault::ProviderUnavailable,
    ] {
        assert_login_denied(&fixture, fault).await;
    }
    let tokens = complete_valid_login(&fixture).await;
    fixture.fault(Fault::Subject);
    assert!(fixture.client.refresh(&tokens).await.is_err());
}

#[tokio::test]
async fn es512_browser_login_refresh_and_identity_proofs() {
    let fixture = Fixture::start_with_es512(true).await;
    for fault in [
        Fault::Nonce,
        Fault::Audience,
        Fault::Subject,
        Fault::Client,
        Fault::Grant,
        Fault::Hash,
        Fault::BadSignature,
        Fault::MissingId,
    ] {
        assert_login_denied(&fixture, fault).await;
    }
    let tokens = complete_valid_login(&fixture).await;
    assert_eq!(tokens.principal().subject, SUBJECT);
    let renewed = fixture.client.refresh(&tokens).await.unwrap();
    assert_eq!(renewed.principal().client_id, CLIENT);
}

#[tokio::test]
async fn zitadel_project_audiences_require_signed_client_project_and_access_binding() {
    let generic = Fixture::start().await;
    assert_login_error(
        &generic,
        Fault::ProjectAudience,
        ExchangeFailure::IdTokenAudience,
    )
    .await;
    let project = Fixture::start_with_profile(FixtureProfile::ProjectAudience).await;
    for (fault, reason) in invalid_project_claims() {
        assert_login_error(&project, fault, reason).await;
    }
    let tokens = complete_valid_login_for_fault(&project, Fault::ProjectAudience).await;
    assert_eq!(tokens.principal().subject, SUBJECT);
    assert!(tokens.can_refresh());
    assert!(project.client.refresh(&tokens).await.is_ok());
}
