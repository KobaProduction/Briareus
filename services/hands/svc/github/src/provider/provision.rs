use briareus_git::provision::GitHubCreate;
use briareus_hand_core::{HandError, ResolvedAccount, http::ApiSegment::Literal};
use reqwest::Method;
use serde_json::{Value, json};

use super::{GitHub, OwnerKind};

impl GitHub {
    pub(super) async fn create_repository(
        &self,
        account: ResolvedAccount,
        v: GitHubCreate,
    ) -> Result<Value, HandError> {
        if account.provider != "github" || !account.enabled || account.credential.trim().is_empty()
        {
            return Err(HandError::AccountUnavailable);
        }
        let (http, kind) = match account.auth_type.as_str() {
            "github_token" => self.user_authority(&account, &v.owner).await?,
            "github_app" => {
                let jwt = self.jwt_client(&account)?;
                let install = Self::owner_installation(
                    &jwt.with_provisioning_context(
                        "github.create.owner_installation",
                        "verify the selected App is installed on the exact owner",
                    ),
                    &v.owner,
                    false,
                )
                .await
                .map_err(|e| {
                    e.at_provisioning_phase(
                        "github.create.owner_installation",
                        "verify the selected App is installed on the exact owner",
                    )
                })?;
                (
                    self.installation_client(
                        &account,
                        &jwt.with_provisioning_context(
                            "github.create.installation_token",
                            "verify the selected owner installation authority",
                        ),
                        install.id,
                    )
                    .await
                    .map_err(|e| {
                        e.at_provisioning_phase(
                            "github.create.installation_token",
                            "verify the selected owner installation authority",
                        )
                    })?,
                    install.account.kind,
                )
            }
            _ => {
                return Err(HandError::Invalid(
                    "unsupported GitHub authentication".into(),
                ));
            }
        };
        let segments = match kind {
            OwnerKind::User => vec![Literal("user"), Literal("repos")],
            OwnerKind::Organization => vec![Literal("orgs"), Literal(&v.owner), Literal("repos")],
        };
        let response=http.with_provisioning_context("github.create.submit",
            "verify Repository creation or Administration write and owner policy; inspect the exact destination before retrying")
            .json_response(Method::POST,&segments,&[],Some(&json!({
            "name":v.name,"private":v.private,"description":v.description,"auto_init":v.auto_init
        }))).await?;
        let data = response.body;
        if response.status != 201
            || !data["owner"]["login"]
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case(&v.owner))
            || !data["name"]
                .as_str()
                .is_some_and(|x| x.eq_ignore_ascii_case(&v.name))
            || !data["full_name"]
                .as_str()
                .is_some_and(|name| name.eq_ignore_ascii_case(&format!("{}/{}", v.owner, v.name)))
            || data["id"].as_u64().unwrap_or_default() == 0
            || data["private"].as_bool() != Some(v.private)
        {
            return Err(HandError::InvalidResponse);
        }
        Ok(
            json!({"created":true,"account_id":account.id,"full_name":data["full_name"],"url":data["html_url"],
            "private":data["private"],"default_branch":data["default_branch"],"id":data["id"]}),
        )
    }
}
