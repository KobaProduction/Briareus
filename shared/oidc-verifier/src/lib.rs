//! External access-token verifier. This library never issues tokens or owns human sessions.
mod es512;
pub use es512::verify_es512;
mod machine_credential;
pub use machine_credential::MachineCredential;
pub mod introspection;
pub use introspection::IntrospectionVerifier;
mod principal;
pub(crate) use principal::verified_principal;

#[derive(Clone)]
pub enum ExternalTokenVerifier {
    Jwt(JwtTokenVerifier),
    Introspection(IntrospectionVerifier),
}

impl ExternalTokenVerifier {
    pub async fn verify(&self, token: &str) -> Result<VerifiedPrincipal, TokenError> {
        match self {
            Self::Jwt(client) => client.verify(token).await,
            Self::Introspection(client) => client.verify(token).await,
        }
    }
}
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::StreamExt;
use jsonwebtoken::{Algorithm, DecodingKey, crypto, jwk::Jwk};
use reqwest::{Client, redirect::Policy};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{Mutex, RwLock};
use url::Url;

const MAX_TOKEN_BYTES: usize = 16384;
const MAX_PROVIDER_BYTES: usize = 65536;
const CACHE_LIFETIME: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TokenError {
    pub reason: &'static str,
}
impl std::fmt::Display for TokenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OIDC token rejected: {}", self.reason)
    }
}
impl std::error::Error for TokenError {}
const INVALID: TokenError = TokenError {
    reason: "invalid_token",
};
const CONFIG: TokenError = TokenError {
    reason: "invalid_claims",
};
const UNAVAILABLE: TokenError = TokenError {
    reason: "provider_unavailable",
};
pub(crate) const INVALID_SIGNATURE: TokenError = TokenError {
    reason: "invalid_signature",
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RolesFormat {
    List,
    OrganizationGrants,
}

#[derive(Clone, Debug)]
pub struct OidcSettings {
    pub issuer: String,
    pub audience: String,
    pub required_role: String,
    pub roles_claim_path: Vec<String>,
    pub roles_format: RolesFormat,
    pub roles_organization_id: String,
    pub algorithms: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPrincipal {
    pub subject: String,
    pub username: String,
    pub display_name: String,
    pub roles: Vec<String>,
    pub client_id: String,
    pub expires_at: u64,
    pub scopes: Vec<String>,
}

#[derive(Deserialize)]
struct ProviderMetadata {
    issuer: String,
    jwks_uri: String,
}

struct CachedKeys {
    expires: Instant,
    keys: JwkSet,
}

/// A missing key requires a new provider read; ordinary calls reuse fresh keys.
#[derive(Clone, Copy)]
enum KeyRefresh {
    PreferCache,
    ForceProvider,
}

impl KeyRefresh {
    fn permits_cached(self) -> bool {
        matches!(self, Self::PreferCache)
    }
}

#[derive(Clone)]
pub struct JwtTokenVerifier {
    settings: Arc<OidcSettings>,
    client: Client,
    cache: Arc<RwLock<Option<CachedKeys>>>,
    refresh_guard: Arc<Mutex<()>>,
}

pub(crate) fn permitted_url(value: &str) -> Result<Url, TokenError> {
    let url = Url::parse(value).map_err(|_| CONFIG)?;
    let host = url.host_str().ok_or(CONFIG)?;
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]") || host.ends_with(".localhost");
    if !(url.scheme() == "https" || (url.scheme() == "http" && local))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || value.trim() != value
    {
        return Err(CONFIG);
    }
    Ok(url)
}

const ALGORITHMS: [&str; 7] = [
    "RS256", "RS384", "RS512", "ES256", "ES384", "ES512", "EdDSA",
];

impl OidcSettings {
    fn valid_identity_requirements(&self) -> bool {
        !self.audience.is_empty()
            && self.audience.trim() == self.audience
            && !self.required_role.is_empty()
            && self.required_role.trim() == self.required_role
    }

    fn valid_role_claim_policy(&self) -> bool {
        !self.roles_claim_path.is_empty()
            && self.roles_claim_path.iter().all(|part| !part.is_empty())
            && (self.roles_format != RolesFormat::OrganizationGrants
                || !self.roles_organization_id.is_empty())
    }

    fn valid_algorithms(&self) -> bool {
        !self.algorithms.is_empty()
            && self.algorithms.len() <= ALGORITHMS.len()
            && self
                .algorithms
                .iter()
                .all(|alg| ALGORITHMS.contains(&alg.as_str()))
    }

    fn validate_bootstrap(&self) -> Result<(), TokenError> {
        permitted_url(&self.issuer)?;
        if !self.valid_identity_requirements()
            || !self.valid_role_claim_policy()
            || !self.valid_algorithms()
        {
            return Err(CONFIG);
        }
        Ok(())
    }
}

#[derive(Clone, Deserialize)]
struct JwkSet {
    keys: Vec<Value>,
}

impl JwkSet {
    fn find(&self, kid: &str) -> Result<Option<&Value>, TokenError> {
        let mut matches = self
            .keys
            .iter()
            .filter(|key| key.get("kid").and_then(Value::as_str) == Some(kid));
        let key = matches.next();
        if matches.next().is_some() {
            return Err(TokenError {
                reason: "invalid_signature",
            });
        }
        Ok(key)
    }
}

#[derive(Deserialize)]
struct ProtectedHeader {
    alg: String,
    kid: String,
    #[serde(default)]
    crit: Vec<String>,
    b64: Option<bool>,
}

struct SignedJwt<'a> {
    header: ProtectedHeader,
    input: &'a str,
    payload: &'a str,
    signature: &'a str,
}

/// Exact JOSE algorithm to public-JWK key family and curve relationship.
struct JwkKeyShape {
    key_type: &'static str,
    curve: Option<&'static str>,
}

impl JwkKeyShape {
    fn for_algorithm(algorithm: &str) -> Result<Self, TokenError> {
        let (key_type, curve) = match algorithm {
            "RS256" | "RS384" | "RS512" => ("RSA", None),
            "ES256" => ("EC", Some("P-256")),
            "ES384" => ("EC", Some("P-384")),
            "EdDSA" => ("OKP", Some("Ed25519")),
            _ => {
                return Err(TokenError {
                    reason: "invalid_algorithm",
                });
            }
        };
        Ok(Self { key_type, curve })
    }

    fn matches(&self, jwk: &Value) -> bool {
        jwk.get("kty").and_then(Value::as_str) == Some(self.key_type)
            && self
                .curve
                .is_none_or(|curve| jwk.get("crv").and_then(Value::as_str) == Some(curve))
    }
}

impl<'a> SignedJwt<'a> {
    fn parse(token: &'a str) -> Result<Self, TokenError> {
        if token.is_empty() || token.len() > MAX_TOKEN_BYTES {
            return Err(INVALID);
        }
        let (input, signature) = token.rsplit_once('.').ok_or(INVALID)?;
        let (header, payload) = input.split_once('.').ok_or(INVALID)?;
        if header.is_empty() || payload.is_empty() || signature.is_empty() || payload.contains('.')
        {
            return Err(INVALID);
        }
        Ok(Self {
            header: Self::parse_header(header)?,
            input,
            payload,
            signature,
        })
    }

    fn parse_header(encoded: &str) -> Result<ProtectedHeader, TokenError> {
        let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| INVALID)?;
        let header: ProtectedHeader = serde_json::from_slice(&bytes).map_err(|_| INVALID)?;
        if header.kid.is_empty() || !header.crit.is_empty() || header.b64 == Some(false) {
            return Err(INVALID);
        }
        Ok(header)
    }

    fn verify(&self, jwk: &Value) -> Result<Value, TokenError> {
        if self.header.alg == "ES512" {
            let signature = URL_SAFE_NO_PAD
                .decode(self.signature)
                .map_err(|_| INVALID_SIGNATURE)?;
            verify_es512(jwk, self.input.as_bytes(), &signature)?;
        } else {
            self.verify_sdk_signature(jwk)?;
        }
        // Never interpret authorization claims before cryptographic verification.
        let payload = URL_SAFE_NO_PAD.decode(self.payload).map_err(|_| INVALID)?;
        serde_json::from_slice(&payload).map_err(|_| INVALID)
    }

    fn verify_sdk_signature(&self, jwk: &Value) -> Result<(), TokenError> {
        let algorithm = self.header.alg.as_str();
        es512::check_key_policy(jwk, algorithm)?;
        if !JwkKeyShape::for_algorithm(algorithm)?.matches(jwk) {
            return Err(INVALID_SIGNATURE);
        }
        let algorithm: Algorithm = algorithm.parse().map_err(|_| INVALID_SIGNATURE)?;
        let jwk: Jwk = serde_json::from_value(jwk.clone()).map_err(|_| INVALID_SIGNATURE)?;
        let key = DecodingKey::from_jwk(&jwk).map_err(|_| INVALID_SIGNATURE)?;
        if crypto::verify(self.signature, self.input.as_bytes(), &key, algorithm)
            .map_err(|_| INVALID_SIGNATURE)?
        {
            Ok(())
        } else {
            Err(INVALID_SIGNATURE)
        }
    }
}

impl JwtTokenVerifier {
    pub fn new(settings: OidcSettings) -> Result<Self, TokenError> {
        settings.validate_bootstrap()?;
        let client = Client::builder()
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(4)
            .build()
            .map_err(|_| CONFIG)?;
        Ok(Self {
            settings: Arc::new(settings),
            client,
            cache: Arc::new(RwLock::new(None)),
            refresh_guard: Arc::new(Mutex::new(())),
        })
    }

    async fn json_response<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<T, TokenError> {
        let response = self.client.get(url).send().await.map_err(|_| UNAVAILABLE)?;
        if !response.status().is_success() {
            return Err(UNAVAILABLE);
        }
        let mut bytes = Vec::new();
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|_| UNAVAILABLE)?;
            if bytes.len() + chunk.len() > MAX_PROVIDER_BYTES {
                return Err(UNAVAILABLE);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)
    }

    async fn fresh_cached_keys(&self, policy: KeyRefresh) -> Option<JwkSet> {
        if !policy.permits_cached() {
            return None;
        }
        self.cache
            .read()
            .await
            .as_ref()
            .filter(|cached| cached.expires > Instant::now())
            .map(|cached| cached.keys.clone())
    }

    async fn read_provider_keys(&self) -> Result<JwkSet, TokenError> {
        let metadata_url = format!(
            "{}/.well-known/openid-configuration",
            self.settings.issuer.trim_end_matches('/')
        );
        let metadata: ProviderMetadata = self.json_response(&metadata_url).await?;
        if metadata.issuer != self.settings.issuer {
            return Err(TokenError {
                reason: "invalid_issuer",
            });
        }
        let uri = permitted_url(&metadata.jwks_uri).map_err(|_| UNAVAILABLE)?;
        let keys: JwkSet = self.json_response(uri.as_ref()).await?;
        if keys.keys.is_empty() || keys.keys.len() > 32 {
            return Err(UNAVAILABLE);
        }
        Ok(keys)
    }

    async fn refresh(&self, policy: KeyRefresh) -> Result<JwkSet, TokenError> {
        if let Some(keys) = self.fresh_cached_keys(policy).await {
            return Ok(keys);
        }
        // Double-check under the single refresh lock; forced rotation ignores cache.
        let _lock = self.refresh_guard.lock().await;
        if let Some(keys) = self.fresh_cached_keys(policy).await {
            return Ok(keys);
        }
        let keys = self.read_provider_keys().await?;
        *self.cache.write().await = Some(CachedKeys {
            expires: Instant::now() + CACHE_LIFETIME,
            keys: keys.clone(),
        });
        Ok(keys)
    }

    pub async fn verify(&self, token: &str) -> Result<VerifiedPrincipal, TokenError> {
        let jwt = SignedJwt::parse(token)?;
        if !self.settings.algorithms.contains(&jwt.header.alg) {
            return Err(TokenError {
                reason: "invalid_algorithm",
            });
        }
        let mut keys = self.refresh(KeyRefresh::PreferCache).await?;
        if keys.find(&jwt.header.kid)?.is_none() {
            keys = self.refresh(KeyRefresh::ForceProvider).await?;
        }
        let jwk = keys.find(&jwt.header.kid)?.ok_or(TokenError {
            reason: "invalid_signature",
        })?;
        let claims = jwt.verify(jwk)?;
        verified_principal(&claims, &self.settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn settings() -> OidcSettings {
        OidcSettings {
            issuer: "http://localhost:9999".into(),
            audience: "project".into(),
            required_role: "tambov".into(),
            roles_claim_path: vec!["roles".into()],
            roles_format: RolesFormat::List,
            roles_organization_id: String::new(),
            algorithms: vec!["RS256".into()],
        }
    }
    fn claim_fixture(settings: &OidcSettings) -> Value {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        json!({
            "iss":settings.issuer.as_str(), "aud":[settings.audience.as_str(), "other"],
            "sub":"user", "client_id":"client", "iat":now-1, "exp":now+300,
            "roles":["tambov"], "scope":"openid offline_access"
        })
    }

    #[test]
    fn jwt_algorithm_to_public_jwk_shape_is_exact() {
        let rsa = JwkKeyShape::for_algorithm("RS256").unwrap();
        assert!(rsa.matches(&json!({"kty":"RSA"})));
        assert!(!rsa.matches(&json!({"kty":"EC","crv":"P-256"})));
        let eddsa = JwkKeyShape::for_algorithm("EdDSA").unwrap();
        assert!(eddsa.matches(&json!({"kty":"OKP","crv":"Ed25519"})));
        assert!(!eddsa.matches(&json!({"kty":"OKP","crv":"Ed448"})));
        assert_eq!(
            JwkKeyShape::for_algorithm("HS256").err(),
            Some(TokenError {
                reason: "invalid_algorithm"
            })
        );
    }

    #[test]
    fn explicit_jwks_refresh_policy_never_reuses_cache_on_missing_kid() {
        assert!(KeyRefresh::PreferCache.permits_cached());
        assert!(!KeyRefresh::ForceProvider.permits_cached());
    }

    #[test]
    fn bootstrap_does_not_accept_insecure_or_symmetric_algorithms() {
        let mut s = settings();
        assert!(JwtTokenVerifier::new(s.clone()).is_ok());
        s.issuer = "http://evil.example".into();
        assert!(JwtTokenVerifier::new(s.clone()).is_err());
        s.issuer = "http://localhost:9999".into();
        s.algorithms = vec!["HS256".into()];
        assert!(JwtTokenVerifier::new(s).is_err());
    }
    #[test]
    fn bootstrap_accepts_the_complete_asymmetric_allowlist() {
        let mut s = settings();
        s.algorithms = ALGORITHMS.iter().map(|name| (*name).to_owned()).collect();
        assert!(JwtTokenVerifier::new(s.clone()).is_ok());
        assert!(s.validate_bootstrap().is_ok());
        s.algorithms.push("none".into());
        assert!(JwtTokenVerifier::new(s.clone()).is_err());
        assert!(s.validate_bootstrap().is_err());
    }

    #[test]
    fn jwt_envelope_rejects_ambiguous_or_unsupported_protected_headers() {
        for header in [
            r#"{"alg":"ES512","alg":"RS256","kid":"fixture"}"#,
            r#"{"alg":"ES512","kid":"fixture","kid":"other"}"#,
            r#"{"alg":"ES512","kid":""}"#,
            r#"{"alg":"ES512","kid":"fixture","crit":["extension"]}"#,
            r#"{"alg":"ES512","kid":"fixture","b64":false}"#,
        ] {
            let token = format!("{}.e30.AA", URL_SAFE_NO_PAD.encode(header));
            assert!(SignedJwt::parse(&token).is_err());
        }
    }

    #[test]
    fn verified_claims_require_exact_issuer_audience_and_timestamps() {
        let s = settings();
        let valid = claim_fixture(&s);
        assert!(verified_principal(&valid, &s).is_ok());
        for name in ["iss", "aud", "sub", "client_id", "iat", "exp", "roles"] {
            let mut malformed = valid.clone();
            malformed.as_object_mut().unwrap().remove(name);
            assert!(verified_principal(&malformed, &s).is_err(), "{name}");
        }
        let mut malformed = valid.clone();
        malformed["aud"] = json!(["project", 1]);
        assert!(verified_principal(&malformed, &s).is_err());
        malformed = valid;
        malformed["exp"] = json!("9999999999");
        assert!(verified_principal(&malformed, &s).is_err());
    }

    #[test]
    fn verified_claims_require_client_and_exact_node_role() {
        let s = settings();
        let mut allowed = claim_fixture(&s);
        allowed["aud"] = json!(s.audience);
        assert_eq!(verified_principal(&allowed, &s).unwrap().subject, "user");
        let forbidden = json!({"roles":["other"]});
        let mut wrong = allowed.clone();
        wrong["roles"] = forbidden["roles"].clone();
        assert_eq!(
            verified_principal(&wrong, &s).unwrap_err().reason,
            "missing_grant"
        );
        wrong = allowed.clone();
        wrong["azp"] = json!("different-client");
        assert_eq!(
            verified_principal(&wrong, &s).unwrap_err().reason,
            "invalid_claims"
        );
    }
}
