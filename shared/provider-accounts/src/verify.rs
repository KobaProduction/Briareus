//! ProviderHand-local read-only credential verification.
//!
//! Only the authenticated private owner endpoint calls this module. Provider
//! credentials never leave the Hand; URLs come from owner-validated storage,
//! redirects and environment proxies are prohibited, and provider response
//! bodies are never returned verbatim.
use crate::{AccountAdapter, AccountProbe, ProbeAuth};
use std::time::Duration;

use crate::{ProviderAccountError, ProviderHand, RevisionedAccount, http_body::bounded_bytes};
use reqwest::{Client, RequestBuilder};
use serde_json::{Value, json};
use zeroize::Zeroizing;

const RESPONSE_LIMIT: usize = 1024 * 1024;
// One fixed owner per Hand process; expensive upstream verification is capped.
static VERIFY_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

fn valid_identity_field(value: &str, max_len: usize) -> bool {
    !value.is_empty()
        && value.len() <= max_len
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>'))
}

fn safe_identity(name: &str, email: &str) -> Option<Value> {
    if !valid_identity_field(name, 256)
        || !valid_identity_field(email, 320)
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

fn probe_for(
    account: &RevisionedAccount,
    owner: ProviderHand,
    adapter: Option<&dyn AccountAdapter>,
) -> Result<AccountProbe, ProviderAccountError> {
    let auth = account.public.auth_type.as_str();
    if let Some(adapter) = adapter {
        if adapter.provider() != owner.provider() || !adapter.accepts(&account.public) {
            return Err(ProviderAccountError::Invalid);
        }
        return adapter
            .probe(auth)
            .ok_or(ProviderAccountError::Invalid)?
            .checked(owner, auth);
    }
    legacy_probe(owner, auth)
}
fn legacy_probe(owner: ProviderHand, auth: &str) -> Result<AccountProbe, ProviderAccountError> {
    let (path, auth) = match (owner, auth) {
        (ProviderHand::Gitlab, "job_token") => ("/api/v4/job", ProbeAuth::Header("JOB-TOKEN")),
        (ProviderHand::Gitlab, "private_token") => {
            ("/api/v4/user", ProbeAuth::Header("PRIVATE-TOKEN"))
        }
        (ProviderHand::Gitlab, _) => ("/api/v4/user", ProbeAuth::Bearer),
        (ProviderHand::Grafana, _) => ("/api/search?limit=1", ProbeAuth::Bearer),
        (ProviderHand::Signoz, _) => (
            "/api/v1/service_accounts/me",
            ProbeAuth::Header("SIGNOZ-API-KEY"),
        ),
        (ProviderHand::Coolify, _) => ("/api/v1/teams/current", ProbeAuth::Bearer),
        _ => return Err(ProviderAccountError::Invalid),
    };
    Ok(AccountProbe { path, auth })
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
    auth: ProbeAuth,
    request: RequestBuilder,
    account: &RevisionedAccount,
) -> Result<AuthenticatedRequest, ProviderAccountError> {
    let credential = account.credential.as_str();
    let result = match auth {
        ProbeAuth::GitHubApp => {
            let jwt = github_app_jwt(account)?;
            AuthenticatedRequest {
                request: request.bearer_auth(jwt.as_str()),
                app_jwt: Some(jwt),
            }
        }
        ProbeAuth::Header(name) => header_token(request, name, credential),
        ProbeAuth::Bearer => bearer_token(request, credential),
    };
    Ok(result)
}

fn verified_request(
    probe: AccountProbe,
    http: &Client,
    account: &RevisionedAccount,
    owner: ProviderHand,
) -> Result<AuthenticatedRequest, ProviderAccountError> {
    let url = format!(
        "{}{}",
        account.public.base_url.trim_end_matches('/'),
        probe.path
    );
    let request = http.get(url).header("Accept", "application/json");
    let request = if owner == ProviderHand::Github {
        request
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10")
    } else {
        request
    };
    with_credentials(probe.auth, request, account)
}

fn valid_provider_reply(data: &Value, account: &RevisionedAccount, owner: ProviderHand) -> bool {
    match (owner, account.public.auth_type.as_str()) {
        (ProviderHand::Gitlab, "job_token") => {
            data["id"].as_u64().is_some_and(|id| id > 0) && !field(data, "status").is_empty()
        }
        (ProviderHand::Gitlab, _) => !field(data, "username").is_empty(),
        (ProviderHand::Grafana, _) => data.is_array(),
        (ProviderHand::Github | ProviderHand::Waylane | ProviderHand::Extension(_), _) => false,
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

fn ensure_enabled(account: &RevisionedAccount) -> Result<(), ProviderAccountError> {
    if !account.public.enabled || account.credential.is_empty() {
        return Err(ProviderAccountError::Unavailable);
    }
    Ok(())
}

async fn verification_slot() -> Result<tokio::sync::SemaphorePermit<'static>, ProviderAccountError>
{
    tokio::time::timeout(Duration::from_secs(2), VERIFY_SLOTS.acquire())
        .await
        .map_err(|_| ProviderAccountError::Storage)?
        .map_err(|_| ProviderAccountError::Storage)
}

/// Persisted credentials may only be tested while their account is active.
pub(crate) async fn verify(
    a: &RevisionedAccount,
    owner: ProviderHand,
    adapter: Option<&dyn AccountAdapter>,
) -> Result<Value, ProviderAccountError> {
    ensure_enabled(a)?;
    a.public.validate(owner)?;
    verify_provider(a, owner, adapter).await
}

/// A fresh secret belongs to the submitted draft only. The draft's enabled
/// flag controls future resolution, not this explicit verification request.
pub(crate) async fn verify_candidate(
    input: crate::ImportAccount,
    owner: ProviderHand,
    adapter: Option<&dyn AccountAdapter>,
) -> Result<Value, ProviderAccountError> {
    input.validate(owner)?;
    let candidate = RevisionedAccount {
        public: input.public,
        credential: input.credential,
    };
    verify_provider(&candidate, owner, adapter).await
}

/// Never return credentials, provider-supplied error bodies, or unbounded
/// provider JSON to the Panel. The object contains an allowlisted status and
/// optional automatic Git commit identity only.
async fn verify_provider(
    a: &RevisionedAccount,
    owner: ProviderHand,
    adapter: Option<&dyn AccountAdapter>,
) -> Result<Value, ProviderAccountError> {
    let _slot = verification_slot().await?;
    let http = verification_client(a)?;
    let probe = probe_for(a, owner, adapter)?;
    let data = verified_request(probe, &http, a, owner)?.read().await?;
    let valid = adapter.map_or_else(
        || valid_provider_reply(&data, a, owner),
        |v| v.verified(&a.public, &data),
    );
    if !valid {
        return Err(ProviderAccountError::Storage);
    }
    let identity = provider_commit_identity(&http, &data, a, owner).await?;
    Ok(verified_identity(a, owner, identity))
}

#[cfg(test)]
#[path = "../tests/unit/verify.rs"]
mod tests;
