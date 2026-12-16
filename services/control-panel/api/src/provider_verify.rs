//! Read-only provider verification; credentials never follow redirects.
use crate::{
    accounts::{AuthType, Provider, ResolvedAccount},
    policies::CommitIdentity,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{error::Error as StdError, time::Duration};
use thiserror::Error;

// Only fixed categories and observed numeric statuses leave the verifier.
// Provider bodies and reqwest error strings may contain sensitive material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("{kind}")]
pub struct VerifyError {
    pub kind: VerifyErrorKind,
    pub provider_status: Option<u16>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum VerifyErrorKind {
    #[error("The provider rejected the token; check its validity, expiry and revocation.")]
    TokenRejected,
    #[error("The provider reports that the token has expired. Issue a new token.")]
    TokenExpired,
    #[error("The provider reports that the token was revoked. Issue a new token.")]
    TokenRevoked,
    #[error("The provider rejected GitHub App authentication. Check the App ID and private key.")]
    AppRejected,
    #[error("Access denied by the provider. Check token permissions and provider policies.")]
    Forbidden,
    #[error(
        "The provider API endpoint was not found or is not accessible. Check the base URL and authorization."
    )]
    NotFound,
    #[error("The provider rate limit was reached. Try again later.")]
    RateLimited,
    #[error("The provider returned a server error.")]
    ServerError,
    #[error("The provider returned an unexpected HTTP status.")]
    HttpError,
    #[error(
        "The provider redirected the request. Redirects are blocked to protect credentials; check the base URL."
    )]
    Redirect,
    #[error("The provider request timed out.")]
    Timeout,
    #[error(
        "TLS verification or negotiation failed. Check the certificate, trust chain and hostname."
    )]
    Tls,
    #[error("Could not connect to the provider. Check its address, DNS and network availability.")]
    Connect,
    #[error("The provider connection failed while sending or receiving data.")]
    Transport,
    #[error("The configured CA certificate is invalid.")]
    InvalidCa,
    #[error("GitHub App ID must be numeric.")]
    InvalidAppId,
    #[error("Invalid GitHub App RSA private key. Use the PEM file, not the Client secret.")]
    InvalidPrivateKey,
    #[error("Could not initialize the provider HTTP client. Check the connection configuration.")]
    ClientConfiguration,
    #[error("The provider returned an invalid or unexpected response.")]
    InvalidResponse,
    #[error("The provider response exceeded the verification size limit.")]
    ResponseTooLarge,
}
impl VerifyErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::TokenRejected => "provider_token_rejected",
            Self::TokenExpired => "provider_token_expired",
            Self::TokenRevoked => "provider_token_revoked",
            Self::AppRejected => "provider_app_rejected",
            Self::Forbidden => "provider_permission_denied",
            Self::NotFound => "provider_endpoint_not_found",
            Self::RateLimited => "provider_rate_limited",
            Self::ServerError => "provider_server_error",
            Self::HttpError => "provider_http_error",
            Self::Redirect => "provider_redirect_blocked",
            Self::Timeout => "provider_timeout",
            Self::Tls => "provider_tls_error",
            Self::Connect => "provider_connect_error",
            Self::Transport => "provider_transport_error",
            Self::InvalidCa => "provider_invalid_ca",
            Self::InvalidAppId => "provider_invalid_app_id",
            Self::InvalidPrivateKey => "provider_invalid_private_key",
            Self::ClientConfiguration => "provider_client_configuration",
            Self::InvalidResponse => "provider_invalid_response",
            Self::ResponseTooLarge => "provider_response_too_large",
        }
    }
}
impl From<VerifyErrorKind> for VerifyError {
    fn from(kind: VerifyErrorKind) -> Self {
        Self {
            kind,
            provider_status: None,
        }
    }
}
fn tls_error(error: &(dyn StdError + 'static), depth: usize) -> bool {
    if depth >= 16 {
        return false;
    }
    if error.downcast_ref::<rustls::Error>().is_some() {
        return true;
    }
    if let Some(io) = error.downcast_ref::<std::io::Error>()
        && let Some(inner) = io.get_ref()
        && tls_error(inner, depth + 1)
    {
        return true;
    }
    error
        .source()
        .is_some_and(|source| tls_error(source, depth + 1))
}
fn transport_error(error: reqwest::Error) -> VerifyError {
    if error.is_timeout() {
        VerifyErrorKind::Timeout.into()
    } else if tls_error(&error, 0) {
        VerifyErrorKind::Tls.into()
    } else if error.is_connect() {
        VerifyErrorKind::Connect.into()
    } else if error.is_builder() {
        VerifyErrorKind::ClientConfiguration.into()
    } else {
        VerifyErrorKind::Transport.into()
    }
}
fn token_rejection(body: Option<&Value>) -> VerifyErrorKind {
    // Only explicit allowlisted provider assertions establish expiry/revocation.
    // A generic HTTP 401 or invalid_token alone does not establish either.
    let Some(body) = body else {
        return VerifyErrorKind::TokenRejected;
    };
    let exact = |key: &str| {
        body[key]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
    };
    let code = exact("error");
    if matches!(code.as_str(), "expired_token" | "token_expired") {
        return VerifyErrorKind::TokenExpired;
    }
    if matches!(code.as_str(), "revoked_token" | "token_revoked") {
        return VerifyErrorKind::TokenRevoked;
    }
    for key in ["error_description", "message"] {
        let reason = exact(key);
        let reason = reason.trim_end_matches('.');
        if matches!(
            reason,
            "the access token expired"
                | "the access token has expired"
                | "access token expired"
                | "token is expired"
                | "token has expired"
                | "token is expired. you can either do re-authorization or token refresh"
        ) {
            return VerifyErrorKind::TokenExpired;
        }
        if matches!(
            reason,
            "the access token was revoked"
                | "the access token has been revoked"
                | "access token revoked"
                | "token is revoked"
                | "token has been revoked"
                | "token was revoked. you can either do re-authorization or token refresh"
        ) {
            return VerifyErrorKind::TokenRevoked;
        }
    }
    VerifyErrorKind::TokenRejected
}
fn status_error(
    status: reqwest::StatusCode,
    auth: AuthType,
    body: Option<&Value>,
    rate_limited: bool,
) -> VerifyError {
    let kind = match status.as_u16() {
        300..=399 => VerifyErrorKind::Redirect,
        401 if auth == AuthType::GithubApp => VerifyErrorKind::AppRejected,
        401 => token_rejection(body),
        403 if rate_limited => VerifyErrorKind::RateLimited,
        403 => VerifyErrorKind::Forbidden,
        404 => VerifyErrorKind::NotFound,
        429 => VerifyErrorKind::RateLimited,
        500..=599 => VerifyErrorKind::ServerError,
        _ => VerifyErrorKind::HttpError,
    };
    VerifyError {
        kind,
        provider_status: Some(status.as_u16()),
    }
}
#[derive(Deserialize)]
struct GitHubIdentity {
    login: Option<String>,
    slug: Option<String>,
    name: Option<String>,
}
#[derive(Deserialize)]
struct GitLabJobIdentity {
    id: u64,
    status: String,
}
#[derive(Deserialize)]
struct GitLabIdentity {
    id: Option<i64>,
    username: Option<String>,
    name: Option<String>,
}

// Preview the automatic identity, never the administrator's override. Keep
// these projections aligned with the GitHub/GitLab local Git signature rules.
fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default().trim()
}
fn checked_identity(name: &str, email: &str) -> Option<CommitIdentity> {
    if name.is_empty() || email.is_empty() {
        return None;
    }
    CommitIdentity {
        name: name.into(),
        email: email.into(),
    }
    .normalized()
    .ok()
}
fn github_user_identity(user: &Value) -> Option<CommitIdentity> {
    let login = string(&user["login"]);
    if login.is_empty() {
        return None;
    }
    let name = string(&user["name"]);
    let name = if name.is_empty() { login } else { name };
    let email = string(&user["email"]);
    if !email.is_empty() {
        return checked_identity(name, email);
    }
    let id = user["id"].as_u64().filter(|id| *id > 0)?;
    checked_identity(name, &format!("{id}+{login}@users.noreply.github.com"))
}
fn github_bot_identity(app: &Value, bot: &Value) -> Option<CommitIdentity> {
    let slug = string(&app["slug"]);
    if slug.is_empty() {
        return None;
    }
    let login = format!("{slug}[bot]");
    // The application ID is not the bot user's ID. Require the exact bot.
    if !string(&bot["login"]).eq_ignore_ascii_case(&login) {
        return None;
    }
    let id = bot["id"].as_u64().filter(|id| *id > 0)?;
    let name = string(&app["name"]);
    checked_identity(
        if name.is_empty() { slug } else { name },
        &format!("{id}+{login}@users.noreply.github.com"),
    )
}
fn gitlab_user_identity(user: &Value) -> Option<CommitIdentity> {
    let username = string(&user["username"]);
    if username.is_empty() {
        return None;
    }
    let name = string(&user["name"]);
    let name = if name.is_empty() { username } else { name };
    let email = ["commit_email", "email", "public_email"]
        .iter()
        .map(|key| string(&user[*key]))
        .find(|value| !value.is_empty())?;
    checked_identity(name, email)
}
async fn bounded_json(
    request: reqwest::RequestBuilder,
    auth: AuthType,
) -> Result<Value, VerifyError> {
    let mut response = request.send().await.map_err(transport_error)?;
    let status = response.status();
    if !status.is_success() {
        let rate_limited = status == reqwest::StatusCode::FORBIDDEN
            && response
                .headers()
                .get("x-ratelimit-remaining")
                .is_some_and(|value| value == "0");
        // Inspect only a small bounded 401 JSON body for explicit token state.
        // Never propagate provider-controlled text or turn a body read failure
        // into a different status classification.
        let mut detail = None;
        if status == reqwest::StatusCode::UNAUTHORIZED && auth != AuthType::GithubApp {
            let mut body = Vec::new();
            while let Ok(Some(chunk)) = response.chunk().await {
                if body.len() + chunk.len() > 8192 {
                    break;
                }
                body.extend_from_slice(&chunk);
                if let Ok(value) = serde_json::from_slice::<Value>(&body) {
                    detail = Some(value);
                    break;
                }
            }
        }
        return Err(status_error(status, auth, detail.as_ref(), rate_limited));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if body.len() + chunk.len() > 1024 * 1024 {
            return Err(VerifyErrorKind::ResponseTooLarge.into());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| VerifyErrorKind::InvalidResponse.into())
}
async fn github_app_identity(http: &reqwest::Client, app: &Value) -> Option<CommitIdentity> {
    let slug = string(&app["slug"]);
    if slug.is_empty() || slug.len() > 128 || slug.chars().any(char::is_control) {
        return None;
    }
    let mut url = reqwest::Url::parse("https://api.github.com/").ok()?;
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .push("users")
        .push(&format!("{slug}[bot]"));
    // Public, read-only bot lookup; never send the App JWT or stored key to
    // this endpoint. Failure does not negate successful App authentication.
    let request = http
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .timeout(Duration::from_secs(4));
    let bot = bounded_json(request, AuthType::GithubApp).await.ok()?;
    github_bot_identity(app, &bot)
}

fn verification_http_client(
    account: &crate::accounts::AccountPublic,
) -> Result<reqwest::Client, VerifyError> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .user_agent("briareus-control-panel-api");
    if !account.verify_tls {
        builder = builder.danger_accept_invalid_certs(true);
    } else if let Some(pem) = &account.ca_cert_pem {
        let certificates =
            reqwest::Certificate::from_pem_bundle(pem.replace("\\n", "\n").as_bytes())
                .map_err(|_| VerifyErrorKind::InvalidCa)?;
        if certificates.is_empty() {
            return Err(VerifyErrorKind::InvalidCa.into());
        }
        for certificate in certificates {
            builder = builder.add_root_certificate(certificate);
        }
    }
    builder.build().map_err(transport_error)
}

fn verification_path(account: &crate::accounts::AccountPublic) -> &'static str {
    match account.provider {
        Provider::Github if account.auth_type == AuthType::GithubApp => "/app",
        Provider::Github => "/user",
        Provider::Gitlab if account.auth_type == AuthType::JobToken => "/api/v4/job",
        Provider::Gitlab => "/api/v4/user",
        Provider::Grafana => "/api/search?limit=1",
        Provider::Signoz => "/api/v1/service_accounts/me",
        Provider::Coolify => "/api/v1/teams/current",
    }
}

fn github_app_jwt(
    account: &crate::accounts::AccountPublic,
    credential: &str,
) -> Result<zeroize::Zeroizing<String>, VerifyError> {
    let app = account
        .external_id
        .as_deref()
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or(VerifyErrorKind::InvalidAppId)?;
    let now = chrono::Utc::now().timestamp();
    let pem = zeroize::Zeroizing::new(credential.replace("\\n", "\n"));
    let key = jsonwebtoken::EncodingKey::from_rsa_pem(pem.as_bytes())
        .map_err(|_| VerifyErrorKind::InvalidPrivateKey)?;
    Ok(zeroize::Zeroizing::new(
        jsonwebtoken::encode(
            &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
            &json!({"iat":now-60,"exp":now+540,"iss":app}),
            &key,
        )
        .map_err(|_| VerifyErrorKind::InvalidPrivateKey)?,
    ))
}

fn verification_request(
    http: &reqwest::Client,
    account: &crate::accounts::AccountPublic,
    credential: &str,
) -> Result<reqwest::RequestBuilder, VerifyError> {
    let path = verification_path(account);
    let mut request = http
        .get(format!("{}{path}", account.base_url.trim_end_matches('/')))
        .header("Accept", "application/json");
    request = match account.auth_type {
        AuthType::GithubApp => {
            let jwt = github_app_jwt(account, credential)?;
            request.bearer_auth(&*jwt)
        }
        AuthType::PrivateToken => request.header("PRIVATE-TOKEN", credential),
        AuthType::JobToken => request.header("JOB-TOKEN", credential),
        AuthType::SignozApiKey => request.header("SIGNOZ-API-KEY", credential),
        _ => request.bearer_auth(credential),
    };
    if account.provider == Provider::Github {
        request = request
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10");
    }
    Ok(request)
}

async fn default_commit_identity(
    http: &reqwest::Client,
    account: &crate::accounts::AccountPublic,
    response: &Value,
) -> Option<CommitIdentity> {
    match (account.provider, account.auth_type) {
        (Provider::Github, AuthType::GithubApp) => github_app_identity(http, response).await,
        (Provider::Github, _) => github_user_identity(response),
        (Provider::Gitlab, AuthType::JobToken) => None,
        (Provider::Gitlab, _) => gitlab_user_identity(response),
        _ => None,
    }
}

fn github_verification_result(
    account: &crate::accounts::AccountPublic,
    response: Value,
) -> Result<Value, VerifyError> {
    let identity: GitHubIdentity =
        serde_json::from_value(response).map_err(|_| VerifyErrorKind::InvalidResponse)?;
    let login = if account.auth_type == AuthType::GithubApp {
        &identity.slug
    } else {
        &identity.login
    };
    if login.as_ref().is_none_or(|value| value.trim().is_empty()) {
        return Err(VerifyErrorKind::InvalidResponse.into());
    }
    Ok(json!({
        "ok":true,"provider":"github","account":account.alias,
        "auth_type":account.auth_type,"app_id":account.external_id,
        "login":identity.login,"slug":identity.slug,"name":identity.name
    }))
}

fn gitlab_job_verification_result(
    account: &crate::accounts::AccountPublic,
    response: Value,
) -> Result<Value, VerifyError> {
    let job: GitLabJobIdentity =
        serde_json::from_value(response).map_err(|_| VerifyErrorKind::InvalidResponse)?;
    if job.id == 0
        || job.status.is_empty()
        || job.status.len() > 32
        || !job
            .status
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte == b'_')
    {
        return Err(VerifyErrorKind::InvalidResponse.into());
    }
    Ok(json!({
        "ok":true,"provider":"gitlab","account":account.alias,
        "auth_type":account.auth_type,"base_url":account.base_url,
        "access_mode":"ci_job_token","job_id":job.id,"job_status":job.status
    }))
}

fn gitlab_user_verification_result(
    account: &crate::accounts::AccountPublic,
    response: Value,
) -> Result<Value, VerifyError> {
    let identity: GitLabIdentity =
        serde_json::from_value(response).map_err(|_| VerifyErrorKind::InvalidResponse)?;
    if identity
        .username
        .as_ref()
        .is_none_or(|value| value.trim().is_empty())
    {
        return Err(VerifyErrorKind::InvalidResponse.into());
    }
    Ok(json!({
        "ok":true,"provider":"gitlab","account":account.alias,
        "user_id":identity.id,"username":identity.username,"name":identity.name,
        "base_url":account.base_url
    }))
}

fn provider_verification_result(
    account: &crate::accounts::AccountPublic,
    response: Value,
) -> Result<Value, VerifyError> {
    match account.provider {
        Provider::Github => github_verification_result(account, response),
        Provider::Gitlab if account.auth_type == AuthType::JobToken => {
            gitlab_job_verification_result(account, response)
        }
        Provider::Gitlab => gitlab_user_verification_result(account, response),
        Provider::Grafana if response.is_array() => Ok(json!({
            "ok":true,"provider":"grafana","account":account.alias,"base_url":account.base_url
        })),
        Provider::Signoz if response.is_object() => Ok(json!({
            "ok":true,"provider":"signoz","account":account.alias,
            "base_url":account.base_url,"service_account":response
        })),
        Provider::Coolify if response.is_object() => Ok(json!({
            "ok":true,"provider":"coolify","account":account.alias,
            "base_url":account.base_url,"team":response
        })),
        _ => Err(VerifyErrorKind::InvalidResponse.into()),
    }
}

pub async fn verify(account: &ResolvedAccount) -> Result<Value, VerifyError> {
    let identity = &account.account;
    let http = verification_http_client(identity)?;
    let request = verification_request(&http, identity, &account.credential)?;
    let response = bounded_json(request, identity.auth_type).await?;
    let default_identity = default_commit_identity(&http, identity, &response).await;
    let mut result = provider_verification_result(identity, response)?;
    if identity.provider.supports_commit_identity() {
        result["default_commit_identity"] = json!(default_identity);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_commit_identity_matches_provider_git_defaults() {
        let github =
            json!({"login":"fixture","id":42,"name":"Fixture User","email":"commit@example.test"});
        assert_eq!(
            github_user_identity(&github),
            Some(CommitIdentity {
                name: "Fixture User".into(),
                email: "commit@example.test".into()
            })
        );
        let github = json!({"login":"fixture","id":42,"name":null,"email":null});
        assert_eq!(
            github_user_identity(&github).unwrap().email,
            "42+fixture@users.noreply.github.com"
        );
        assert!(github_user_identity(&json!({"login":"fixture","id":0})).is_none());
        let app = json!({"id":123,"slug":"fixture-agent","name":"Fixture Agent"});
        let bot = json!({"id":456,"login":"fixture-agent[bot]"});
        assert_eq!(
            github_bot_identity(&app, &bot),
            Some(CommitIdentity {
                name: "Fixture Agent".into(),
                email: "456+fixture-agent[bot]@users.noreply.github.com".into()
            })
        );
        assert!(github_bot_identity(&app, &json!({"id":123,"login":"other[bot]"})).is_none());
        assert!(github_bot_identity(&app, &json!({"login":"fixture-agent[bot]"})).is_none());
        let gl = json!({"username":"fixture","name":"Fixture User","commit_email":"42-fixture@private.example.test","email":"primary@example.test","public_email":"public@example.test"});
        assert_eq!(
            gitlab_user_identity(&gl).unwrap().email,
            "42-fixture@private.example.test"
        );
        assert_eq!(
            gitlab_user_identity(&json!({"username":"fixture","email":"primary@example.test"}))
                .unwrap()
                .name,
            "fixture"
        );
        assert!(gitlab_user_identity(&json!({"username":"fixture","commit_email":"_private","email":"primary@example.test"})).is_none());
        assert!(gitlab_user_identity(&json!({"username":"fixture"})).is_none());
    }

    #[tokio::test]
    async fn verified_user_defaults_are_read_only_and_missing_metadata_is_not_fabricated() {
        use crate::accounts::AccountPublic;
        use axum::{Json, Router, http::HeaderMap, routing::get};
        let app = Router::new()
            .route("/user", get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("authorization").unwrap(), "Bearer fixture-token");
                Json(json!({"login":"fixture-user","id":42,"name":"Fixture User","email":null}))
            }))
            .route("/api/v4/user", get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("private-token").unwrap(), "fixture-token");
                Json(json!({"username":"fixture-user","id":42,"name":"Fixture User","commit_email":"42-fixture@private.example.test"}))
            }))
            .route("/api/v4/job", get(|headers: HeaderMap| async move {
                assert_eq!(headers.get("job-token").unwrap(), "fixture-token");
                Json(json!({"id":91,"status":"running","user":{"username":"fixture-user"},"commit":{"author_email":"not-the-job@example.test"},"token":"fixture-secret"}))
            }))
            .route("/unavailable/api/v4/user", get(|| async { Json(json!({"username":"fixture-user","id":42})) }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for (provider, auth_type, base_url, expected) in [
            (
                Provider::Github,
                AuthType::GithubToken,
                origin.clone(),
                json!({"name":"Fixture User","email":"42+fixture-user@users.noreply.github.com"}),
            ),
            (
                Provider::Gitlab,
                AuthType::PrivateToken,
                origin.clone(),
                json!({"name":"Fixture User","email":"42-fixture@private.example.test"}),
            ),
            (
                Provider::Gitlab,
                AuthType::PrivateToken,
                format!("{origin}/unavailable"),
                Value::Null,
            ),
            (
                Provider::Gitlab,
                AuthType::JobToken,
                origin.clone(),
                Value::Null,
            ),
        ] {
            let account: AccountPublic = serde_json::from_value(json!({"id":"fixture","alias":"fixture","provider":provider,"auth_type":auth_type,"base_url":base_url,"external_id":null,"verify_tls":true,"ca_cert_pem":null,"enabled":true,"created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-01T00:00:00Z","commit_identity":{"name":"Override","email":"override@example.test"}})).unwrap();
            let result = verify(&ResolvedAccount {
                account,
                credential: zeroize::Zeroizing::new("fixture-token".into()),
            })
            .await
            .unwrap();
            assert_eq!(result["ok"], true);
            assert_eq!(result["default_commit_identity"], expected);
            if auth_type == AuthType::JobToken {
                assert_eq!(result["access_mode"], "ci_job_token");
                assert_eq!(result["job_id"], 91);
                assert_eq!(result["job_status"], "running");
                assert!(result.get("username").is_none());
                assert!(!result.to_string().contains("fixture-secret"));
                assert!(!result.to_string().contains("not-the-job"));
            }
            let serialized = result.to_string();
            assert!(!serialized.contains("fixture-token"));
            assert!(!serialized.contains("override@example.test"));
        }
        server.abort();
    }

    #[test]
    fn typed_diagnostics_distinguish_confirmed_token_states_and_transport() {
        use VerifyErrorKind as K;
        use reqwest::StatusCode;
        for (status, auth, body, limited, kind) in [
            (
                401,
                AuthType::PrivateToken,
                json!({"message":"401 Unauthorized"}),
                false,
                K::TokenRejected,
            ),
            (
                401,
                AuthType::PrivateToken,
                json!({"error":"invalid_token"}),
                false,
                K::TokenRejected,
            ),
            (
                401,
                AuthType::Bearer,
                json!({"error":"invalid_token","error_description":"Token is expired. You can either do re-authorization or token refresh."}),
                false,
                K::TokenExpired,
            ),
            (
                401,
                AuthType::PrivateToken,
                json!({"error":"token_revoked"}),
                false,
                K::TokenRevoked,
            ),
            (
                401,
                AuthType::GithubApp,
                json!({"error":"expired_token"}),
                false,
                K::AppRejected,
            ),
            (
                403,
                AuthType::PrivateToken,
                Value::Null,
                false,
                K::Forbidden,
            ),
            (
                403,
                AuthType::GithubToken,
                Value::Null,
                true,
                K::RateLimited,
            ),
            (404, AuthType::PrivateToken, Value::Null, false, K::NotFound),
            (
                429,
                AuthType::PrivateToken,
                Value::Null,
                false,
                K::RateLimited,
            ),
            (
                503,
                AuthType::PrivateToken,
                Value::Null,
                false,
                K::ServerError,
            ),
            (302, AuthType::PrivateToken, Value::Null, false, K::Redirect),
            (
                400,
                AuthType::PrivateToken,
                Value::Null,
                false,
                K::HttpError,
            ),
        ] {
            let error = status_error(
                StatusCode::from_u16(status).unwrap(),
                auth,
                Some(&body),
                limited,
            );
            assert_eq!(error.kind, kind);
            assert_eq!(error.provider_status, Some(status));
        }
        let wrapped = std::io::Error::other(rustls::Error::InvalidCertificate(
            rustls::CertificateError::UnknownIssuer,
        ));
        assert!(tls_error(&wrapped, 0));
        assert!(!tls_error(&std::io::Error::other("connection refused"), 0));
    }

    #[tokio::test]
    async fn bounded_http_diagnostics_do_not_forward_provider_bodies_or_redirect_credentials() {
        use VerifyErrorKind as K;
        use axum::{Json, Router, http::StatusCode, response::IntoResponse, routing::get};
        let router = Router::new()
            .route(
                "/expired",
                get(|| async {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({"error":"expired_token","detail":"fixture-sensitive-body"})),
                    )
                }),
            )
            .route(
                "/forbidden",
                get(|| async { (StatusCode::FORBIDDEN, "fixture-sensitive-body") }),
            )
            .route(
                "/limited",
                get(|| async {
                    (
                        StatusCode::FORBIDDEN,
                        [("x-ratelimit-remaining", "0")],
                        "fixture-sensitive-body",
                    )
                }),
            )
            .route("/invalid", get(|| async { "not json" }))
            .route("/oversize", get(|| async { "x".repeat(1024 * 1024 + 1) }))
            .route(
                "/redirect",
                get(|| async {
                    (StatusCode::FOUND, [("location", "/must-not-follow")]).into_response()
                }),
            )
            .route(
                "/must-not-follow",
                get(|| async {
                    panic!("redirect followed");
                    #[allow(unreachable_code)]
                    StatusCode::OK
                }),
            )
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Json(json!({}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        for (path, kind, status) in [
            ("expired", K::TokenExpired, Some(401)),
            ("forbidden", K::Forbidden, Some(403)),
            ("limited", K::RateLimited, Some(403)),
            ("invalid", K::InvalidResponse, None),
            ("oversize", K::ResponseTooLarge, None),
            ("redirect", K::Redirect, Some(302)),
            ("slow", K::Timeout, None),
        ] {
            let request = http
                .get(format!("{origin}/{path}"))
                .header("PRIVATE-TOKEN", "fixture-secret");
            let request = if path == "slow" {
                request.timeout(Duration::from_millis(100))
            } else {
                request
            };
            let error = bounded_json(request, AuthType::PrivateToken)
                .await
                .unwrap_err();
            assert_eq!(error.kind, kind, "{path}");
            assert_eq!(error.provider_status, status);
            assert!(!error.to_string().contains("fixture-sensitive-body"));
            assert!(!error.to_string().contains("fixture-secret"));
        }
        server.abort();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let error = bounded_json(
            http.get(format!("http://{address}/")),
            AuthType::PrivateToken,
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind, K::Connect);
    }
}
