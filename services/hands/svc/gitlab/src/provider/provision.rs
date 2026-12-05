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
        let http = self.client(&account)?;
        let mut payload = json!({"name":v.name,"path":v.path,"visibility":v.visibility,
            "description":v.description,"initialize_with_readme":v.initialize_with_readme});
        let namespace = if v.namespace.is_empty() {
            // The provider default namespace belongs to the authenticated
            // user, never to an inferred account alias or another group.
            let user = http.with_provisioning_context("gitlab.create.user_identity",
                "verify the authenticated user; service accounts require an eligible explicit group namespace")
                .json(Method::GET, &["user"], &[], None).await?;
            user["username"]
                .as_str()
                .filter(|s| !s.is_empty() && !s.contains('/'))
                .ok_or(HandError::InvalidResponse)?
                .to_owned()
        } else {
            const HINT: &str = "verify exact destination namespace and project creation rights";
            payload["namespace_id"] = json!(
                Self::namespace_id(
                    &http.with_provisioning_context("gitlab.create.namespace", HINT),
                    &v.namespace
                )
                .await
                .map_err(|e| e.at_provisioning_phase("gitlab.create.namespace", HINT))?
            );
            v.namespace.clone()
        };
        let response = http
            .with_provisioning_context("gitlab.create.submit",
                "verify API scope, namespace project creation and visibility policies; inspect the exact destination before retrying")
            .json_response(Method::POST, &[Literal("projects")], &[], Some(&payload))
            .await?;
        let data = response.body;
        let full_path = data["path_with_namespace"].as_str().unwrap_or_default();
        if response.status != 201
            || !data["path"]
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case(&v.path))
            || data["visibility"].as_str() != Some(&v.visibility)
            || !full_path.eq_ignore_ascii_case(&format!("{}/{}", namespace, v.path))
            || data["id"].as_u64().unwrap_or_default() == 0
        {
            return Err(HandError::InvalidResponse);
        }
        Ok(
            json!({"created":true,"account_id":account.id,"id":data["id"],"path_with_namespace":full_path,
            "url":data["web_url"],"visibility":data["visibility"],"default_branch":data["default_branch"]}),
        )
    }
}
