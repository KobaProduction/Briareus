//! Read-only provider verification; credentials never follow redirects.
use crate::{
    accounts::{AuthType, Provider, ResolvedAccount},
    policies::CommitIdentity,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error)]
#[error("candidate verification failed")]
pub struct VerifyError;
#[derive(Deserialize)]
struct GitHubIdentity {
    login: Option<String>,
    slug: Option<String>,
    name: Option<String>,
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
async fn bounded_json(request: reqwest::RequestBuilder) -> Result<Value, VerifyError> {
    let mut response = request.send().await.map_err(|_| VerifyError)?;
    if !response.status().is_success() {
        return Err(VerifyError);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| VerifyError)? {
        if body.len() + chunk.len() > 1024 * 1024 {
            return Err(VerifyError);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| VerifyError)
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
    let bot = bounded_json(request).await.ok()?;
    github_bot_identity(app, &bot)
}

pub async fn verify(a: &ResolvedAccount) -> Result<Value, VerifyError> {
    let p = &a.account;
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .user_agent("briareus-control-panel-api");
    if !p.verify_tls {
        builder = builder.danger_accept_invalid_certs(true);
    } else if let Some(pem) = &p.ca_cert_pem {
        for cert in reqwest::Certificate::from_pem_bundle(pem.replace("\\n", "\n").as_bytes())
            .map_err(|_| VerifyError)?
        {
            builder = builder.add_root_certificate(cert);
        }
    }
    let http = builder.build().map_err(|_| VerifyError)?;
    let path = match p.provider {
        Provider::Github if p.auth_type == AuthType::GithubApp => "/app",
        Provider::Github => "/user",
        Provider::Gitlab => "/api/v4/user",
        Provider::Grafana => "/api/search?limit=1",
        Provider::Signoz => "/api/v1/service_accounts/me",
        Provider::Coolify => "/api/v1/teams/current",
    };
    let mut request = http
        .get(format!("{}{path}", p.base_url.trim_end_matches('/')))
        .header("Accept", "application/json");
    match p.auth_type {
        AuthType::GithubApp => {
            let app = p
                .external_id
                .as_deref()
                .filter(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()))
                .ok_or(VerifyError)?;
            let now = chrono::Utc::now().timestamp();
            let pem = zeroize::Zeroizing::new(a.credential.replace("\\n", "\n"));
            let key =
                jsonwebtoken::EncodingKey::from_rsa_pem(pem.as_bytes()).map_err(|_| VerifyError)?;
            let jwt = zeroize::Zeroizing::new(
                jsonwebtoken::encode(
                    &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256),
                    &json!({"iat":now-60,"exp":now+540,"iss":app}),
                    &key,
                )
                .map_err(|_| VerifyError)?,
            );
            request = request.bearer_auth(&*jwt);
        }
        AuthType::PrivateToken => request = request.header("PRIVATE-TOKEN", &**a.credential),
        AuthType::JobToken => request = request.header("JOB-TOKEN", &**a.credential),
        AuthType::SignozApiKey => request = request.header("SIGNOZ-API-KEY", &**a.credential),
        _ => request = request.bearer_auth(&*a.credential),
    }
    if p.provider == Provider::Github {
        request = request
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10");
    }
    let v = bounded_json(request).await?;
    let default_commit_identity = match (p.provider, p.auth_type) {
        (Provider::Github, AuthType::GithubApp) => github_app_identity(&http, &v).await,
        (Provider::Github, _) => github_user_identity(&v),
        (Provider::Gitlab, _) => gitlab_user_identity(&v),
        _ => None,
    };
    let mut result = match p.provider {
        Provider::Github => {
            let v: GitHubIdentity = serde_json::from_value(v).map_err(|_| VerifyError)?;
            json!({"ok":true,"provider":"github","account":p.alias,"auth_type":p.auth_type,"app_id":p.external_id,"login":v.login,"slug":v.slug,"name":v.name})
        }
        Provider::Gitlab => {
            let v: GitLabIdentity = serde_json::from_value(v).map_err(|_| VerifyError)?;
            json!({"ok":true,"provider":"gitlab","account":p.alias,"user_id":v.id,"username":v.username,"name":v.name,"base_url":p.base_url})
        }
        Provider::Grafana if v.is_array() => {
            json!({"ok":true,"provider":"grafana","account":p.alias,"base_url":p.base_url})
        }
        Provider::Signoz if v.is_object() => {
            json!({"ok":true,"provider":"signoz","account":p.alias,"base_url":p.base_url,"service_account":v})
        }
        Provider::Coolify if v.is_object() => {
            json!({"ok":true,"provider":"coolify","account":p.alias,"base_url":p.base_url,"team":v})
        }
        _ => return Err(VerifyError),
    };
    if p.provider.supports_commit_identity() {
        result["default_commit_identity"] = json!(default_commit_identity);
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
            let serialized = result.to_string();
            assert!(!serialized.contains("fixture-token"));
            assert!(!serialized.contains("override@example.test"));
        }
        server.abort();
    }
}
