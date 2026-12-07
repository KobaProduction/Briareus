use super::{GitLab, read::ReadClient};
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
            AccountOperation::GitLabStatus(v) => {
                let account = selected_account(directory, &v.account_id).await?;
                let client = ReadClient::new(self, account.clone())?;
                if account.as_ref().is_some_and(|a| a.auth_type == "job_token") {
                    let job = job_identity(&client).await?;
                    return Ok(
                        json!({"account":profile(account.as_ref()),"authenticated_user":null,
                        "authenticated_job":job,"gitlab_version":{},"status":"ok","access_mode":"ci_job_token"}),
                    );
                }
                let user = if account.is_some() {
                    let r = client
                        .get(&[Literal("user")], &[])
                        .await
                        .map_err(HandError::credential_rejection)?
                        .body;
                    if !r.is_object() {
                        return Err(HandError::InvalidResponse);
                    }
                    json!({"id":r["id"],"username":r["username"],"name":r["name"],"state":r["state"],"web_url":r["web_url"]})
                } else {
                    Value::Null
                };
                let version = optional_read(&client, &[Literal("version")])
                    .await?
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({}));
                let mut result = json!({"account":profile(account.as_ref()),"authenticated_user":user,"gitlab_version":version,"status":"ok"});
                if account.is_none() {
                    result["access_mode"] = json!("public_anonymous");
                }
                Ok(result)
            }
            AccountOperation::GitLabCapabilities(v) => {
                let account = selected_account(directory, &v.account_id).await?;
                let client = ReadClient::new(self, account.clone())?;
                let auth = account
                    .as_ref()
                    .map(|a| a.auth_type.as_str())
                    .unwrap_or("public");
                let mut result = json!({"account":profile(account.as_ref()),"auth_type":auth,"provider_permissions_known":false,"provider_permissions":{}});
                if auth == "public" {
                    result["provider_permissions_known"] = json!(true);
                    result["provider_permissions"] = json!({"repository":"read"});
                    result["note"] = json!("Anonymous public GitLab access; read-only.");
                } else if auth == "job_token" {
                    let job = job_identity(&client).await?;
                    if !v.repository.trim().is_empty() {
                        return Err(HandError::Invalid("CI job token cannot inspect general project membership permissions; check the supported operation and project job-token allowlist".into()));
                    }
                    result["authenticated_job"] = job;
                    result["access_mode"] = json!("ci_job_token");
                    result["note"] = json!(
                        "Valid only while the issuing job runs; supported operations depend on GitLab version, job allowlist and triggering user. No account-global permission map."
                    );
                } else if auth == "private_token" {
                    let data = optional_read(
                        &client,
                        &[Literal("personal_access_tokens"), Literal("self")],
                    )
                    .await?;
                    if let Some(data) = data.filter(Value::is_object) {
                        result["provider_permissions_known"] = json!(data["scopes"].is_array());
                        result["provider_permissions"] = json!({"scopes":data["scopes"].as_array().cloned().unwrap_or_default(),"active":data["active"],"expires_at":data["expires_at"]});
                    } else {
                        // A missing PAT self endpoint is not evidence that the credential works.
                        client
                            .get(&[Literal("user")], &[])
                            .await
                            .map_err(HandError::credential_rejection)?;
                        result["note"] = json!(
                            "GitLab did not expose PAT self-inspection for this server/token; effective rights remain project/resource dependent."
                        );
                    }
                } else {
                    client
                        .get(&[Literal("user")], &[])
                        .await
                        .map_err(HandError::credential_rejection)?;
                    result["note"] = json!(
                        "This GitLab auth type has no reliable account-global permission map; effective rights are project/resource dependent."
                    );
                }
                let project = v.repository.trim();
                if !project.is_empty() {
                    let data = client
                        .get(&[Literal("projects"), Opaque(project)], &[])
                        .await?
                        .body;
                    if !data.is_object() {
                        return Err(HandError::InvalidResponse);
                    }
                    let mut access = json!({});
                    if account.is_some() {
                        for source in ["project_access", "group_access"] {
                            if data["permissions"][source].is_object() {
                                let level = &data["permissions"][source]["access_level"];
                                access[source] = json!({"access_level":level,"access_level_name":level_name(level)});
                            }
                        }
                    }
                    result["project"] = json!({"selector":project,"id":data["id"],"path_with_namespace":data["path_with_namespace"],"visibility":data["visibility"],"access":access});
                }
                result["potential_capabilities"] =
                    json!(accounts::potential(Provider::GitLab, auth));
                result["permission_scope"] = json!(if auth == "job_token" {
                    "ci-job-endpoint-dependent"
                } else {
                    accounts::scope(Provider::GitLab, account.is_none())
                });
                Ok(result)
            }
            _ => Err(HandError::Configuration),
        }
    }
}
