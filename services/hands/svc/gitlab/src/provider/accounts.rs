use super::{GitLab, read::ReadClient};
mod operations;
use briareus_git::{
    accounts::{self, AccountOperation},
    domain::Provider,
    read::selected_account,
};
use briareus_hand_core::{
    AccountDirectory, HandError, ResolvedAccount,
    http::ApiSegment::{Literal, Opaque},
};
use reqwest::Method;
use serde_json::{Value, json};

fn profile(account: Option<&ResolvedAccount>) -> Value {
    match account {
        Some(a) => {
            json!({"account_id":a.id,"alias":a.alias,"base_url":a.base_url.trim_end_matches('/'),"api_url":format!("{}/api/v4",a.base_url.trim_end_matches('/')),
            "auth_type":a.auth_type,"credential_configured":!a.credential.is_empty(),"verify_tls":a.verify_tls,"ca_cert_pem_configured":a.ca_cert_pem.as_ref().is_some_and(|s|!s.is_empty())})
        }
        None => {
            json!({"account_id":"public","alias":"public","base_url":"https://gitlab.com","api_url":"https://gitlab.com/api/v4","auth_type":"public",
            "credential_configured":false,"verify_tls":true,"ca_cert_pem_configured":false})
        }
    }
}
fn level_name(level: &Value) -> &'static str {
    match level.as_i64() {
        Some(0) => "no_access",
        Some(5) => "minimal_access",
        Some(10) => "guest",
        Some(15) => "planner",
        Some(20) => "reporter",
        Some(30) => "developer",
        Some(40) => "maintainer",
        Some(50) => "owner",
        _ => "unknown",
    }
}
async fn optional_read(
    client: &ReadClient,
    path: &[briareus_hand_core::http::ApiSegment<'_>],
) -> Result<Option<Value>, HandError> {
    match client
        .raw_client()
        .json_response(Method::GET, path, &[], None)
        .await
    {
        Ok(r) => Ok(Some(r.body)),
        Err(HandError::Unauthorized | HandError::Forbidden | HandError::UpstreamStatus(404)) => {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}
async fn job_identity(client: &ReadClient) -> Result<Value, HandError> {
    let v = client.get(&[Literal("job")], &[]).await?.body;
    let id = v["id"]
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or(HandError::InvalidResponse)?;
    let status = v["status"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(HandError::InvalidResponse)?;
    Ok(
        json!({"id":id,"status":status,"pipeline_id":v["pipeline"]["id"].as_u64(),"project_id":v["pipeline"]["project_id"].as_u64()}),
    )
}

impl GitLab {
    pub(super) async fn account_operation<D: AccountDirectory>(
        &self,
        directory: &D,
        op: AccountOperation,
    ) -> Result<Value, HandError> {
        match op {
            AccountOperation::List => accounts::list(directory, Provider::GitLab, "", true).await,
            AccountOperation::GitLabStatus(v) => self.git_lab_status(directory, v).await,
            AccountOperation::GitLabCapabilities(v) => {
                self.git_lab_capabilities(directory, v).await
            }
            _ => Err(HandError::Configuration),
        }
    }
}
