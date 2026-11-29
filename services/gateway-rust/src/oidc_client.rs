//! Confidential OIDC relying party for Gateway-owned browser sessions.
//!
//! This module owns the protocol, not cookies, persistence or HTTP routes.
//! Callers must bind each pending login to its initiating browser, consume
//! it exactly once, and never expose the resulting tokens to browser code.

use anyhow::{Context, Result, anyhow, ensure};
use axum::http::Response;
use briareus_oidc_verifier_rs::{ExternalTokenVerifier, VerifiedPrincipal};
use openidconnect::{
    AccessTokenHash, AsyncHttpClient, AuthType, AuthorizationCode, Client, ClientId, ClientSecret,
    CsrfToken, EmptyAdditionalClaims, EmptyAdditionalProviderMetadata, EndpointMaybeSet,
    EndpointNotSet, EndpointSet, HttpRequest, HttpResponse, IssuerUrl, Nonce, OAuth2TokenResponse,
    PkceCodeChallenge, PkceCodeVerifier, ProviderMetadata, RedirectUrl, RefreshToken, Scope,
    StandardErrorResponse, TokenResponse,
    core::{
        CoreAuthDisplay, CoreAuthPrompt, CoreAuthenticationFlow, CoreClaimName, CoreClaimType,
        CoreClientAuthMethod, CoreErrorResponseType, CoreGenderClaim, CoreGrantType,
        CoreJweContentEncryptionAlgorithm, CoreJweKeyManagementAlgorithm, CoreResponseMode,
        CoreResponseType, CoreRevocableToken, CoreRevocationErrorResponse,
        CoreSubjectIdentifierType, CoreTokenIntrospectionResponse, CoreTokenResponse,
        CoreTokenType,
    },
};
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use url::Url;

const LOGIN_LIFETIME: Duration = Duration::from_secs(600);
const MAX_PROVIDER_BODY: usize = 256 * 1024;
const MAX_CALLBACK_FIELD: usize = 4096;

// Keep the SDK's Core protocol types; only the JWK signature backend is extended.
type DiscoveredClient = Client<
    EmptyAdditionalClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    crate::provider_key::ProviderKey,
    CoreAuthPrompt,
    StandardErrorResponse<CoreErrorResponseType>,
    CoreTokenResponse,
    CoreTokenIntrospectionResponse,
    CoreRevocableToken,
    CoreRevocationErrorResponse,
    EndpointSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointNotSet,
    EndpointMaybeSet,
    EndpointMaybeSet,
>;

type IdentityProviderMetadata = ProviderMetadata<
    EmptyAdditionalProviderMetadata,
    CoreAuthDisplay,
    CoreClientAuthMethod,
    CoreClaimName,
    CoreClaimType,
    CoreGrantType,
    CoreJweContentEncryptionAlgorithm,
    CoreJweKeyManagementAlgorithm,
    crate::provider_key::ProviderKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;

#[derive(Clone)]
struct ProviderHttp {
    client: reqwest::Client,
    issuer: Url,
}

#[derive(Debug)]
struct ProviderTransportError;

impl std::fmt::Display for ProviderTransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OIDC provider transport failed")
    }
}

impl std::error::Error for ProviderTransportError {}

fn loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

fn safe_endpoint(url: &Url, issuer: &Url) -> bool {
    url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https"
            || (url.scheme() == "http" && loopback(issuer) && url.origin() == issuer.origin()))
}

impl<'c> AsyncHttpClient<'c> for ProviderHttp {
    type Error = ProviderTransportError;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<HttpResponse, Self::Error>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(async move {
            let url = Url::parse(&request.uri().to_string()).map_err(|_| ProviderTransportError)?;
            if !safe_endpoint(&url, &self.issuer) {
                return Err(ProviderTransportError);
            }
            let (parts, body) = request.into_parts();
            let mut upstream = self
                .client
                .request(parts.method, url)
                .headers(parts.headers)
                .body(body)
                .send()
                .await
                .map_err(|_| ProviderTransportError)?;
            if upstream.status().is_redirection()
                || upstream
                    .content_length()
                    .is_some_and(|n| n > MAX_PROVIDER_BODY as u64)
            {
                return Err(ProviderTransportError);
            }
            let mut builder = Response::builder().status(upstream.status());
            for (key, value) in upstream.headers() {
                builder = builder.header(key, value);
            }
            let mut bytes = Vec::new();
            while let Some(chunk) = upstream.chunk().await.map_err(|_| ProviderTransportError)? {
                if chunk.len() > MAX_PROVIDER_BODY - bytes.len() {
                    return Err(ProviderTransportError);
                }
                bytes.extend_from_slice(&chunk);
            }
            builder.body(bytes).map_err(|_| ProviderTransportError)
        })
    }
}

/// One-use authorization transaction. No Clone or Debug: the verifier and
/// nonce belong only to the Gateway's server-side transaction store.
pub struct PendingLogin {
    state: CsrfToken,
    nonce: Nonce,
    verifier: PkceCodeVerifier,
    deadline: Instant,
}

impl PendingLogin {
    pub fn state(&self) -> &str {
        self.state.secret()
    }

    pub fn check_state(&self, state: &str) -> Result<()> {
        ensure!(Instant::now() < self.deadline, "OIDC transaction expired");
        ensure!(
            !state.is_empty()
                && state.len() <= MAX_CALLBACK_FIELD
                && bool::from(self.state.secret().as_bytes().ct_eq(state.as_bytes())),
            "OIDC callback state mismatch"
        );
        Ok(())
    }

    fn check(&self, state: &str, code: &str) -> Result<()> {
        self.check_state(state)?;
        ensure!(
            !code.is_empty() && code.len() <= MAX_CALLBACK_FIELD,
            "Invalid authorization code"
        );
        Ok(())
    }
}

/// Verified user credentials for server-side storage. Never serialized, logged
/// or returned in browser session/status responses.
pub struct UserTokens {
    access: String,
    refresh: Option<RefreshToken>,
    principal: VerifiedPrincipal,
    locale: Option<String>,
}

impl UserTokens {
    pub fn access_token(&self) -> &str {
        &self.access
    }

    pub fn principal(&self) -> &VerifiedPrincipal {
        &self.principal
    }

    pub fn locale(&self) -> Option<&str> {
        self.locale.as_deref()
    }

    pub fn can_refresh(&self) -> bool {
        self.refresh.is_some()
    }
}

async fn discover_confidential_client(
    issuer: &str,
    client_id: &str,
    client_secret: &str,
) -> Result<(DiscoveredClient, ProviderHttp)> {
    ensure!(
        !client_id.trim().is_empty() && !client_secret.is_empty(),
        "Confidential OIDC client credentials are required"
    );
    let issuer_url = Url::parse(issuer).map_err(|_| anyhow!("Invalid OIDC issuer"))?;
    ensure!(
        safe_endpoint(&issuer_url, &issuer_url) && issuer_url.query().is_none(),
        "OIDC issuer must use trusted HTTPS"
    );
    let http = ProviderHttp {
        client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| anyhow!("Cannot configure OIDC transport"))?,
        issuer: issuer_url.clone(),
    };
    let metadata = IdentityProviderMetadata::discover_async(
        IssuerUrl::new(issuer.to_owned()).map_err(|_| anyhow!("Invalid OIDC issuer"))?,
        &http,
    )
    .await
    .map_err(|_| anyhow!("OIDC discovery failed"))?;
    ensure!(
        safe_endpoint(metadata.authorization_endpoint().url(), &issuer_url)
            && metadata
                .token_endpoint()
                .is_some_and(|uri| safe_endpoint(uri.url(), &issuer_url)),
        "Untrusted OIDC endpoint"
    );
    let client = Client::from_provider_metadata(
        metadata,
        ClientId::new(client_id.to_owned()),
        Some(ClientSecret::new(client_secret.to_owned())),
    )
    .set_auth_type(AuthType::BasicAuth);
    Ok((client, http))
}

/// Only fixed failure categories cross the server-side session boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshFailure {
    Denied,
    Unavailable,
}

/// One confidential OIDC client registration, owned by Gateway.
#[derive(Clone)]
pub struct GatewayOidcClient {
    client: DiscoveredClient,
    http: ProviderHttp,
    client_id: String,
    client_secret: ClientSecret,
    issuer: String,
    scopes: Vec<String>,
    verifier: ExternalTokenVerifier,
}

impl GatewayOidcClient {
    /// Discover trusted provider endpoints. All credentials are explicit
    /// constructor inputs; this capability introduces no additional ENV names.
    pub async fn discover(
        issuer: &str,
        client_id: &str,
        client_secret: &str,
        callback: &str,
        scopes: Vec<String>,
        verifier: ExternalTokenVerifier,
    ) -> Result<Self> {
        let redirect = Url::parse(callback).map_err(|_| anyhow!("Invalid OIDC callback"))?;
        ensure!(
            safe_endpoint(&redirect, &redirect) && redirect.query().is_none(),
            "OIDC callback must use trusted HTTPS"
        );
        let (client, http) = discover_confidential_client(issuer, client_id, client_secret).await?;
        let client = client.set_redirect_uri(
            RedirectUrl::new(callback.to_owned()).map_err(|_| anyhow!("Invalid OIDC callback"))?,
        );
        Ok(Self {
            client,
            http,
            client_id: client_id.to_owned(),
            client_secret: ClientSecret::new(client_secret.to_owned()),
            issuer: issuer.to_owned(),
            scopes,
            verifier,
        })
    }

    pub fn begin(&self) -> (Url, PendingLogin) {
        self.begin_for("en", false)
    }

    pub fn begin_for(&self, locale: &str, select_account: bool) -> (Url, PendingLogin) {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let mut request = self
            .client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(challenge);
        request = request.add_extra_param("ui_locales", if locale == "ru" { "ru" } else { "en" });
        if select_account {
            request = request.add_extra_param("prompt", "select_account");
        }

        // The OIDC library already includes openid.
        for scope in self.scopes.iter().filter(|s| s.as_str() != "openid") {
            request = request.add_scope(Scope::new(scope.clone()));
        }
        let (url, state, nonce) = request.url();
        (
            url,
            PendingLogin {
                state,
                nonce,
                verifier,
                deadline: Instant::now() + LOGIN_LIFETIME,
            },
        )
    }

    async fn verified_access(
        &self,
        response: &CoreTokenResponse,
        subject: &str,
    ) -> Result<VerifiedPrincipal> {
        ensure!(
            response.token_type() == &CoreTokenType::Bearer,
            "Unsupported OAuth token type"
        );
        let token = response.access_token().secret();
        ensure!(
            !token.is_empty() && token.len() <= 16384,
            "Invalid access token"
        );
        let principal = self
            .verifier
            .verify(token)
            .await
            .map_err(|e| anyhow!(e.reason))?;
        ensure!(
            principal.subject == subject && principal.client_id == self.client_id,
            "OIDC access token does not match the authenticated user/client"
        );
        Ok(principal)
    }

    pub async fn complete(
        &self,
        pending: PendingLogin,
        state: &str,
        code: &str,
    ) -> Result<UserTokens> {
        pending.check(state, code)?;
        let response = self
            .client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|_| anyhow!("OIDC token endpoint unavailable"))?
            .set_pkce_verifier(pending.verifier)
            .request_async(&self.http)
            .await
            .map_err(|_| anyhow!("OIDC code exchange failed"))?;
        let id_token = response
            .id_token()
            .context("OIDC provider omitted ID token")?;
        // A callback can arrive after provider signing-key rotation. Refresh
        // trusted metadata/JWKS without replaying the authorization code.
        let (fresh_client, _) = discover_confidential_client(
            &self.issuer,
            &self.client_id,
            self.client_secret.secret(),
        )
        .await?;
        let id_verifier = fresh_client.id_token_verifier();
        let signing_algorithm = id_token
            .signing_alg()
            .map_err(|_| anyhow!("OIDC ID token algorithm rejected"))?;
        ensure!(
            matches!(
                signing_algorithm,
                openidconnect::core::CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256
                    | openidconnect::core::CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha384
                    | openidconnect::core::CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha512
                    | openidconnect::core::CoreJwsSigningAlgorithm::EcdsaP256Sha256
                    | openidconnect::core::CoreJwsSigningAlgorithm::EcdsaP384Sha384
                    | openidconnect::core::CoreJwsSigningAlgorithm::EcdsaP521Sha512
                    | openidconnect::core::CoreJwsSigningAlgorithm::EdDsa
            ),
            "OIDC ID token requires an asymmetric signing algorithm"
        );
        let claims = id_token
            .claims(&id_verifier, &pending.nonce)
            .map_err(|_| anyhow!("OIDC ID token rejected"))?;
        if let Some(expected) = claims.access_token_hash() {
            let actual = AccessTokenHash::from_token(
                response.access_token(),
                id_token
                    .signing_alg()
                    .map_err(|_| anyhow!("OIDC ID token algorithm rejected"))?,
                id_token
                    .signing_key(&id_verifier)
                    .map_err(|_| anyhow!("OIDC ID token key rejected"))?,
            )
            .map_err(|_| anyhow!("OIDC access token hash rejected"))?;
            ensure!(&actual == expected, "OIDC access token hash mismatch");
        }
        let principal = self
            .verified_access(&response, claims.subject().as_str())
            .await?;
        Ok(UserTokens {
            access: response.access_token().secret().to_owned(),
            refresh: response.refresh_token().cloned(),
            principal,
            locale: claims
                .locale()
                .and_then(|tag| match tag.as_str().split(['-', '_']).next() {
                    Some("ru") => Some("ru".into()),
                    Some("en") => Some("en".into()),
                    _ => None,
                }),
        })
    }

    /// Refresh preserves the old bundle on transport failure. The session owner
    /// must serialize refreshes per session and atomically replace the bundle.
    pub async fn refresh(
        &self,
        previous: &UserTokens,
    ) -> std::result::Result<UserTokens, RefreshFailure> {
        let refresh = previous.refresh.as_ref().ok_or(RefreshFailure::Denied)?;
        let response = self
            .client
            .exchange_refresh_token(refresh)
            .map_err(|_| RefreshFailure::Unavailable)?
            .request_async(&self.http)
            .await
            .map_err(|error| {
                if let openidconnect::RequestTokenError::ServerResponse(reply) = error
                    && matches!(
                        reply.error().as_ref(),
                        "invalid_grant"
                            | "invalid_client"
                            | "unauthorized_client"
                            | "access_denied"
                            | "invalid_scope"
                    )
                {
                    return RefreshFailure::Denied;
                }
                RefreshFailure::Unavailable
            })?;
        // Never install unverified credentials. If the exchange succeeded
        // but the new token is invalid, the old refresh may already be spent.
        let principal = self
            .verified_access(&response, &previous.principal.subject)
            .await
            .map_err(|_| RefreshFailure::Denied)?;
        Ok(UserTokens {
            access: response.access_token().secret().to_owned(),
            refresh: response
                .refresh_token()
                .cloned()
                .or_else(|| previous.refresh.clone()),
            principal,
            locale: previous.locale.clone(),
        })
    }

    pub async fn verify_current(
        &self,
        tokens: &UserTokens,
    ) -> Result<VerifiedPrincipal, briareus_oidc_verifier_rs::TokenError> {
        let principal = self.verifier.verify(tokens.access_token()).await?;
        if principal.subject != tokens.principal.subject || principal.client_id != self.client_id {
            return Err(briareus_oidc_verifier_rs::TokenError {
                reason: "invalid_claims",
            });
        }
        Ok(principal)
    }
}

/// An upstream machine access token. It is never a human session or a
/// Briareus internal service credential; it is only sent to the intended API.
pub struct MachineToken {
    secret: String,
    renew_at: Instant,
}

impl MachineToken {
    pub fn secret(&self) -> &str {
        &self.secret
    }
}

/// Standard OAuth 2.0 client credentials on a separate registered identity.
/// Provider-specific scopes belong to the caller's adapter, not this client.
/// Deployment naming and provisioning policy are intentionally not defined here.
#[derive(Clone)]
pub struct ServiceAccountClient {
    client: DiscoveredClient,
    http: ProviderHttp,
    scopes: Vec<String>,
    cached: Arc<tokio::sync::Mutex<Option<Arc<MachineToken>>>>,
}

impl ServiceAccountClient {
    pub async fn discover(
        issuer: &str,
        account_id: &str,
        account_secret: &str,
        scopes: Vec<String>,
    ) -> Result<Self> {
        ensure!(
            !scopes.is_empty()
                && scopes.iter().all(|scope| {
                    !scope.is_empty()
                        && scope
                            .bytes()
                            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
                }),
            "Invalid machine authorization scopes"
        );
        let (client, http) =
            discover_confidential_client(issuer, account_id, account_secret).await?;
        Ok(Self {
            client,
            http,
            scopes,
            cached: Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    /// Serialize acquisition; keep only one bounded-lifetime token in memory.
    pub async fn access_token(&self) -> Result<Arc<MachineToken>> {
        let mut cached = self.cached.lock().await;
        if let Some(token) = cached.as_ref().filter(|t| Instant::now() < t.renew_at) {
            return Ok(token.clone());
        }
        let mut request = self
            .client
            .exchange_client_credentials()
            .map_err(|_| anyhow!("OAuth token endpoint unavailable"))?;
        for scope in &self.scopes {
            request = request.add_scope(Scope::new(scope.clone()));
        }
        let requested_at = Instant::now();
        let response = request
            .request_async(&self.http)
            .await
            .map_err(|_| anyhow!("OAuth service account authentication failed"))?;
        ensure!(
            response.token_type() == &CoreTokenType::Bearer,
            "Unsupported OAuth token type"
        );
        ensure!(
            response.scopes().is_none_or(|granted| self
                .scopes
                .iter()
                .all(|required| { granted.iter().any(|scope| scope.as_str() == required) })),
            "Machine token missing required scope"
        );
        let lifetime = response
            .expires_in()
            .context("Machine token lifetime missing")?;
        ensure!(!lifetime.is_zero(), "Machine token already expired");
        let secret = response.access_token().secret();
        ensure!(
            !secret.is_empty() && secret.len() <= 16384 && !secret.chars().any(char::is_whitespace),
            "Invalid machine access token"
        );
        // Cap cache residence; long provider lifetimes do not become indefinite.
        let lifetime = lifetime.min(Duration::from_secs(3600));
        ensure!(
            requested_at.elapsed() < lifetime,
            "Machine token expired during acquisition"
        );
        let margin = Duration::from_secs(30).min(lifetime / 2);
        let token = Arc::new(MachineToken {
            secret: secret.to_owned(),
            renew_at: requested_at + lifetime - margin,
        });
        *cached = Some(token.clone());
        Ok(token)
    }
}
