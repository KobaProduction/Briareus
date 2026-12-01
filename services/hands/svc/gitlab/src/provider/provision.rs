use briareus_git::provision::GitLabCreate;
use briareus_hand_core::{HandError, ResolvedAccount, http::ApiSegment::Literal};
use reqwest::Method;
use serde_json::{Value, json};

use super::GitLab;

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
        let http = Self::client(&account)?;
        let mut payload = json!({"name":v.name,"path":v.path,"visibility":v.visibility,
            "description":v.description,"initialize_with_readme":v.initialize_with_readme});
        if !v.namespace.is_empty() {
            payload["namespace_id"] = json!(Self::namespace_id(&http, &v.namespace).await?);
        }
        let response = http
            .json_response(Method::POST, &[Literal("projects")], &[], Some(&payload))
            .await?;
        let data = response.body;
        let full_path = data["path_with_namespace"].as_str().unwrap_or_default();
        if response.status != 201
            || !data["path"]
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case(&v.path))
            || data["visibility"].as_str() != Some(&v.visibility)
            || (!v.namespace.is_empty()
                && !full_path.eq_ignore_ascii_case(&format!("{}/{}", v.namespace, v.path)))
        {
            return Err(HandError::InvalidResponse);
        }
        Ok(
            json!({"created":true,"account_id":account.id,"id":data["id"],"path_with_namespace":full_path,
            "url":data["web_url"],"visibility":data["visibility"],"default_branch":data["default_branch"]}),
        )
    }
}
