use super::GitHub;
use briareus_git::{
    domain::Provider,
    local_git::{
        Authority, Checkout, CheckoutAccess, LocalGit, LocalOperation, Push, PushResult,
        basic_header, clone_url, credential_url,
    },
    mutation::require_branch,
    policy::CommitIdentity,
    read::selected_account,
};
use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};
use reqwest::Method;
use serde_json::{Value, json};

struct LocalContext<'a> {
    provider: &'a GitHub,
    local: LocalGit<'a>,
    account: Option<ResolvedAccount>,
    identity: &'a CommitIdentity,
    repository: &'a str,
    owner: &'a str,
    repo: &'a str,
    url: &'a str,
}

impl LocalContext<'_> {
    fn authorized_account(&self) -> Result<&ResolvedAccount, HandError> {
        let account = self.account.as_ref().ok_or(HandError::Forbidden)?;
        self.identity.require_account(&account.id)?;
        Ok(account)
    }

    async fn checkout_token<D: AccountDirectory>(
        &self,
        directory: &D,
    ) -> Result<String, HandError> {
        if let Some(account) = &self.account {
            return match self
                .provider
                .repository_token(account, self.owner, self.repo, false)
                .await
            {
                Err(HandError::UpstreamStatus(404)) if account.auth_type == "github_app" => {
                    Ok(String::new())
                }
                result => result,
            };
        }
        self.public_checkout_token(directory).await
    }

    fn checkout_access<'a>(&'a self, header: &'a str) -> CheckoutAccess<'a> {
        CheckoutAccess {
            url: self.url,
            auth_scope: "https://github.com/",
            header,
            fallback_without_auth: false,
        }
    }

    async fn checkout<D: AccountDirectory>(
        &self,
        directory: &D,
        v: Checkout,
    ) -> Result<Value, HandError> {
        let token = self.checkout_token(directory).await?;
        let header = if token.is_empty() {
            String::new()
        } else {
            basic_header("x-access-token", &token)
        };
        let mut result = self
            .local
            .checkout(&v, self.checkout_access(&header))
            .await?;
        result["repository"] = json!(self.repository);
        Ok(result)
    }

    async fn authorization_identity(
        &self,
        account: &ResolvedAccount,
        token: &str,
    ) -> Result<(String, String), HandError> {
        let mode = if account.auth_type == "github_app" {
            "installation"
        } else {
            "user_token"
        };
        let http = self.provider.scoped_client(account, mode, token)?;
        let signature = self.provider.git_signature(account, &http).await?;
        let (name, email) = self.identity.configured().unwrap_or_else(|| {
            (
                signature["name"].as_str().unwrap_or_default(),
                signature["email"].as_str().unwrap_or_default(),
            )
        });
        Ok((name.into(), email.into()))
    }

    fn authority<'a>(
        &'a self,
        account: &'a ResolvedAccount,
        name: &'a str,
        email: &'a str,
        credential: &'a str,
    ) -> Authority<'a> {
        Authority {
            repository: self.repository,
            account_id: &account.id,
            url: self.url,
            accepted: vec![
                self.url.into(),
                format!("ssh://git@github.com/{}", self.repository),
                format!("git@github.com:{}", self.repository),
            ],
            name,
            email,
            credential,
        }
    }

    async fn public_checkout_token<D: AccountDirectory>(
        &self,
        directory: &D,
    ) -> Result<String, HandError> {
        let public = self.provider.public_transport(directory).await?;
        let metadata = public
            .http
            .json(Method::GET, &["repos", self.owner, self.repo], &[], None)
            .await?;
        if metadata["private"].as_bool() != Some(false) {
            return Err(HandError::Forbidden);
        }
        Ok(public.token)
    }

    async fn authorize(&self, destination: &str, remote: &str) -> Result<Value, HandError> {
        let account = self.authorized_account()?;
        let token = self
            .provider
            .repository_token(account, self.owner, self.repo, true)
            .await?;
        let (name, email) = self.authorization_identity(account, &token).await?;
        let credential = credential_url(self.url, "x-access-token", &token)?;
        let authority = self.authority(account, &name, &email, &credential);
        let mut result = self.local.authorize(destination, remote, authority).await?;
        result["git_identity"]["source"] = json!(if self.identity.configured().is_some() {
            "account_settings"
        } else {
            "provider_account"
        });
        Ok(result)
    }

    async fn push(&self, v: Push) -> Result<Value, HandError> {
        let account = self.authorized_account()?;
        if !v.branch.trim().is_empty() {
            require_branch(&v.branch, &self.provider.protected_branches)?;
        }
        // Refresh the selected account's Git identity and credentials before every push.
        // A checkout may have been authorized by a different or expired account.
        self.authorize(&v.destination, &v.remote).await?;
        match self
            .local
            .push(&v, self.push_selection(account, false))
            .await?
        {
            PushResult::Done(result) => Ok(result),
            PushResult::RefreshRequired => self.refresh_push(&v, account).await,
        }
    }

    fn push_selection<'a>(
        &'a self,
        account: &'a ResolvedAccount,
        refreshed: bool,
    ) -> briareus_git::local_git::PushSelection<'a> {
        briareus_git::local_git::PushSelection {
            account_id: &account.id,
            repository: self.repository,
            expected_url: self.url,
            refreshed,
        }
    }

    async fn refresh_push(&self, v: &Push, account: &ResolvedAccount) -> Result<Value, HandError> {
        self.authorize(&v.destination, &v.remote).await?;
        match self
            .local
            .push(v, self.push_selection(account, true))
            .await?
        {
            PushResult::Done(result) => Ok(result),
            PushResult::RefreshRequired => Err(HandError::Forbidden),
        }
    }
}
impl GitHub {
    async fn app_repository_token(
        &self,
        account: &ResolvedAccount,
        owner: &str,
        repo: &str,
        refresh: bool,
    ) -> Result<String, HandError> {
        let jwt = self.jwt_client(account)?;
        let id = super::repository_installation(&jwt, owner, repo).await?;
        Ok(self
            .installation_token(account, &jwt, id, refresh)
            .await?
            .token)
    }

    async fn repository_token(
        &self,
        account: &ResolvedAccount,
        owner: &str,
        repo: &str,
        force_refresh: bool,
    ) -> Result<String, HandError> {
        match account.auth_type.as_str() {
            "github_token" => Ok(account.credential.trim().to_owned()),
            "github_app" => {
                self.app_repository_token(account, owner, repo, force_refresh)
                    .await
            }
            _ => Err(HandError::Forbidden),
        }
    }

    fn local_context<'a>(
        &'a self,
        account: Option<ResolvedAccount>,
        identity: &'a CommitIdentity,
        path: (&'a str, &'a str, &'a str),
        url: &'a str,
    ) -> Result<LocalContext<'a>, HandError> {
        let local = LocalGit::new(
            &self.workspace_root,
            Provider::GitHub,
            &self.protected_branches,
        )?
        .with_server_push(self.server_push.as_ref());
        Ok(LocalContext {
            provider: self,
            local,
            account,
            identity,
            repository: path.0,
            owner: path.1,
            repo: path.2,
            url,
        })
    }

    pub(super) async fn local_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        op: LocalOperation,
        identity: &CommitIdentity,
    ) -> Result<Value, HandError> {
        let repository = op.repository().trim().to_owned();
        let (owner, repo) = super::accounts::required_repo(&repository)?;
        let url = clone_url("https://github.com", &repository)?;
        let account = selected_account(directory, op.account_id()).await?;
        let context = self.local_context(account, identity, (&repository, owner, repo), &url)?;
        match op {
            LocalOperation::Checkout(v) => context.checkout(directory, v).await,
            LocalOperation::Authorize(v) => context.authorize(&v.destination, &v.remote).await,
            LocalOperation::Push(v) => context.push(v).await,
        }
    }
}
