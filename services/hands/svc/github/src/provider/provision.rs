use briareus_git::provision::GitHubCreate;
use briareus_hand_core::{HandError, JsonHttp, ResolvedAccount, http::ApiSegment::Literal};
use reqwest::Method;
use serde_json::{Value, json};

use super::{GitHub, OwnerKind};

fn creation_installation_error(error: HandError) -> HandError {
    error.at_provisioning_phase(
        "github.create.installation_token",
        "verify the selected owner installation authority",
    )
}

fn confirmed_creation(data: &Value, status: u16, v: &GitHubCreate) -> Result<(), HandError> {
    if status != 201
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
    Ok(())
}

impl GitHub {
    async fn owner_installation_for_create(
        &self,
        jwt: &JsonHttp,
        owner: &str,
    ) -> Result<super::Installation, HandError> {
        Self::owner_installation(
            &jwt.with_provisioning_context(
                "github.create.owner_installation",
                "verify the selected App is installed on the exact owner",
            ),
            owner,
            false,
        )
        .await
        .map_err(|error| {
            error.at_provisioning_phase(
                "github.create.owner_installation",
                "verify the selected App is installed on the exact owner",
            )
        })
    }

    async fn app_creation_authority(
        &self,
        account: &ResolvedAccount,
        owner: &str,
    ) -> Result<(JsonHttp, OwnerKind), HandError> {
        let jwt = self.jwt_client(account)?;
        let install = self.owner_installation_for_create(&jwt, owner).await?;
        let scoped = jwt.with_provisioning_context(
            "github.create.installation_token",
            "verify the selected owner installation authority",
        );
        let http = self
            .installation_client(account, &scoped, install.id)
            .await
            .map_err(creation_installation_error)?;
        Ok((http, install.account.kind))
    }

    async fn creation_authority(
        &self,
        account: &ResolvedAccount,
        owner: &str,
    ) -> Result<(JsonHttp, OwnerKind), HandError> {
        match account.auth_type.as_str() {
            "github_token" => self.user_authority(account, owner).await,
            "github_app" => self.app_creation_authority(account, owner).await,
            _ => Err(HandError::Invalid(
                "unsupported GitHub authentication".into(),
            )),
        }
    }

    async fn create_request(
        &self,
        http: &JsonHttp,
        kind: OwnerKind,
        v: &GitHubCreate,
    ) -> Result<briareus_hand_core::http::JsonResponse, HandError> {
        let segments = match kind {
            OwnerKind::User => vec![Literal("user"), Literal("repos")],
            OwnerKind::Organization => vec![Literal("orgs"), Literal(&v.owner), Literal("repos")],
        };
        http.with_provisioning_context(
            "github.create.submit",
            "verify Repository creation or Administration write and owner policy; inspect the exact destination before retrying",
        ).json_response(Method::POST,&segments,&[],Some(&json!({
            "name":v.name,"private":v.private,
            "description":v.description,"auto_init":v.auto_init
        }))).await
    }
}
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
        let (http, kind) = self.creation_authority(&account, &v.owner).await?;
        let response = self.create_request(&http, kind, &v).await?;
        let data = response.body;
        confirmed_creation(&data, response.status, &v)?;
        Ok(
            json!({"created":true,"account_id":account.id,"full_name":data["full_name"],
            "url":data["html_url"],"private":data["private"],
            "default_branch":data["default_branch"],"id":data["id"]}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_receipt_never_accepts_another_owner() {
        let v: GitHubCreate = serde_json::from_value(json!({
            "account_id":"a","owner":"team","name":"repo","private":true
        }))
        .unwrap();
        let data = json!({"owner":{"login":"other"},"name":"repo",
            "full_name":"other/repo","id":9,"private":true});
        assert!(confirmed_creation(&data, 201, &v).is_err());
        assert!(confirmed_creation(&data, 202, &v).is_err());
    }
}
