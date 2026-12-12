//! ProviderHand-local read-only credential verification.
//!
//! Only the authenticated private owner endpoint calls this module. Provider
//! credentials never leave the Hand; URLs come from owner-validated storage,
//! redirects and environment proxies are prohibited, and provider response
//! bodies are never returned verbatim.
use std::time::Duration;

use crate::{ProviderAccountError, ProviderHand, RevisionedAccount, http_body::bounded_bytes};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use zeroize::Zeroizing;

const RESPONSE_LIMIT: usize = 1024 * 1024;
// One fixed owner per Hand process; expensive upstream verification is capped.
static VERIFY_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

fn safe_identity(name: &str, email: &str) -> Option<Value> {
    if name.is_empty()
        || name.len() > 256
        || email.is_empty()
        || email.len() > 320
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>'))
        || email
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>'))
        || email.chars().any(char::is_whitespace)
        || !email.contains('@')
    {
        return None;
    }
    Some(json!({"name":name,"email":email}))
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

async fn bounded_json(request: RequestBuilder) -> Result<Value, ProviderAccountError> {
    let response = request
        .send()
        .await
        .map_err(|_| ProviderAccountError::Storage)?;
    if !response.status().is_success() {
        return Err(if matches!(response.status().as_u16(), 401 | 403) {
            ProviderAccountError::Credential
        } else {
            ProviderAccountError::Storage
        });
    }
    let bytes = bounded_bytes(response, RESPONSE_LIMIT).await?;
    serde_json::from_slice(&bytes).map_err(|_| ProviderAccountError::Storage)
}

fn github_user_identity(value: &Value) -> Option<Value> {
    let login = field(value, "login");
    if login.is_empty() {
        return None;
    }
    let name = field(value, "name");
    let name = if name.is_empty() { login } else { name };
    let email = field(value, "email");
    if !email.is_empty() {
        return safe_identity(name, email);
    }
    let id = value["id"].as_u64().filter(|n| *n != 0)?;
    safe_identity(name, &format!("{id}+{login}@users.noreply.github.com"))
}

fn gitlab_user_identity(value: &Value) -> Option<Value> {
    let login = field(value, "username");
    if login.is_empty() {
        return None;
    }
    let name = field(value, "name");
    let name = if name.is_empty() { login } else { name };
    let email = ["commit_email", "email", "public_email"]
        .iter()
        .map(|k| field(value, k))
        .find(|email| !email.is_empty())?;
    safe_identity(name, email)
}

struct AuthenticatedRequest {
    request: RequestBuilder,
    app_jwt: Option<Zeroizing<String>>,
}

impl AuthenticatedRequest {
    async fn read(self) -> Result<Value, ProviderAccountError> {
        let response = bounded_json(self.request).await;
        drop(self.app_jwt);
        response
    }
}

fn with_custom_ca_roots(
    mut builder: reqwest::ClientBuilder,
    pem: Option<&str>,
) -> Result<reqwest::ClientBuilder, ProviderAccountError> {
    let Some(pem) = pem else {
        return Ok(builder);
    };
    let certificates = reqwest::Certificate::from_pem_bundle(pem.replace("\\n", "\n").as_bytes())
        .map_err(|_| ProviderAccountError::Invalid)?;
    if certificates.is_empty() {
        return Err(ProviderAccountError::Invalid);
    }
    for certificate in certificates {
        builder = builder.add_root_certificate(certificate);
    }
    Ok(builder)
}

fn header_token(
    request: RequestBuilder,
    header: &'static str,
    credential: &str,
) -> AuthenticatedRequest {
    AuthenticatedRequest {
        request: request.header(header, credential),
        app_jwt: None,
    }
}

fn bearer_token(request: RequestBuilder, credential: &str) -> AuthenticatedRequest {
    AuthenticatedRequest {
        request: request.bearer_auth(credential),
        app_jwt: None,
    }
}

fn verification_client(account: &RevisionedAccount) -> Result<Client, ProviderAccountError> {
    let builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(4))
        .user_agent("briareus-owner-verifier")
        .danger_accept_invalid_certs(!account.public.verify_tls);
    with_custom_ca_roots(builder, account.public.ca_cert_pem.as_deref())?
        .build()
        .map_err(|_| ProviderAccountError::Storage)
}

fn verification_path(account: &RevisionedAccount, owner: ProviderHand) -> &'static str {
    match (owner, account.public.auth_type.as_str()) {
        (ProviderHand::Github, "github_app") => "/app",
        (ProviderHand::Github, _) => "/user",
        (ProviderHand::Gitlab, "job_token") => "/api/v4/job",
        (ProviderHand::Gitlab, _) => "/api/v4/user",
        (ProviderHand::Grafana, _) => "/api/search?limit=1",
        (ProviderHand::Signoz, _) => "/api/v1/service_accounts/me",
        (ProviderHand::Coolify, _) => "/api/v1/teams/current",
    }
}

fn github_app_jwt(account: &RevisionedAccount) -> Result<Zeroizing<String>, ProviderAccountError> {
    let app_id = account
        .public
        .external_id
        .as_deref()
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(ProviderAccountError::Invalid)?;
    let pem = Zeroizing::new(account.credential.replace("\\n", "\n"));
    let key = jsonwebtoken::EncodingKey::from_rsa_pem(pem.as_bytes())
        .map_err(|_| ProviderAccountError::Credential)?;
    let now = chrono::Utc::now().timestamp();
    jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
        &json!({"iat":now-60,"exp":now+540,"iss":app_id}),
        &key,
    )
    .map(Zeroizing::new)
    .map_err(|_| ProviderAccountError::Credential)
}

fn with_credentials(
    request: RequestBuilder,
    account: &RevisionedAccount,
) -> Result<AuthenticatedRequest, ProviderAccountError> {
    let credential = account.credential.as_str();
    let result = match account.public.auth_type.as_str() {
        "github_app" => {
            let jwt = github_app_jwt(account)?;
            AuthenticatedRequest {
                request: request.bearer_auth(jwt.as_str()),
                app_jwt: Some(jwt),
            }
        }
        "private_token" => header_token(request, "PRIVATE-TOKEN", credential),
        "job_token" => header_token(request, "JOB-TOKEN", credential),
        "signoz_api_key" => header_token(request, "SIGNOZ-API-KEY", credential),
        _ => bearer_token(request, credential),
    };
    Ok(result)
}

fn verified_request(
    http: &Client,
    account: &RevisionedAccount,
    owner: ProviderHand,
) -> Result<AuthenticatedRequest, ProviderAccountError> {
    let url = format!(
        "{}{}",
        account.public.base_url.trim_end_matches('/'),
        verification_path(account, owner)
    );
    let request = http.get(url).header("Accept", "application/json");
    let request = if owner == ProviderHand::Github {
        request
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10")
    } else {
        request
    };
    with_credentials(request, account)
}

fn valid_provider_reply(data: &Value, account: &RevisionedAccount, owner: ProviderHand) -> bool {
    match (owner, account.public.auth_type.as_str()) {
        (ProviderHand::Github, "github_app") => !field(data, "slug").is_empty(),
        (ProviderHand::Github, _) => !field(data, "login").is_empty(),
        (ProviderHand::Gitlab, "job_token") => {
            data["id"].as_u64().is_some_and(|id| id > 0) && !field(data, "status").is_empty()
        }
        (ProviderHand::Gitlab, _) => !field(data, "username").is_empty(),
        (ProviderHand::Grafana, _) => data.is_array(),
        (ProviderHand::Signoz | ProviderHand::Coolify, _) => data.is_object(),
    }
}

fn verified_identity(
    account: &RevisionedAccount,
    owner: ProviderHand,
    identity: Option<Value>,
) -> Value {
    let mut result = json!({
        "ok": true,
        "provider": owner.provider(),
        "account": account.public.alias,
        "auth_type": account.public.auth_type,
    });
    if matches!(owner, ProviderHand::Github | ProviderHand::Gitlab) {
        result["default_commit_identity"] = json!(identity);
    }
    result
}

fn github_bot_identity(bot: &Value, app: &Value, slug: &str) -> Option<Value> {
    let login = format!("{slug}[bot]");
    if !field(bot, "login").eq_ignore_ascii_case(&login) {
        return None;
    }
    let id = bot["id"].as_u64().filter(|v| *v != 0)?;
    let name = field(app, "name");
    safe_identity(
        if name.is_empty() { slug } else { name },
        &format!("{id}+{login}@users.noreply.github.com"),
    )
}

/// Construct an anonymous, fixed-origin bot lookup; never forward App JWT.
fn github_bot_profile_url(slug: &str) -> Result<reqwest::Url, ProviderAccountError> {
    let mut url = reqwest::Url::parse("https://api.github.com/")
        .map_err(|_| ProviderAccountError::Storage)?;
    url.path_segments_mut()
        .map_err(|_| ProviderAccountError::Storage)?
        .pop_if_empty()
        .push("users")
        .push(&format!("{slug}[bot]"));
    Ok(url)
}

async fn github_app_identity(
    http: &Client,
    app: &Value,
) -> Result<Option<Value>, ProviderAccountError> {
    let slug = field(app, "slug");
    if slug.is_empty() || slug.len() > 128 || slug.chars().any(char::is_control) {
        return Ok(None);
    }
    let request = http
        .get(github_bot_profile_url(slug)?)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2026-03-10")
        .timeout(Duration::from_secs(4));
    let bot = bounded_json(request).await.ok();
    Ok(bot.and_then(|bot| github_bot_identity(&bot, app, slug)))
}

async fn provider_commit_identity(
    http: &Client,
    reply: &Value,
    account: &RevisionedAccount,
    owner: ProviderHand,
) -> Result<Option<Value>, ProviderAccountError> {
    match (owner, account.public.auth_type.as_str()) {
        (ProviderHand::Github, "github_app") => github_app_identity(http, reply).await,
        (ProviderHand::Github, _) => Ok(github_user_identity(reply)),
        (ProviderHand::Gitlab, "job_token") => Ok(None),
        (ProviderHand::Gitlab, _) => Ok(gitlab_user_identity(reply)),
        _ => Ok(None),
    }
}

/// Never return credentials, provider-supplied error bodies, or unbounded
/// provider JSON to the Panel. The object contains an allowlisted status and
/// optional automatic Git commit identity only.
pub(crate) async fn verify(
    a: &RevisionedAccount,
    owner: ProviderHand,
) -> Result<Value, ProviderAccountError> {
    a.public.validate(owner)?;
    let _slot = tokio::time::timeout(Duration::from_secs(2), VERIFY_SLOTS.acquire())
        .await
        .map_err(|_| ProviderAccountError::Storage)?
        .map_err(|_| ProviderAccountError::Storage)?;
    if !a.public.enabled || a.credential.is_empty() {
        return Err(ProviderAccountError::Unavailable);
    }
    let http = verification_client(a)?;
    let data = verified_request(&http, a, owner)?.read().await?;
    let identity = provider_commit_identity(&http, &data, a, owner).await?;
    if !valid_provider_reply(&data, a, owner) {
        return Err(ProviderAccountError::Storage);
    }
    Ok(verified_identity(a, owner, identity))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verification_router() -> axum::Router {
        use axum::{Json, Router, http::HeaderMap, routing::get};
        Router::new().route(
            "/api/v4/user",
            get(|headers: HeaderMap| async move {
                assert_eq!(
                    headers.get("PRIVATE-TOKEN").unwrap(),
                    "fixture-private-token"
                );
                Json(json!({
                    "id":42, "username":"fixture", "name":"Fixture User",
                    "commit_email":"fixture@example.test",
                    "secret":"provider-response-must-not-leak"
                }))
            }),
        )
    }

    fn gitlab_fixture_account(base_url: String) -> RevisionedAccount {
        RevisionedAccount {
            public: crate::AccountPublic {
                id: uuid::Uuid::new_v4().to_string(),
                alias: "fixture".into(),
                provider: "gitlab".into(),
                auth_type: "private_token".into(),
                base_url,
                external_id: None,
                verify_tls: true,
                ca_cert_pem: None,
                enabled: true,
                created_at: "2026-12-05T05:26:33Z".into(),
                updated_at: "2026-12-05T05:26:33Z".into(),
                commit_identity: None,
                revision: 1,
            },
            credential: Zeroizing::new("fixture-private-token".into()),
        }
    }

    async fn start_verification_fixture() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let task =
            tokio::spawn(
                async move { axum::serve(listener, verification_router()).await.unwrap() },
            );
        (base_url, task)
    }

    const VERIFICATION_ROUTES: [(ProviderHand, &str, &str); 7] = [
        (ProviderHand::Github, "github_app", "/app"),
        (ProviderHand::Github, "github_token", "/user"),
        (ProviderHand::Gitlab, "job_token", "/api/v4/job"),
        (ProviderHand::Gitlab, "private_token", "/api/v4/user"),
        (
            ProviderHand::Grafana,
            "grafana_service_token",
            "/api/search?limit=1",
        ),
        (
            ProviderHand::Signoz,
            "signoz_api_key",
            "/api/v1/service_accounts/me",
        ),
        (
            ProviderHand::Coolify,
            "coolify_api_token",
            "/api/v1/teams/current",
        ),
    ];

    #[test]
    fn provider_paths_keep_authentication_and_owner_boundaries() {
        let mut account = gitlab_fixture_account("http://fixture.test".into());
        for (owner, auth, path) in VERIFICATION_ROUTES {
            account.public.auth_type = auth.into();
            assert_eq!(verification_path(&account, owner), path);
        }
    }

    #[test]
    fn grafana_provider_verification_requires_array_body() {
        let account = gitlab_fixture_account("http://fixture.test".into());
        assert!(!valid_provider_reply(
            &json!({}),
            &account,
            ProviderHand::Grafana
        ));
        assert!(valid_provider_reply(
            &json!([]),
            &account,
            ProviderHand::Grafana
        ));
    }

    #[test]
    fn provider_reply_requires_identity_or_expected_shape() {
        let mut account = gitlab_fixture_account("http://fixture.test".into());
        assert!(!valid_provider_reply(
            &json!({"status":"active"}),
            &account,
            ProviderHand::Gitlab
        ));
        account.public.auth_type = "job_token".into();
        assert!(!valid_provider_reply(
            &json!({"id":0,"status":"active"}),
            &account,
            ProviderHand::Gitlab
        ));
        assert!(valid_provider_reply(
            &json!({"id":7,"status":"active"}),
            &account,
            ProviderHand::Gitlab
        ));
    }

    #[test]
    fn github_bot_identity_requires_matching_login_and_positive_id() {
        let app = json!({"name":"Example","slug":"example"});
        assert!(
            github_bot_identity(&json!({"login":"other[bot]","id":9}), &app, "example").is_none()
        );
        assert!(
            github_bot_identity(&json!({"login":"example[bot]","id":0}), &app, "example").is_none()
        );
        assert_eq!(
            github_bot_identity(&json!({"login":"example[bot]","id":9}), &app, "example"),
            Some(json!({"name":"Example","email":"9+example[bot]@users.noreply.github.com"}))
        );
    }

    #[tokio::test]
    async fn private_verification_uses_owner_token_and_returns_no_provider_body() {
        let (base_url, server) = start_verification_fixture().await;
        let account = gitlab_fixture_account(base_url);
        let result = verify(&account, ProviderHand::Gitlab).await.unwrap();
        assert_eq!(result["ok"], true);
        assert_eq!(
            result["default_commit_identity"]["email"],
            "fixture@example.test"
        );
        assert!(
            !result
                .to_string()
                .contains("provider-response-must-not-leak")
        );
        assert!(!result.to_string().contains("fixture-private-token"));
        server.abort();
    }

    #[test]
    fn identity_projection_preserves_provider_defaults_without_fabrication() {
        let git = json!({"login":"fixture-user","id":42,"name":"Fixture User","email":null});
        assert_eq!(
            github_user_identity(&git),
            Some(json!({"name":"Fixture User","email":"42+fixture-user@users.noreply.github.com"}))
        );
        assert!(github_user_identity(&json!({"login":"fixture"})).is_none());
        let gl = json!({"username":"fixture","commit_email":"fixture@example.test"});
        assert_eq!(
            gitlab_user_identity(&gl),
            Some(json!({"name":"fixture","email":"fixture@example.test"}))
        );
        assert!(safe_identity("fixture", "bad email").is_none());
    }
}
