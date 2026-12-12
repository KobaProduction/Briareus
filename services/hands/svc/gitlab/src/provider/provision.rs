use briareus_git::provision::GitLabCreate;
use briareus_hand_core::{HandError, JsonHttp, ResolvedAccount, http::ApiSegment::Literal};
use reqwest::Method;
use serde_json::{Value, json};

use super::GitLab;

fn create_payload(v: &GitLabCreate) -> Value {
    json!({"name":v.name,"path":v.path,"visibility":v.visibility,
        "description":v.description,"initialize_with_readme":v.initialize_with_readme})
}

fn created_project(
    account: &ResolvedAccount,
    v: &GitLabCreate,
    namespace: &str,
    response: briareus_hand_core::http::JsonResponse,
) -> Result<Value, HandError> {
    let data = response.body;
    let full = data["path_with_namespace"].as_str().unwrap_or_default();
    if response.status != 201
        || !data["path"]
            .as_str()
            .is_some_and(|p| p.eq_ignore_ascii_case(&v.path))
        || data["visibility"].as_str() != Some(v.visibility.as_str())
        || !full.eq_ignore_ascii_case(&format!("{}/{}", namespace, v.path))
        || data["id"].as_u64().unwrap_or_default() == 0
    {
        return Err(HandError::InvalidResponse);
    }
    Ok(
        json!({"created":true,"account_id":account.id,"id":data["id"],
        "path_with_namespace":full,"url":data["web_url"],
        "visibility":data["visibility"],"default_branch":data["default_branch"]}),
    )
}

impl GitLab {
    async fn project_namespace(
        &self,
        http: &JsonHttp,
        v: &GitLabCreate,
        payload: &mut Value,
    ) -> Result<String, HandError> {
        if v.namespace.is_empty() {
            return self.user_namespace(http).await;
        }
        const HINT: &str = "verify exact destination namespace and project creation rights";
        let scoped = http.with_provisioning_context("gitlab.create.namespace", HINT);
        let id = Self::namespace_id(&scoped, &v.namespace)
            .await
            .map_err(|error| error.at_provisioning_phase("gitlab.create.namespace", HINT))?;
        payload["namespace_id"] = json!(id);
        Ok(v.namespace.clone())
    }

    async fn user_namespace(&self, http: &JsonHttp) -> Result<String, HandError> {
        // Default owner is confirmed via /user, never inferred from an alias.
        let user=http.with_provisioning_context(
            "gitlab.create.user_identity",
            "verify the authenticated user; service accounts require an eligible explicit group namespace",
        ).json(Method::GET,&["user"],&[],None).await?;
        user["username"]
            .as_str()
            .filter(|value| !value.is_empty() && !value.contains('/'))
            .map(str::to_owned)
            .ok_or(HandError::InvalidResponse)
    }

    async fn submit_project(
        &self,
        http: &JsonHttp,
        payload: &Value,
    ) -> Result<briareus_hand_core::http::JsonResponse, HandError> {
        http.with_provisioning_context(
            "gitlab.create.submit",
            "verify API scope, namespace project creation and visibility policies; inspect the exact destination before retrying",
        ).json_response(
            Method::POST,&[Literal("projects")],&[],Some(payload)).await
    }
}
impl GitLab {
    pub(super) async fn create_project(
        &self,
        account: ResolvedAccount,
        v: GitLabCreate,
    ) -> Result<Value, HandError> {
        if account.auth_type == "job_token" {
            return Err(HandError::Invalid(
                "project creation requires an authorized GitLab user token".into(),
            ));
        }
        let http = self.client(&account)?;
        let mut payload = create_payload(&v);
        let namespace = self.project_namespace(&http, &v, &mut payload).await?;
        let response = self.submit_project(&http, &payload).await?;
        created_project(&account, &v, &namespace, response)
    }
}
