//! Optional RFC 7662 verification for opaque access tokens. Secrets remain
//! exclusively in process memory; cache indexes contain only SHA-256 digests.
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use reqwest::{Client, Response, redirect::Policy};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, OnceCell};

use crate::{
    CONFIG, INVALID, MachineCredential, OidcSettings, TokenError, UNAVAILABLE, VerifiedPrincipal,
    machine_credential::ASSERTION_TYPE, permitted_url, verified_principal,
};

const RESPONSE_BYTES: usize = 65536;
const TOKEN_BYTES: usize = 16384;
const CACHE_CAPACITY: usize = 256;
const RESULT_TTL: Duration = Duration::from_secs(30);
const METADATA_TTL: Duration = Duration::from_secs(300);
const MAX_FLIGHTS: usize = CACHE_CAPACITY;
type Flight = OnceCell<Result<VerifiedPrincipal, TokenError>>;

/// A bounded hash of an opaque token, never the bearer itself.
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct TokenFingerprint([u8; 32]);

impl TokenFingerprint {
    fn from_token(token: &str) -> Result<Self, TokenError> {
        if token.is_empty() || token.len() > TOKEN_BYTES {
            return Err(INVALID);
        }
        Ok(Self(Sha256::digest(token.as_bytes()).into()))
    }
}

struct CachedIntrospectionEndpoint {
    expires_at: Instant,
    url: String,
}

impl CachedIntrospectionEndpoint {
    fn valid_url(&self) -> Option<&str> {
        (self.expires_at > Instant::now()).then_some(self.url.as_str())
    }
}

#[derive(Default)]
struct PrincipalCache {
    entries: HashMap<TokenFingerprint, (Instant, VerifiedPrincipal)>,
    recent: VecDeque<TokenFingerprint>,
}

impl PrincipalCache {
    fn lookup(&mut self, id: &TokenFingerprint) -> Option<VerifiedPrincipal> {
        if let Some((valid_until, principal)) = self.entries.get(id)
            && *valid_until > Instant::now()
            && principal.expires_at > unix_now()
        {
            let selected = principal.clone();
            self.recent.retain(|record| record != id);
            self.recent.push_back(*id);
            return Some(selected);
        }
        self.entries.remove(id);
        self.recent.retain(|record| record != id);
        None
    }

    fn insert(&mut self, id: TokenFingerprint, value: VerifiedPrincipal) {
        if self.entries.contains_key(&id) {
            self.recent.retain(|record| record != &id);
        } else if self.entries.len() >= CACHE_CAPACITY
            && let Some(old) = self.recent.pop_front()
        {
            self.entries.remove(&old);
        }
        self.entries
            .insert(id, (Instant::now() + RESULT_TTL, value));
        self.recent.push_back(id);
    }
}

fn unix_now() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(u64::MAX, |duration| duration.as_secs())
}

#[derive(Clone)]
pub struct IntrospectionVerifier {
    settings: Arc<OidcSettings>,
    client: Client,
    credential: Arc<MachineCredential>,
    endpoint: Arc<Mutex<Option<CachedIntrospectionEndpoint>>>,
    cache: Arc<Mutex<PrincipalCache>>,
    flights: Arc<Mutex<HashMap<TokenFingerprint, Weak<Flight>>>>,
}

fn bounded_introspection_client() -> Result<Client, TokenError> {
    Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(4)
        .build()
        .map_err(|_| CONFIG)
}

/// Accept only the exact issuer metadata and a same-origin private endpoint.
fn validated_introspection_endpoint(
    metadata: &Value,
    issuer_url: &str,
) -> Result<String, TokenError> {
    if metadata.get("issuer").and_then(Value::as_str) != Some(issuer_url) {
        return Err(TokenError {
            reason: "invalid_issuer",
        });
    }
    let endpoint = metadata
        .get("introspection_endpoint")
        .and_then(Value::as_str)
        .ok_or(UNAVAILABLE)?;
    let url = permitted_url(endpoint).map_err(|_| UNAVAILABLE)?;
    let issuer = permitted_url(issuer_url).map_err(|_| UNAVAILABLE)?;
    if url.origin() != issuer.origin() {
        return Err(UNAVAILABLE);
    }
    Ok(url.as_str().to_owned())
}

impl IntrospectionVerifier {
    pub fn new(settings: OidcSettings, credential: MachineCredential) -> Result<Self, TokenError> {
        settings.validate_bootstrap()?;
        if credential.client_id() == settings.audience {
            return Err(TokenError {
                reason: "invalid_machine_credential",
            });
        }
        Ok(Self {
            settings: Arc::new(settings),
            client: bounded_introspection_client()?,
            credential: Arc::new(credential),
            endpoint: Arc::new(Mutex::new(None)),
            cache: Arc::new(Mutex::new(PrincipalCache::default())),
            flights: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    async fn read_bounded(response: Response, code: &'static str) -> Result<Value, TokenError> {
        let failed = TokenError { reason: code };
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|n| n > RESPONSE_BYTES as u64)
        {
            return Err(failed);
        }
        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| failed)?;
            if bytes.len().saturating_add(chunk.len()) > RESPONSE_BYTES {
                return Err(failed);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| failed)
    }

    async fn discovery_metadata(&self) -> Result<Value, TokenError> {
        let metadata_url = format!(
            "{}/.well-known/openid-configuration",
            self.settings.issuer.trim_end_matches('/')
        );
        let response = self
            .client
            .get(metadata_url)
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        Self::read_bounded(response, "provider_unavailable").await
    }

    async fn discover_endpoint(&self) -> Result<String, TokenError> {
        let metadata = self.discovery_metadata().await?;
        validated_introspection_endpoint(&metadata, &self.settings.issuer)
    }

    async fn introspection_endpoint(&self) -> Result<String, TokenError> {
        let mut cached = self.endpoint.lock().await;
        if let Some(url) = cached
            .as_ref()
            .and_then(CachedIntrospectionEndpoint::valid_url)
        {
            return Ok(url.to_owned());
        }
        let url = self.discover_endpoint().await?;
        *cached = Some(CachedIntrospectionEndpoint {
            expires_at: Instant::now() + METADATA_TTL,
            url: url.clone(),
        });
        Ok(url)
    }

    async fn verification_flight(
        &self,
        fingerprint: TokenFingerprint,
    ) -> Result<Arc<Flight>, TokenError> {
        let mut flights = self.flights.lock().await;
        if let Some(existing) = flights.get(&fingerprint).and_then(Weak::upgrade) {
            return Ok(existing);
        }
        flights.retain(|_, flight| flight.strong_count() > 0);
        if flights.len() >= MAX_FLIGHTS {
            return Err(UNAVAILABLE);
        }
        let flight = Arc::new(Flight::new());
        flights.insert(fingerprint, Arc::downgrade(&flight));
        Ok(flight)
    }

    async fn verify_and_cache(
        &self,
        token: &str,
        fingerprint: TokenFingerprint,
    ) -> Result<VerifiedPrincipal, TokenError> {
        // A preceding flight may have filled the TTL cache before this flight.
        if let Some(principal) = self.cache.lock().await.lookup(&fingerprint) {
            return Ok(principal);
        }
        let principal = self.verify_uncached(token).await?;
        self.cache
            .lock()
            .await
            .insert(fingerprint, principal.clone());
        Ok(principal)
    }

    pub async fn verify(&self, token: &str) -> Result<VerifiedPrincipal, TokenError> {
        let fingerprint = TokenFingerprint::from_token(token)?;
        if let Some(principal) = self.cache.lock().await.lookup(&fingerprint) {
            return Ok(principal);
        }
        // Identical tokens share one flight, but distinct tokens are independent.
        let flight = self.verification_flight(fingerprint).await?;
        let principal = flight
            .get_or_init(|| self.verify_and_cache(token, fingerprint))
            .await
            .clone()?;
        if principal.expires_at <= unix_now() {
            return Err(TokenError { reason: "expired" });
        }
        Ok(principal)
    }

    async fn introspect_token(&self, token: &str) -> Result<Value, TokenError> {
        let url = self.introspection_endpoint().await?;
        let assertion = self.credential.assertion(&self.settings.issuer)?;
        let response = self
            .client
            .post(&url)
            .form(&[
                ("token", token),
                ("token_type_hint", "access_token"),
                ("client_assertion_type", ASSERTION_TYPE),
                ("client_assertion", assertion.as_str()),
            ])
            .send()
            .await
            .map_err(|_| UNAVAILABLE)?;
        Self::read_bounded(response, "introspection_failed").await
    }

    async fn verify_uncached(&self, token: &str) -> Result<VerifiedPrincipal, TokenError> {
        let value = self.introspect_token(token).await?;
        require_active_token(&value)?;
        verified_principal(&value, &self.settings)
    }
}

fn require_active_token(value: &Value) -> Result<(), TokenError> {
    match value.get("active") {
        Some(Value::Bool(true)) => Ok(()),
        Some(Value::Bool(false)) => Err(TokenError { reason: "inactive" }),
        _ => Err(INVALID),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fingerprint(index: usize) -> TokenFingerprint {
        let mut bytes = [0u8; 32];
        bytes[..8].copy_from_slice(&(index as u64).to_le_bytes());
        TokenFingerprint(bytes)
    }

    fn fixture_principal() -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: "fixture".into(),
            username: "fixture".into(),
            display_name: "Fixture".into(),
            roles: vec!["tambov".into()],
            client_id: "client".into(),
            expires_at: unix_now() + 120,
            scopes: vec![],
        }
    }

    #[test]
    fn bounded_principal_cache_lru_eviction_and_timeout() {
        let mut cache = PrincipalCache::default();
        for n in 0..(CACHE_CAPACITY + 20) {
            cache.insert(fingerprint(n), fixture_principal());
        }
        assert_eq!(cache.entries.len(), CACHE_CAPACITY);
        assert!(cache.lookup(&fingerprint(0)).is_none());
        let latest = fingerprint(CACHE_CAPACITY + 19);
        assert!(cache.lookup(&latest).is_some());
        cache.entries.get_mut(&latest).unwrap().0 = Instant::now() - Duration::from_secs(1);
        assert!(cache.lookup(&latest).is_none());
    }

    #[test]
    fn opaque_cache_fingerprint_rejects_bad_tokens_and_is_not_bearer_text() {
        assert_eq!(TokenFingerprint::from_token("").err(), Some(INVALID));
        assert_eq!(
            TokenFingerprint::from_token(&"x".repeat(TOKEN_BYTES + 1)).err(),
            Some(INVALID)
        );
        let one = TokenFingerprint::from_token("opaque-A").unwrap();
        let other = TokenFingerprint::from_token("opaque-B").unwrap();
        assert!(one != other);
        assert!(one.0 != [0u8; 32]);
    }

    #[test]
    fn discovery_accepts_only_same_origin_without_embedded_secrets() {
        let issuer = "https://issuer.example/realm";
        let valid =
            json!({"issuer":issuer,"introspection_endpoint":"https://issuer.example/introspect"});
        assert_eq!(
            validated_introspection_endpoint(&valid, issuer).unwrap(),
            "https://issuer.example/introspect"
        );
        let foreign =
            json!({"issuer":issuer,"introspection_endpoint":"https://other.example/introspect"});
        assert_eq!(
            validated_introspection_endpoint(&foreign, issuer),
            Err(UNAVAILABLE)
        );
        let embedded = json!({"issuer":issuer,"introspection_endpoint":"https://user:pass@issuer.example/introspect"});
        assert_eq!(
            validated_introspection_endpoint(&embedded, issuer),
            Err(UNAVAILABLE)
        );
    }

    #[test]
    fn discovery_rejects_mismatched_issuer_before_endpoint() {
        let issuer = "https://issuer.example/realm";
        let wrong_issuer = json!({"issuer":"https://other.example","introspection_endpoint":"https://issuer.example/introspect"});
        assert_eq!(
            validated_introspection_endpoint(&wrong_issuer, issuer)
                .unwrap_err()
                .reason,
            "invalid_issuer"
        );
    }

    #[test]
    fn introspection_requires_explicit_boolean_active_before_claims() {
        assert_eq!(require_active_token(&json!({"active":true})), Ok(()));
        assert_eq!(
            require_active_token(&json!({"active":false}))
                .unwrap_err()
                .reason,
            "inactive"
        );
        for value in [json!({"active":"true"}), json!({}), json!({"active":null})] {
            assert_eq!(require_active_token(&value), Err(INVALID));
        }
    }
}
