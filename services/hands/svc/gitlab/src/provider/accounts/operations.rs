use super::*;

fn initial_capabilities(account: Option<&ResolvedAccount>) -> Value {
    let auth = account.map(|a| a.auth_type.as_str()).unwrap_or("public");
    json!({"account":profile(account),"auth_type":auth,
        "provider_permissions_known":false,"provider_permissions":{}})
}

fn public_capabilities(result: &mut Value) {
    result["provider_permissions_known"] = json!(true);
    result["provider_permissions"] = json!({"repository":"read"});
    result["note"] = json!("Anonymous public GitLab access; read-only.");
}

fn account_membership(data: &Value, authenticated: bool) -> Value {
    let mut access = json!({});
    if authenticated {
        for source in ["project_access", "group_access"] {
            if data["permissions"][source].is_object() {
                let level = &data["permissions"][source]["access_level"];
                access[source] = json!({"access_level":level,
                    "access_level_name":level_name(level)});
            }
        }
    }
    access
}

async fn selected_user(client: &ReadClient) -> Result<Value, HandError> {
    let response = client
        .get(&[Literal("user")], &[])
        .await
        .map_err(HandError::credential_rejection)?
        .body;
    if !response.is_object() {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({"id":response["id"],"username":response["username"],
        "name":response["name"],"state":response["state"],
        "web_url":response["web_url"]}))
}

fn confirmed_pat_permissions(data: &Value, result: &mut Value) {
    result["provider_permissions_known"] = json!(data["scopes"].is_array());
    result["provider_permissions"] = json!({
        "scopes":data["scopes"].as_array().cloned().unwrap_or_default(),
        "active":data["active"],"expires_at":data["expires_at"]});
}

fn capability_scope(auth: &str, authenticated: bool, result: &mut Value) {
    result["potential_capabilities"] = json!(accounts::potential(Provider::GitLab, auth));
    result["permission_scope"] = json!(if auth == "job_token" {
        "ci-job-endpoint-dependent"
    } else {
        accounts::scope(Provider::GitLab, !authenticated)
    });
}

async fn standard_status(
    client: &ReadClient,
    account: Option<&ResolvedAccount>,
) -> Result<Value, HandError> {
    let user = if account.is_some() {
        selected_user(client).await?
    } else {
        Value::Null
    };
    let version = optional_read(client, &[Literal("version")])
        .await?
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let mut result = json!({"account":profile(account),
        "authenticated_user":user,"gitlab_version":version,"status":"ok"});
    if account.is_none() {
        result["access_mode"] = json!("public_anonymous");
    }
    Ok(result)
}
impl GitLab {
    async fn job_capabilities(
        &self,
        client: &ReadClient,
        repository: &str,
        result: &mut Value,
    ) -> Result<(), HandError> {
        let job = job_identity(client).await?;
        if !repository.trim().is_empty() {
            return Err(HandError::Invalid("CI job token cannot inspect general project membership permissions; check the supported operation and project job-token allowlist".into()));
        }
        result["authenticated_job"] = job;
        result["access_mode"] = json!("ci_job_token");
        result["note"] = json!(
            "Valid only while the issuing job runs; supported operations depend on GitLab version, job allowlist and triggering user. No account-global permission map."
        );
        Ok(())
    }

    async fn pat_capabilities(
        &self,
        client: &ReadClient,
        result: &mut Value,
    ) -> Result<(), HandError> {
        let data = optional_read(
            client,
            &[Literal("personal_access_tokens"), Literal("self")],
        )
        .await?;
        if let Some(data) = data.filter(Value::is_object) {
            confirmed_pat_permissions(&data, result);
        } else {
            client
                .get(&[Literal("user")], &[])
                .await
                .map_err(HandError::credential_rejection)?;
            result["note"] = json!(
                "GitLab did not expose PAT self-inspection for this server/token; effective rights remain project/resource dependent."
            );
        }
        Ok(())
    }

    async fn general_capabilities(
        &self,
        client: &ReadClient,
        result: &mut Value,
    ) -> Result<(), HandError> {
        client
            .get(&[Literal("user")], &[])
            .await
            .map_err(HandError::credential_rejection)?;
        result["note"] = json!(
            "This GitLab auth type has no reliable account-global permission map; effective rights are project/resource dependent."
        );
        Ok(())
    }

    async fn fill_capabilities(
        &self,
        client: &ReadClient,
        auth: &str,
        repository: &str,
        result: &mut Value,
    ) -> Result<(), HandError> {
        match auth {
            "public" => {
                public_capabilities(result);
                Ok(())
            }
            "job_token" => self.job_capabilities(client, repository, result).await,
            "private_token" => self.pat_capabilities(client, result).await,
            _ => self.general_capabilities(client, result).await,
        }
    }

    async fn project_capabilities(
        &self,
        client: &ReadClient,
        project: &str,
        authenticated: bool,
    ) -> Result<Value, HandError> {
        let data = client
            .get(&[Literal("projects"), Opaque(project)], &[])
            .await?
            .body;
        if !data.is_object() {
            return Err(HandError::InvalidResponse);
        }
        let access = account_membership(&data, authenticated);
        Ok(json!({"selector":project,"id":data["id"],
            "path_with_namespace":data["path_with_namespace"],
            "visibility":data["visibility"],"access":access}))
    }
}
impl GitLab {
    pub(super) async fn git_lab_status<D: AccountDirectory>(
        &self,
        directory: &D,
        v: accounts::Selected,
    ) -> Result<Value, HandError> {
        let account = selected_account(directory, &v.account_id).await?;
        let client = ReadClient::new(self, account.clone())?;
        if account.as_ref().is_some_and(|a| a.auth_type == "job_token") {
            let job = job_identity(&client).await?;
            return Ok(json!({"account":profile(account.as_ref()),
            "authenticated_user":null,"authenticated_job":job,
            "gitlab_version":{},"status":"ok","access_mode":"ci_job_token"}));
        }
        standard_status(&client, account.as_ref()).await
    }

    pub(super) async fn git_lab_capabilities<D: AccountDirectory>(
        &self,
        directory: &D,
        v: accounts::Capabilities,
    ) -> Result<Value, HandError> {
        let account = selected_account(directory, &v.account_id).await?;
        let client = ReadClient::new(self, account.clone())?;
        let auth = account
            .as_ref()
            .map(|a| a.auth_type.as_str())
            .unwrap_or("public");
        let mut result = initial_capabilities(account.as_ref());
        self.fill_capabilities(&client, auth, &v.repository, &mut result)
            .await?;
        let project = v.repository.trim();
        if !project.is_empty() {
            result["project"] = self
                .project_capabilities(&client, project, account.is_some())
                .await?;
        }
        capability_scope(auth, account.is_some(), &mut result);
        Ok(result)
    }
}

#[cfg(test)]
mod account_contracts {
    use super::*;

    #[test]
    fn membership_rights_are_never_inferred_for_public_access() {
        let data = json!({"permissions":{"project_access":{"access_level":40},
            "group_access":{"access_level":30}}});
        assert_eq!(account_membership(&data, false), json!({}));
        let selected = account_membership(&data, true);
        assert_eq!(selected["project_access"]["access_level"], 40);
        assert_eq!(selected["group_access"]["access_level"], 30);
    }
}
