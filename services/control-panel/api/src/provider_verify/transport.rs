//! Provider-specific read-only HTTP requests and bounded response admission.
use super::diagnostics::{VerifyError, VerifyErrorKind, status_error, transport_error};
use crate::accounts::{AccountPublic, AuthType, Provider};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) async fn bounded_json(
    request: reqwest::RequestBuilder,
    auth: AuthType,
) -> Result<Value, VerifyError> {
    let response = request.send().await.map_err(transport_error)?;
    if response.status().is_success() {
        return read_success_json(response).await;
    }
    Err(classify_rejection(response, auth).await)
}

async fn classify_rejection(mut response: reqwest::Response, auth: AuthType) -> VerifyError {
    let status = response.status();
    let rate_limited = status == reqwest::StatusCode::FORBIDDEN
        && response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|value| value == "0");
    // Only bounded 401 evidence can confirm expiry/revocation. A failed
    // diagnostic read must not change the original HTTP classification.
    let detail = if status == reqwest::StatusCode::UNAUTHORIZED && auth != AuthType::GithubApp {
        read_unauthorized_detail(&mut response).await
    } else {
        None
    };
    status_error(status, auth, detail.as_ref(), rate_limited)
}

async fn read_unauthorized_detail(response: &mut reqwest::Response) -> Option<Value> {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if chunk.len() > 8192usize.saturating_sub(body.len()) {
            break;
        }
        body.extend_from_slice(&chunk);
        if let Ok(value) = serde_json::from_slice::<Value>(&body) {
            return Some(value);
        }
    }
    None
}

async fn read_success_json(mut response: reqwest::Response) -> Result<Value, VerifyError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if chunk.len() > (1024 * 1024usize).saturating_sub(body.len()) {
            return Err(VerifyErrorKind::ResponseTooLarge.into());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| VerifyErrorKind::InvalidResponse.into())
}

fn with_trusted_ca(
    mut builder: reqwest::ClientBuilder,
    pem: &str,
) -> Result<reqwest::ClientBuilder, VerifyError> {
    let certificates = reqwest::Certificate::from_pem_bundle(pem.replace("\\n", "\n").as_bytes())
        .map_err(|_| VerifyErrorKind::InvalidCa)?;
    if certificates.is_empty() {
        return Err(VerifyErrorKind::InvalidCa.into());
    }
    for certificate in certificates {
        builder = builder.add_root_certificate(certificate);
    }
    Ok(builder)
}

pub(super) fn verification_http_client(
    account: &AccountPublic,
) -> Result<reqwest::Client, VerifyError> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .user_agent("briareus-control-panel-api");
    if !account.verify_tls {
        builder = builder.danger_accept_invalid_certs(true);
    } else if let Some(pem) = &account.ca_cert_pem {
        builder = with_trusted_ca(builder, pem)?;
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
        Provider::Waylane => "/api/admin",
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

fn authorization(
    request: reqwest::RequestBuilder,
    account: &AccountPublic,
    credential: &str,
) -> Result<reqwest::RequestBuilder, VerifyError> {
    Ok(match account.auth_type {
        AuthType::GithubApp => {
            let jwt = github_app_jwt(account, credential)?;
            request.bearer_auth(&*jwt)
        }
        AuthType::PrivateToken => request.header("PRIVATE-TOKEN", credential),
        AuthType::JobToken => request.header("JOB-TOKEN", credential),
        AuthType::WaylaneApiKey => request.header("X-Api-Key", credential),
        AuthType::SignozApiKey => request.header("SIGNOZ-API-KEY", credential),
        _ => request.bearer_auth(credential),
    })
}

pub(super) fn verification_request(
    http: &reqwest::Client,
    account: &AccountPublic,
    credential: &str,
) -> Result<reqwest::RequestBuilder, VerifyError> {
    let path = verification_path(account);
    let request = http
        .get(format!("{}{path}", account.base_url.trim_end_matches('/')))
        .header("Accept", "application/json");
    let mut request = authorization(request, account, credential)?;
    if account.provider == Provider::Github {
        request = request
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2026-03-10");
    }
    Ok(request)
}
