//! Read-only provider verification; credentials never follow redirects.
use crate::accounts::{AuthType, Provider, ResolvedAccount};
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
    let v: Value = serde_json::from_slice(&body).map_err(|_| VerifyError)?;
    let result = match p.provider {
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
    Ok(result)
}
