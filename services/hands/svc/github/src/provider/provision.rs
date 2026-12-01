use briareus_git::provision::GitHubCreate;
use briareus_hand_core::{HandError, ResolvedAccount, http::ApiSegment::Literal};
use reqwest::Method;
use serde_json::{Value, json};

use super::{GitHub, OwnerKind, app_jwt};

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
                let jwt = self.client(&app_jwt(&account)?)?;
                let install = Self::owner_installation(&jwt, &v.owner, false).await?;
                (
                    self.installation_client(&jwt, install.id).await?,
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
        let response=http.json_response(Method::POST,&segments,&[],Some(&json!({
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
