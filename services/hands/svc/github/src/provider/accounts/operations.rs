use super::*;

struct RateTransport {
    http: JsonHttp,
    mode: &'static str,
    reader: String,
    revision: String,
}

impl RateTransport {
    fn public(access: PublicAccess) -> Self {
        let mode = access.mode();
        Self {
            http: access.http,
            mode,
            reader: access.reader,
            revision: access.revision,
        }
    }

    fn selected(http: JsonHttp, mode: &'static str, account: &ResolvedAccount) -> Self {
        Self {
            http,
            mode,
            reader: String::new(),
            revision: account.updated_at.clone(),
        }
    }
}

impl GitHub {
    async fn app_rate_transport(
        &self,
        account: &ResolvedAccount,
        repository: &str,
    ) -> Result<RateTransport, HandError> {
        let jwt = self.jwt_client(account)?;
        let id = self.app_rate_installation(&jwt, repository).await?;
        let http = self.installation_client(account, &jwt, id).await?;
        Ok(RateTransport::selected(http, "installation", account))
    }
}
impl GitHub {
    async fn app_rate_installation(
        &self,
        jwt: &JsonHttp,
        repository: &str,
    ) -> Result<u64, HandError> {
        if repository.is_empty() {
            return Ok(*self
                .installations(jwt)
                .await?
                .first()
                .ok_or(HandError::AccountUnavailable)?);
        }
        let (owner, repo) = required_repo(repository)?;
        super::super::repository_installation(jwt, owner, repo).await
    }

    async fn rate_transport<D: AccountDirectory>(
        &self,
        directory: &D,
        account: Option<&ResolvedAccount>,
        repository: &str,
    ) -> Result<RateTransport, HandError> {
        match account {
            None => Ok(RateTransport::public(
                self.public_transport(directory).await?,
            )),
            Some(account) if account.auth_type == "github_token" => {
                let http = self.scoped_client(account, "user_token", account.credential.trim())?;
                Ok(RateTransport::selected(http, "user_token", account))
            }
            Some(account) if account.auth_type == "github_app" => {
                self.app_rate_transport(account, repository).await
            }
            _ => Err(HandError::Forbidden),
        }
    }
}
impl GitHub {
    async fn app_repository_list(
        &self,
        account: &ResolvedAccount,
    ) -> Result<(Vec<Value>, Value), HandError> {
        let jwt = self.jwt_client(account)?;
        let mut repos = Vec::new();
        let mut seen = BTreeSet::new();
        let mut identity_http = None;
        for id in self.installations(&jwt).await? {
            let http = self.installation_client(account, &jwt, id).await?;
            if identity_http.is_none() {
                identity_http = Some(http.clone());
            }
            for item in self.list_repos(&http, Some(id), false).await? {
                if seen.insert(string(&item["full_name"]).to_lowercase()) {
                    repos.push(item);
                }
            }
        }
        let http = identity_http.ok_or(HandError::AccountUnavailable)?;
        Ok((repos, self.identity(account, &http).await?))
    }

    async fn user_repository_list(
        &self,
        account: &ResolvedAccount,
    ) -> Result<(Vec<Value>, Value), HandError> {
        let http = self.scoped_client(account, "user_token", account.credential.trim())?;
        let repos = self.list_repos(&http, None, false).await?;
        Ok((repos, self.identity(account, &http).await?))
    }

    async fn repository_list_for_account(
        &self,
        account: &ResolvedAccount,
    ) -> Result<(Vec<Value>, Value), HandError> {
        match account.auth_type.as_str() {
            "github_token" => self.user_repository_list(account).await,
            "github_app" => self.app_repository_list(account).await,
            _ => Err(HandError::Forbidden),
        }
    }
}
impl GitHub {
    async fn public_capabilities<D: AccountDirectory>(
        &self,
        directory: &D,
    ) -> Result<Value, HandError> {
        let public = self.public_transport(directory).await?;
        Ok(json!({"account_id":"public","auth_type":"public",
            "identity":{"login":"public","type":"Public"},
            "provider_permissions":{"contents":"read"},"provider_permissions_known":true,
            "transport_auth":public.transport(),"reader_account":public.reader,
            "note":if public.reader.is_empty(){"Anonymous public GitHub access; read-only."}
                else {"Authenticated public GitHub access; read-only."}}))
    }

    async fn user_capabilities(&self, account: &ResolvedAccount) -> Result<Value, HandError> {
        let http = self.scoped_client(account, "user_token", account.credential.trim())?;
        let data = http.json(Method::GET, &["user"], &[], None).await?;
        if !data.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(
            json!({"account_id":account.id,"auth_type":account.auth_type,
            "identity":{"login":string(&data["login"]),
                "name":string(&data["name"]),"type":string(&data["type"])},
            "provider_permissions":{},"provider_permissions_known":false,
            "note":"GitHub user tokens do not expose one reliable account-global permission map; effective rights are repository/resource dependent."}),
        )
    }

    async fn app_capabilities(&self, account: &ResolvedAccount) -> Result<Value, HandError> {
        let http = self.jwt_client(account)?;
        let data = http.json(Method::GET, &["app"], &[], None).await?;
        let permissions = data["permissions"]
            .as_object()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|(key, value)| (key, json!(string(&value))))
            .collect::<serde_json::Map<_, _>>();
        Ok(
            json!({"account_id":account.id,"auth_type":account.auth_type,
            "identity":{"app_id":account.external_id,"slug":string(&data["slug"]),
                "name":string(&data["name"])},"provider_permissions":permissions,
            "provider_permissions_known":true,
            "note":"GitHub App permissions are the application ceiling; installation/repository selection can further reduce effective rights."}),
        )
    }

    async fn selected_capabilities<D: AccountDirectory>(
        &self,
        directory: &D,
        account: Option<&ResolvedAccount>,
    ) -> Result<Value, HandError> {
        match account {
            None => self.public_capabilities(directory).await,
            Some(account) if account.auth_type == "github_token" => {
                self.user_capabilities(account).await
            }
            Some(account) if account.auth_type == "github_app" => {
                self.app_capabilities(account).await
            }
            _ => Err(HandError::Forbidden),
        }
    }
}
impl GitHub {
    fn public_status(&self, result: &mut Value, access: &RepoAccess) -> Result<(), HandError> {
        let public = access
            .public
            .as_ref()
            .ok_or(HandError::AccountUnavailable)?;
        result["auth_type"] = json!("public");
        result["access_mode"] = json!(public.mode());
        result["public_reader_account"] = json!(public.reader);
        result["rate_limits"] = public.rate_status(&self.rates);
        if access.fallback {
            let account = access
                .account
                .as_ref()
                .ok_or(HandError::AccountUnavailable)?;
            result["auth_type"] = json!(account.auth_type);
            result["selected_account_id"] = json!(account.id);
            result["access_mode"] = json!("public_read_fallback");
        }
        Ok(())
    }

    fn authenticated_status(
        &self,
        result: &mut Value,
        access: &RepoAccess,
    ) -> Result<(), HandError> {
        let account = access
            .account
            .as_ref()
            .ok_or(HandError::AccountUnavailable)?;
        result["auth_type"] = json!(account.auth_type);
        result["access_mode"] = json!(if access.installation_id.is_some() {
            "installation"
        } else {
            "user_token"
        });
        result["rate_limits"] = self.rate_status(account);
        if let Some(id) = access.installation_id {
            result["installation_id"] = json!(id);
            result["app_id"] = json!(account.external_id);
        }
        Ok(())
    }

    async fn status_identity(&self, access: &RepoAccess) -> Result<Value, HandError> {
        let Some(account) = access.account.as_ref() else {
            return Ok(access
                .public
                .as_ref()
                .ok_or(HandError::AccountUnavailable)?
                .identity());
        };
        if !access.fallback {
            return self.identity(account, &access.http).await;
        }
        let jwt = self.jwt_client(account)?;
        let id = *self
            .installations(&jwt)
            .await?
            .first()
            .ok_or(HandError::AccountUnavailable)?;
        let http = self.installation_client(account, &jwt, id).await?;
        self.identity(account, &http).await
    }
}
impl GitHub {
    pub(super) async fn account_status<D: AccountDirectory>(
        &self,
        directory: &D,
        v: accounts::StatusInput,
    ) -> Result<Value, HandError> {
        let repository = v.repository.trim();
        let account = selected_account(directory, &v.account_id).await?;
        let access = self
            .repository_access(directory, account, repository)
            .await?;
        let data = Self::repository_metadata(&access, repository).await?;
        let mut result = json!({"repository":data["full_name"].as_str().unwrap_or(repository),
            "default_branch":string(&data["default_branch"]),
            "private":data["private"]==true,"status":"ok"});
        if access.public.is_some() {
            self.public_status(&mut result, &access)?;
        } else {
            self.authenticated_status(&mut result, &access)?;
        }
        result["app_identity"] = self.status_identity(&access).await?;
        Ok(result)
    }

    pub(super) async fn account_capabilities<D: AccountDirectory>(
        &self,
        directory: &D,
        v: accounts::Capabilities,
    ) -> Result<Value, HandError> {
        let account = selected_account(directory, &v.account_id).await?;
        let mut result = self
            .selected_capabilities(directory, account.as_ref())
            .await?;
        let auth = account
            .as_ref()
            .map(|a| a.auth_type.as_str())
            .unwrap_or("public");
        result["potential_capabilities"] = json!(accounts::potential(Provider::GitHub, auth));
        result["permission_scope"] = json!(accounts::scope(Provider::GitHub, account.is_none()));
        if !v.repository.trim().is_empty() {
            let access = self
                .repository_access(directory, account, v.repository.trim())
                .await?;
            result["repository"] = self.repo_capabilities(&access, v.repository.trim()).await?;
        }
        Ok(result)
    }

    pub(super) async fn account_repositories<D: AccountDirectory>(
        &self,
        directory: &D,
        v: accounts::Selected,
    ) -> Result<Value, HandError> {
        let account = selected_account(directory, &v.account_id).await?;
        let Some(account) = account else {
            let public = self.public_transport(directory).await?;
            return Ok(json!({"auth_type":"public","count":0,"repositories":[],
                "note":"Public selector addresses repositories explicitly by owner/name.",
                "app_identity":public.identity()}));
        };
        let (mut repos, identity) = self.repository_list_for_account(&account).await?;
        repos.sort_by_key(|item| string(&item["full_name"]).to_lowercase());
        let mut result = json!({"auth_type":account.auth_type,
            "count":repos.len(),"repositories":repos,"app_identity":identity});
        if account.auth_type == "github_app" {
            result["app_id"] = json!(account.external_id);
        }
        Ok(result)
    }

    fn rate_account_identity(account: Option<&ResolvedAccount>) -> (&str, &str) {
        match account {
            Some(account) => (&account.id, &account.auth_type),
            None => ("public", "public"),
        }
    }

    fn rate_report(
        &self,
        account: Option<&ResolvedAccount>,
        repository: &str,
        transport: RateTransport,
        provider: Value,
    ) -> Value {
        let (id, auth) = Self::rate_account_identity(account);
        json!({"account_id":id,"auth_type":auth,"access_mode":transport.mode,
            "repository":repository,"public_reader_account":transport.reader,
            "provider":provider,"observed":self.rates.entries(id,&transport.revision)})
    }

    pub(super) async fn account_rate_limits<D: AccountDirectory>(
        &self,
        directory: &D,
        v: accounts::Capabilities,
    ) -> Result<Value, HandError> {
        let repository = v.repository.trim();
        let account = selected_account(directory, &v.account_id).await?;
        let transport = self
            .rate_transport(directory, account.as_ref(), repository)
            .await?;
        let provider = transport
            .http
            .json(Method::GET, &["rate_limit"], &[], None)
            .await?;
        Ok(self.rate_report(account.as_ref(), repository, transport, provider))
    }
}
