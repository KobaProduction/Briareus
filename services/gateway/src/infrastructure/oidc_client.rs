//! Public PKCE OIDC relying party for Gateway-owned browser sessions.
//!
//! This module owns the protocol, not cookies, persistence or HTTP routes.
//! Callers must bind each pending login to its initiating browser, consume
//! it exactly once, and never expose the resulting tokens to browser code.

use anyhow::{Result, anyhow, ensure};
use axum::http::Response;
use briareus_oidc_verifier_rs::{ExternalTokenVerifier, VerifiedPrincipal};
use openidconnect::{
    AccessTokenHash, AsyncHttpClient, AuthType, AuthorizationCode, Client, ClientId, CsrfToken,
    EmptyAdditionalClaims, EmptyAdditionalProviderMetadata, EndpointMaybeSet, EndpointNotSet,
    EndpointSet, HttpRequest, HttpResponse, IssuerUrl, Nonce, OAuth2TokenResponse,
    PkceCodeChallenge, PkceCodeVerifier, ProviderMetadata, RedirectUrl, RefreshToken, Scope,
    StandardErrorResponse, TokenResponse,
    core::{
        CoreAuthDisplay, CoreAuthPrompt, CoreAuthenticationFlow, CoreClaimName, CoreClaimType,
        CoreClientAuthMethod, CoreErrorResponseType, CoreGenderClaim, CoreGrantType, CoreIdToken,
        CoreIdTokenClaims, CoreJweContentEncryptionAlgorithm, CoreJweKeyManagementAlgorithm,
        CoreJwsSigningAlgorithm, CoreResponseMode, CoreResponseType, CoreRevocableToken,
        CoreRevocationErrorResponse, CoreSubjectIdentifierType, CoreTokenIntrospectionResponse,
        CoreTokenResponse, CoreTokenType,
    },
};
use std::{
    future::Future,
    pin::Pin,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use url::Url;

use crate::application::browser_session::TRANSACTION_TTL;
const MAX_PROVIDER_BODY: usize = 256 * 1024;
const MAX_CALLBACK_FIELD: usize = 4096;

// Keep the SDK's Core protocol types; only the JWK signature backend is extended.
type DiscoveredClient = Client<
    EmptyAdditionalClaims,
    CoreAuthDisplay,
    CoreGenderClaim,
    CoreJweContentEncryptionAlgorithm,
    super::provider_key::ProviderKey,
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
    super::provider_key::ProviderKey,
    CoreResponseMode,
    CoreResponseType,
    CoreSubjectIdentifierType,
>;

type GatewayIdTokenVerifier<'a> =
    openidconnect::IdTokenVerifier<'a, super::provider_key::ProviderKey>;

struct AuthorizationExchange {
    response: CoreTokenResponse,
    nonce: Nonce,
}

struct VerifiedIdentity {
    subject: String,
    locale: Option<String>,
}

fn validate_id_token_algorithm(id_token: &CoreIdToken) -> Result<(), ExchangeFailure> {
    let algorithm = id_token
        .signing_alg()
        .map_err(|_| ExchangeFailure::IdTokenAlgorithm)?;
    if !matches!(
        algorithm,
        CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha256
            | CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha384
            | CoreJwsSigningAlgorithm::RsaSsaPkcs1V15Sha512
            | CoreJwsSigningAlgorithm::EcdsaP256Sha256
            | CoreJwsSigningAlgorithm::EcdsaP384Sha384
            | CoreJwsSigningAlgorithm::EcdsaP521Sha512
            | CoreJwsSigningAlgorithm::EdDsa
    ) {
        return Err(ExchangeFailure::IdTokenAlgorithm);
    }
    Ok(())
}

fn classify_id_token_claims_error(
    error: openidconnect::ClaimsVerificationError,
) -> ExchangeFailure {
    use openidconnect::ClaimsVerificationError as Error;
    match error {
        Error::InvalidAudience(_) => ExchangeFailure::IdTokenAudience,
        Error::InvalidIssuer(_) => ExchangeFailure::IdTokenIssuer,
        Error::InvalidNonce(_) => ExchangeFailure::IdTokenNonce,
        Error::Expired(_) => ExchangeFailure::IdTokenExpired,
        Error::SignatureVerification(_) => ExchangeFailure::IdTokenSignature,
        _ => ExchangeFailure::IdTokenClaims,
    }
}

fn validate_id_token_authority(
    claims: &CoreIdTokenClaims,
    client_id: &str,
    project_audience: Option<&str>,
) -> Result<(), ExchangeFailure> {
    let azp = claims.authorized_party().map(|value| value.as_str());
    if azp.is_some_and(|value| value != client_id) {
        return Err(ExchangeFailure::IdTokenAuthorizedParty);
    }
    if let Some(project) = project_audience {
        if azp != Some(client_id) || !claims.audiences().iter().any(|aud| aud.as_str() == project) {
            return Err(ExchangeFailure::IdTokenProjectBinding);
        }
        if claims.access_token_hash().is_none() {
            return Err(ExchangeFailure::IdTokenAccessHashMissing);
        }
    }
    Ok(())
}

fn verify_access_token_hash(
    response: &CoreTokenResponse,
    id_token: &CoreIdToken,
    verifier: &GatewayIdTokenVerifier<'_>,
    claims: &CoreIdTokenClaims,
) -> Result<(), ExchangeFailure> {
    let Some(expected) = claims.access_token_hash() else {
        return Ok(());
    };
    let algorithm = id_token
        .signing_alg()
        .map_err(|_| ExchangeFailure::IdTokenAlgorithm)?;
    let key = id_token
        .signing_key(verifier)
        .map_err(|_| ExchangeFailure::IdTokenSignature)?;
    let actual = AccessTokenHash::from_token(response.access_token(), algorithm, key)
        .map_err(|_| ExchangeFailure::IdTokenAccessHash)?;
    if &actual != expected {
        return Err(ExchangeFailure::IdTokenAccessHash);
    }
    Ok(())
}

fn verified_identity(claims: &CoreIdTokenClaims) -> VerifiedIdentity {
    VerifiedIdentity {
        subject: claims.subject().as_str().to_owned(),
        locale: id_token_locale(claims),
    }
}

fn id_token_locale(claims: &CoreIdTokenClaims) -> Option<String> {
    claims
        .locale()
        .and_then(|tag| match tag.as_str().split(['-', '_']).next() {
            Some("ru") => Some("ru".into()),
            Some("en") => Some("en".into()),
            _ => None,
        })
}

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
    url.host_str().is_some_and(|host| {
        matches!(host, "localhost" | "127.0.0.1" | "[::1]") || host.ends_with(".localhost")
    })
}

fn safe_endpoint(url: &Url, issuer: &Url) -> bool {
    url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https"
            || (url.scheme() == "http" && loopback(issuer) && url.origin() == issuer.origin()))
}

fn validate_provider_response(upstream: &reqwest::Response) -> Result<(), ProviderTransportError> {
    if upstream.status().is_redirection()
        || upstream
            .content_length()
            .is_some_and(|n| n > MAX_PROVIDER_BODY as u64)
    {
        return Err(ProviderTransportError);
    }
    Ok(())
}

async fn bounded_provider_response(
    mut upstream: reqwest::Response,
) -> std::result::Result<HttpResponse, ProviderTransportError> {
    validate_provider_response(&upstream)?;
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
}

impl ProviderHttp {
    async fn execute(
        &self,
        request: HttpRequest,
    ) -> std::result::Result<HttpResponse, ProviderTransportError> {
        let url = Url::parse(&request.uri().to_string()).map_err(|_| ProviderTransportError)?;
        if !safe_endpoint(&url, &self.issuer) {
            return Err(ProviderTransportError);
        }
        let (parts, body) = request.into_parts();
        let upstream = self
            .client
            .request(parts.method, url)
            .headers(parts.headers)
            .body(body)
            .send()
            .await
            .map_err(|_| ProviderTransportError)?;
        bounded_provider_response(upstream).await
    }
}
impl<'c> AsyncHttpClient<'c> for ProviderHttp {
    type Error = ProviderTransportError;
    type Future =
        Pin<Box<dyn Future<Output = std::result::Result<HttpResponse, Self::Error>> + Send + 'c>>;

    fn call(&'c self, request: HttpRequest) -> Self::Future {
        Box::pin(self.execute(request))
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
    fn new(state: CsrfToken, nonce: Nonce, verifier: PkceCodeVerifier) -> Self {
        Self {
            state,
            nonce,
            verifier,
            deadline: Instant::now() + TRANSACTION_TTL,
        }
    }

    pub fn state(&self) -> &str {
        self.state.secret()
    }

    pub fn check_state(&self, state: &str) -> Result<(), ExchangeFailure> {
        if Instant::now() >= self.deadline {
            return Err(ExchangeFailure::TransactionExpired);
        }
        if state.is_empty()
            || state.len() > MAX_CALLBACK_FIELD
            || !bool::from(self.state.secret().as_bytes().ct_eq(state.as_bytes()))
        {
            return Err(ExchangeFailure::InvalidState);
        }
        Ok(())
    }

    fn check(&self, state: &str, code: &str) -> Result<(), ExchangeFailure> {
        self.check_state(state)?;
        if code.is_empty() || code.len() > MAX_CALLBACK_FIELD {
            return Err(ExchangeFailure::InvalidCode);
        }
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

fn trusted_issuer(issuer: &str) -> Result<Url> {
    let url = Url::parse(issuer).map_err(|_| anyhow!("Invalid OIDC issuer"))?;
    ensure!(
        safe_endpoint(&url, &url) && url.query().is_none(),
        "OIDC issuer must use trusted HTTPS"
    );
    Ok(url)
}

fn provider_http(issuer: Url) -> Result<ProviderHttp> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| anyhow!("Cannot configure OIDC transport"))?;
    Ok(ProviderHttp { client, issuer })
}

async fn trusted_metadata(issuer: &str, http: &ProviderHttp) -> Result<IdentityProviderMetadata> {
    let metadata = IdentityProviderMetadata::discover_async(
        IssuerUrl::new(issuer.to_owned()).map_err(|_| anyhow!("Invalid OIDC issuer"))?,
        http,
    )
    .await
    .map_err(|_| anyhow!("OIDC discovery failed"))?;
    ensure!(
        safe_endpoint(metadata.authorization_endpoint().url(), &http.issuer)
            && metadata
                .token_endpoint()
                .is_some_and(|uri| safe_endpoint(uri.url(), &http.issuer)),
        "Untrusted OIDC endpoint"
    );
    Ok(metadata)
}

async fn discover_public_client(
    issuer: &str,
    client_id: &str,
) -> Result<(DiscoveredClient, ProviderHttp)> {
    ensure!(
        !client_id.trim().is_empty(),
        "Registered public OIDC client ID is required"
    );
    let http = provider_http(trusted_issuer(issuer)?)?;
    let metadata = trusted_metadata(issuer, &http).await?;
    let client =
        Client::from_provider_metadata(metadata, ClientId::new(client_id.to_owned()), None)
            .set_auth_type(AuthType::RequestBody);
    Ok((client, http))
}

pub use crate::application::browser_login::ExchangeFailure;
use crate::application::browser_login::{BrowserLoginProvider, LoginLocale, LoginOptions};
pub use crate::application::browser_session::RefreshFailure;
use crate::application::browser_session::{
    SessionTokenProvider, SessionTokens, VerificationFailure,
};

/// Existing public PKCE registration, with server-owned transaction and token storage.
#[derive(Clone)]
pub struct GatewayOidcClient {
    client: DiscoveredClient,
    http: ProviderHttp,
    client_id: String,
    issuer: String,
    scopes: Vec<String>,
    project_audience: Option<String>,
    verifier: ExternalTokenVerifier,
}

pub struct OidcBrowserRegistration<'a> {
    pub issuer: &'a str,
    pub client_id: &'a str,
    pub callback: &'a str,
}

fn trusted_callback(callback: &str) -> Result<RedirectUrl> {
    let url = Url::parse(callback).map_err(|_| anyhow!("Invalid OIDC callback"))?;
    ensure!(
        safe_endpoint(&url, &url) && url.query().is_none(),
        "OIDC callback must use trusted HTTPS"
    );
    RedirectUrl::new(callback.to_owned()).map_err(|_| anyhow!("Invalid OIDC callback"))
}

fn refresh_denied(code: &CoreErrorResponseType) -> bool {
    matches!(
        code,
        CoreErrorResponseType::InvalidGrant
            | CoreErrorResponseType::InvalidClient
            | CoreErrorResponseType::UnauthorizedClient
            | CoreErrorResponseType::InvalidScope
    ) || matches!(code, CoreErrorResponseType::Extension(value) if value == "access_denied")
}

impl GatewayOidcClient {
    /// Discover trusted provider endpoints without implicit ENV inputs.
    pub async fn discover(
        registration: OidcBrowserRegistration<'_>,
        scopes: Vec<String>,
        project_audience: Option<&str>,
        verifier: ExternalTokenVerifier,
    ) -> Result<Self> {
        let callback = trusted_callback(registration.callback)?;
        let (client, http) =
            discover_public_client(registration.issuer, registration.client_id).await?;
        Ok(Self {
            client: client.set_redirect_uri(callback),
            http,
            client_id: registration.client_id.to_owned(),
            issuer: registration.issuer.to_owned(),
            scopes,
            project_audience: project_audience.map(str::to_owned),
            verifier,
        })
    }

    pub fn begin(&self) -> (Url, PendingLogin) {
        self.begin_for(LoginLocale::English, false)
    }

    fn begin_for(&self, locale: LoginLocale, select_account: bool) -> (Url, PendingLogin) {
        let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
        let mut request = self
            .client
            .authorize_url(
                CoreAuthenticationFlow::AuthorizationCode,
                CsrfToken::new_random,
                Nonce::new_random,
            )
            .set_pkce_challenge(challenge);
        request = request.add_extra_param("ui_locales", locale.as_str());
        if select_account {
            request = request.add_extra_param("prompt", "select_account");
        }
        for scope in self.scopes.iter().filter(|s| s.as_str() != "openid") {
            request = request.add_scope(Scope::new(scope.clone()));
        }
        let (url, state, nonce) = request.url();
        (url, PendingLogin::new(state, nonce, verifier))
    }

    async fn verified_access(
        &self,
        response: &CoreTokenResponse,
        subject: &str,
    ) -> Result<VerifiedPrincipal, ExchangeFailure> {
        if response.token_type() != &CoreTokenType::Bearer {
            return Err(ExchangeFailure::AccessTokenType);
        }
        let token = response.access_token().secret();
        if token.is_empty() || token.len() > 16384 {
            return Err(ExchangeFailure::AccessTokenInvalid);
        }
        let principal = self
            .verifier
            .verify(token)
            .await
            .map_err(classify_access_error)?;
        if principal.subject != subject || principal.client_id != self.client_id {
            return Err(ExchangeFailure::AccessTokenIdentity);
        }
        Ok(principal)
    }

    fn id_token_verifier<'a>(&self, client: &'a DiscoveredClient) -> GatewayIdTokenVerifier<'a> {
        let verifier = client.id_token_verifier();
        if self.project_audience.is_some() {
            verifier.set_other_audience_verifier_fn(|aud| {
                !aud.is_empty() && aud.len() <= MAX_CALLBACK_FIELD
            })
        } else {
            verifier
        }
    }

    async fn exchange_authorization_code(
        &self,
        pending: PendingLogin,
        code: &str,
    ) -> Result<AuthorizationExchange, ExchangeFailure> {
        let PendingLogin {
            nonce, verifier, ..
        } = pending;
        let response = self
            .client
            .exchange_code(AuthorizationCode::new(code.to_owned()))
            .map_err(|_| ExchangeFailure::ProviderUnavailable)?
            .set_pkce_verifier(verifier)
            .request_async(&self.http)
            .await
            .map_err(|_| ExchangeFailure::CodeExchange)?;
        Ok(AuthorizationExchange { response, nonce })
    }

    async fn verify_identity_token(
        &self,
        response: &CoreTokenResponse,
        nonce: &Nonce,
    ) -> Result<VerifiedIdentity, ExchangeFailure> {
        let id_token = response.id_token().ok_or(ExchangeFailure::IdTokenMissing)?;
        let (fresh_client, _) = discover_public_client(&self.issuer, &self.client_id)
            .await
            .map_err(|_| ExchangeFailure::ProviderUnavailable)?;
        let verifier = self.id_token_verifier(&fresh_client);
        validate_id_token_algorithm(id_token)?;
        let claims = id_token
            .claims(&verifier, nonce)
            .map_err(classify_id_token_claims_error)?;
        validate_id_token_authority(claims, &self.client_id, self.project_audience.as_deref())?;
        verify_access_token_hash(response, id_token, &verifier, claims)?;
        Ok(verified_identity(claims))
    }

    pub async fn complete(
        &self,
        pending: PendingLogin,
        state: &str,
        code: &str,
    ) -> Result<UserTokens, ExchangeFailure> {
        pending.check(state, code)?;
        let exchange = self.exchange_authorization_code(pending, code).await?;
        let identity = self
            .verify_identity_token(&exchange.response, &exchange.nonce)
            .await?;
        let principal = self
            .verified_access(&exchange.response, &identity.subject)
            .await?;
        Ok(UserTokens {
            access: exchange.response.access_token().secret().to_owned(),
            refresh: exchange.response.refresh_token().cloned(),
            principal,
            locale: identity.locale,
        })
    }

    async fn exchange_refresh(
        &self,
        refresh: &RefreshToken,
    ) -> std::result::Result<CoreTokenResponse, RefreshFailure> {
        self.client
            .exchange_refresh_token(refresh)
            .map_err(|_| RefreshFailure::Unavailable)?
            .request_async(&self.http)
            .await
            .map_err(|error| match error {
                openidconnect::RequestTokenError::ServerResponse(reply)
                    if refresh_denied(reply.error()) =>
                {
                    RefreshFailure::Denied
                }
                _ => RefreshFailure::Unavailable,
            })
    }

    /// Preserve the old bundle on transport failure; never install unverified credentials.
    pub async fn refresh(
        &self,
        previous: &UserTokens,
    ) -> std::result::Result<UserTokens, RefreshFailure> {
        let refresh = previous.refresh.as_ref().ok_or(RefreshFailure::Denied)?;
        let response = self.exchange_refresh(refresh).await?;
        // A successful exchange can spend the old refresh token.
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

impl SessionTokens for UserTokens {
    fn principal(&self) -> &VerifiedPrincipal {
        self.principal()
    }
    fn can_refresh(&self) -> bool {
        self.can_refresh()
    }
    fn locale(&self) -> Option<&str> {
        self.locale()
    }
}

impl SessionTokenProvider for GatewayOidcClient {
    type Tokens = UserTokens;
    async fn refresh(&self, previous: &UserTokens) -> Result<UserTokens, RefreshFailure> {
        GatewayOidcClient::refresh(self, previous).await
    }
    async fn verify_current(
        &self,
        tokens: &UserTokens,
    ) -> Result<VerifiedPrincipal, VerificationFailure> {
        GatewayOidcClient::verify_current(self, tokens)
            .await
            .map_err(VerificationFailure::from)
    }
}

// The shared verifier currently exposes fixed reason strings. Decode them
// at this single adapter boundary, never inspect formatted error messages.
impl From<briareus_oidc_verifier_rs::TokenError> for VerificationFailure {
    fn from(error: briareus_oidc_verifier_rs::TokenError) -> Self {
        match error.reason {
            "provider_unavailable"
            | "discovery_failed"
            | "introspection_failed"
            | "invalid_machine_credential" => Self::Unavailable,
            "expired" => Self::Expired,
            "missing_grant" => Self::MissingGrant,
            "invalid_claims" => Self::InvalidClaims,
            "invalid_audience" => Self::InvalidAudience,
            _ => Self::Rejected,
        }
    }
}

fn classify_access_error(error: briareus_oidc_verifier_rs::TokenError) -> ExchangeFailure {
    match VerificationFailure::from(error) {
        VerificationFailure::Unavailable => ExchangeFailure::ProviderUnavailable,
        VerificationFailure::MissingGrant => ExchangeFailure::MissingGrant,
        VerificationFailure::InvalidClaims => ExchangeFailure::AccessTokenClaims,
        VerificationFailure::InvalidAudience => ExchangeFailure::AccessTokenAudience,
        VerificationFailure::Expired | VerificationFailure::Rejected => {
            ExchangeFailure::TokenVerification
        }
    }
}

impl BrowserLoginProvider for GatewayOidcClient {
    type Transaction = PendingLogin;

    fn begin_login(&self, options: &LoginOptions) -> (Url, Self::Transaction) {
        self.begin_for(options.locale, options.select_account)
    }

    fn check_state(&self, transaction: &PendingLogin, state: &str) -> Result<(), ExchangeFailure> {
        transaction.check_state(state)
    }

    async fn complete_login(
        &self,
        transaction: PendingLogin,
        state: &str,
        code: &str,
    ) -> Result<UserTokens, ExchangeFailure> {
        self.complete(transaction, state, code).await
    }
}

/// Cryptographically random, URL-safe browser identifiers; the application
/// receives only this generator, not the SDK or its secret types.
pub(crate) fn random_session_id() -> String {
    CsrfToken::new_random_len(32).secret().to_owned()
}
