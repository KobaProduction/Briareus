//! Owner-local read-only credential verification.
//!
//! Only the authenticated private owner endpoint calls this module. Provider
//! credentials never leave the Hand; URLs come from owner-validated storage,
//! redirects and environment proxies are prohibited, and provider response
//! bodies are never returned verbatim.
use std::time::Duration;

use crate::{Owner, OwnerError, RevisionedAccount};
use reqwest::{Client, Method, RequestBuilder};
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

async fn bounded_json(request: RequestBuilder) -> Result<Value, OwnerError> {
    let mut response = request.send().await.map_err(|_| OwnerError::Storage)?;
    if !response.status().is_success() {
        return Err(if matches!(response.status().as_u16(), 401 | 403) {
            OwnerError::Credential
        } else {
            OwnerError::Storage
        });
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| OwnerError::Storage)? {
        if chunk.len() > RESPONSE_LIMIT.saturating_sub(bytes.len()) {
            return Err(OwnerError::Storage);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| OwnerError::Storage)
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

/// Never return credentials, provider-supplied error bodies, or unbounded
/// provider JSON to the Panel. The object contains an allowlisted status and
/// optional automatic Git commit identity only.
pub(crate) async fn verify(a: &RevisionedAccount, owner: Owner) -> Result<Value, OwnerError> {
    a.public.validate(owner)?;
    let _slot = tokio::time::timeout(Duration::from_secs(2), VERIFY_SLOTS.acquire())
        .await
        .map_err(|_| OwnerError::Storage)?
        .map_err(|_| OwnerError::Storage)?;
    if !a.public.enabled || a.credential.is_empty() {
        return Err(OwnerError::Unavailable);
    }
    let mut builder = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(4))
        .user_agent("briareus-owner-verifier")
        .danger_accept_invalid_certs(!a.public.verify_tls);
    if let Some(pem) = a.public.ca_cert_pem.as_deref() {
        let certs = reqwest::Certificate::from_pem_bundle(pem.replace("\\n", "\n").as_bytes())
            .map_err(|_| OwnerError::Invalid)?;
        if certs.is_empty() {
            return Err(OwnerError::Invalid);
        }
        for cert in certs {
            builder = builder.add_root_certificate(cert);
        }
    }
    let http = builder.build().map_err(|_| OwnerError::Storage)?;
    let path = match owner {
        Owner::Github if a.public.auth_type == "github_app" => "/app",
        Owner::Github => "/user",
        Owner::Gitlab if a.public.auth_type == "job_token" => "/api/v4/job",
        Owner::Gitlab => "/api/v4/user",
        Owner::Grafana => "/api/search?limit=1",
        Owner::Signoz => "/api/v1/service_accounts/me",
        Owner::Coolify => "/api/v1/teams/current",
    };
    let mut request = http
        .request(
            Method::GET,
            format!("{}{}", a.public.base_url.trim_end_matches('/'), path),
        )
        .header("Accept", "application/json");

    let mut jwt = None;
    match a.public.auth_type.as_str() {
        "github_app" => {
            let app_id = a
                .public
                .external_id
                .as_deref()
                .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
                .ok_or(OwnerError::Invalid)?;
            let pem = Zeroizing::new(a.credential.replace("\\n", "\n"));
            let key = jsonwebtoken::EncodingKey::from_rsa_pem(pem.as_bytes())
                .map_err(|_| OwnerError::Credential)?;
            let now = chrono::Utc::now().timestamp();
            jwt = Some(Zeroizing::new(
                jsonwebtoken::encode(
                    &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
                    &json!({"iat":now-60,"exp":now+540,"iss":app_id}),
                    &key,
                )
                .map_err(|_| OwnerError::Credential)?,
            ));
            request =
                request.bearer_auth(jwt.as_ref().map(|value| value.as_str()).unwrap_or_default());
        }
        "private_token" => request = request.header("PRIVATE-TOKEN", a.credential.as_str()),
        "job_token" => request = request.header("JOB-TOKEN", a.credential.as_str()),
        "signoz_api_key" => request = request.header("SIGNOZ-API-KEY", a.credential.as_str()),
        _ => request = request.bearer_auth(a.credential.as_str()),
    }
    if owner == Owner::Github {
        request = request
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10");
    }
    let data = bounded_json(request).await?;
    drop(jwt);
    let default_commit_identity = match owner {
        Owner::Github if a.public.auth_type == "github_app" => {
            let slug = field(&data, "slug");
            if slug.is_empty() || slug.len() > 128 || slug.chars().any(char::is_control) {
                None
            } else {
                // This is a separate ANONYMOUS public lookup; never send App JWT
                // or its private key to the bot-profile endpoint.
                let mut url = reqwest::Url::parse("https://api.github.com/")
                    .map_err(|_| OwnerError::Storage)?;
                url.path_segments_mut()
                    .map_err(|_| OwnerError::Storage)?
                    .pop_if_empty()
                    .push("users")
                    .push(&format!("{slug}[bot]"));
                let bot = bounded_json(
                    http.get(url)
                        .header("Accept", "application/vnd.github+json")
                        .header("X-GitHub-Api-Version", "2026-03-10")
                        .timeout(Duration::from_secs(4)),
                )
                .await
                .ok();
                bot.and_then(|bot| {
                    let login = format!("{slug}[bot]");
                    if !field(&bot, "login").eq_ignore_ascii_case(&login) {
                        return None;
                    }
                    let id = bot["id"].as_u64().filter(|v| *v != 0)?;
                    let name = field(&data, "name");
                    safe_identity(
                        if name.is_empty() { slug } else { name },
                        &format!("{id}+{login}@users.noreply.github.com"),
                    )
                })
            }
        }
        Owner::Github => github_user_identity(&data),
        Owner::Gitlab if a.public.auth_type == "job_token" => None,
        Owner::Gitlab => gitlab_user_identity(&data),
        _ => None,
    };
    let valid = match owner {
        Owner::Github if a.public.auth_type == "github_app" => !field(&data, "slug").is_empty(),
        Owner::Github => !field(&data, "login").is_empty(),
        Owner::Gitlab if a.public.auth_type == "job_token" => {
            data["id"].as_u64().is_some_and(|id| id > 0) && !field(&data, "status").is_empty()
        }
        Owner::Gitlab => !field(&data, "username").is_empty(),
        Owner::Grafana => data.is_array(),
        Owner::Signoz | Owner::Coolify => data.is_object(),
    };
    if !valid {
        return Err(OwnerError::Storage);
    }
    let mut result = json!({
        "ok":true,
        "provider": owner.provider(),
        "account": a.public.alias,
        "auth_type": a.public.auth_type,
    });
    if matches!(owner, Owner::Github | Owner::Gitlab) {
        result["default_commit_identity"] = json!(default_commit_identity);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn private_verification_uses_owner_token_and_returns_no_provider_body() {
        use axum::{Json, Router, http::HeaderMap, routing::get};
        let app = Router::new().route(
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
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let account = RevisionedAccount {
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
        };
        let result = verify(&account, Owner::Gitlab).await.unwrap();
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
        task.abort();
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
