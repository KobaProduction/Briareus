//! Provider-specific verification projections; only validated fields leave the boundary.
use super::diagnostics::{VerifyError, VerifyErrorKind};
use crate::accounts::{AccountPublic, AuthType, Provider};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
struct GitHubIdentity {
    id: Option<u64>,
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

fn matches_app_id(account: &AccountPublic, identity: &GitHubIdentity) -> bool {
    account
        .external_id
        .as_deref()
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|id| id > 0 && Some(id) == identity.id)
}

fn github_verification_result(
    account: &crate::accounts::AccountPublic,
    response: Value,
) -> Result<Value, VerifyError> {
    let identity: GitHubIdentity =
        serde_json::from_value(response).map_err(|_| VerifyErrorKind::InvalidResponse)?;
    let login = if account.auth_type == AuthType::GithubApp {
        if !matches_app_id(account, &identity) {
            return Err(VerifyErrorKind::InvalidResponse.into());
        }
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

fn observability_verification_result(
    account: &AccountPublic,
    response: Value,
) -> Result<Value, VerifyError> {
    match account.provider {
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

pub(super) fn provider_verification_result(
    account: &AccountPublic,
    response: Value,
) -> Result<Value, VerifyError> {
    match account.provider {
        Provider::Github => github_verification_result(account, response),
        Provider::Gitlab if account.auth_type == AuthType::JobToken => {
            gitlab_job_verification_result(account, response)
        }
        Provider::Gitlab => gitlab_user_verification_result(account, response),
        Provider::Waylane
            if response["id"].as_u64().is_some_and(|id| id > 0) && response["role"].is_object() =>
        {
            Ok(json!({"ok":true,"provider":"waylane","account":account.alias}))
        }
        _ => observability_verification_result(account, response),
    }
}
