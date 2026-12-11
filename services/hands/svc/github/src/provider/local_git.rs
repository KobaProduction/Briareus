use super::GitHub;
use briareus_git::{
    domain::Provider,
    local_git::{
        Authority, CheckoutAccess, LocalGit, LocalOperation, PushResult, basic_header, clone_url,
        credential_url,
    },
    mutation::require_branch,
    policy::CommitIdentity,
    read::selected_account,
};
use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};
use reqwest::Method;
use serde_json::{Value, json};

impl GitHub {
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
                let jwt = self.jwt_client(account)?;
                let data = jwt
                    .json(
                        Method::GET,
                        &["repos", owner, repo, "installation"],
                        &[],
                        None,
                    )
                    .await?;
                Ok(self
                    .installation_token(
                        account,
                        &jwt,
                        data["id"].as_u64().ok_or(HandError::InvalidResponse)?,
                        force_refresh,
                    )
                    .await?
                    .token)
            }
            _ => Err(HandError::Forbidden),
        }
    }
    async fn authorize_checkout(
        &self,
        local: &LocalGit<'_>,
        account: &ResolvedAccount,
        repository: &str,
        checkout: (&str, &str),
        url: &str,
        identity: &CommitIdentity,
    ) -> Result<Value, HandError> {
        let (destination, remote) = checkout;
        let (owner, repo) = repository
            .split_once('/')
            .ok_or(HandError::InvalidResponse)?;
        let token = self.repository_token(account, owner, repo, true).await?;
        let http = self.scoped_client(
            account,
            if account.auth_type == "github_app" {
                "installation"
            } else {
                "user_token"
            },
            &token,
        )?;
        // Provider authentication and bot/user resolution are still mandatory.
        let signature = self.git_signature(account, &http).await?;
        let (name, email) = identity.configured().unwrap_or_else(|| {
            (
                signature["name"].as_str().unwrap_or_default(),
                signature["email"].as_str().unwrap_or_default(),
            )
        });
        let credential = credential_url(url, "x-access-token", &token)?;
        let mut result = local
            .authorize(
                destination,
                remote,
                Authority {
                    repository,
                    account_id: &account.id,
                    url,
                    accepted: vec![
                        url.into(),
                        format!("ssh://git@github.com/{repository}"),
                        format!("git@github.com:{repository}"),
                    ],
                    name,
                    email,
                    credential: &credential,
                },
            )
            .await?;
        result["git_identity"]["source"] = json!(if identity.configured().is_some() {
            "account_settings"
        } else {
            "provider_account"
        });
        Ok(result)
    }
    async fn push_selected(
        &self,
        local: &LocalGit<'_>,
        account: &ResolvedAccount,
        repository: &str,
        url: &str,
        v: &briareus_git::local_git::Push,
        identity: &CommitIdentity,
    ) -> Result<Value, HandError> {
        if !v.branch.trim().is_empty() {
            require_branch(&v.branch, &self.protected_branches)?;
        }
        // Each push uses current provider credentials, never the previous
        // locally authorized account or its potentially expired token.
        self.authorize_checkout(
            local,
            account,
            repository,
            (&v.destination, &v.remote),
            url,
            identity,
        )
        .await?;
        match local.push(v, &account.id, repository, url, false).await? {
            PushResult::Done(result) => Ok(result),
            PushResult::RefreshRequired => {
                self.authorize_checkout(
                    local,
                    account,
                    repository,
                    (&v.destination, &v.remote),
                    url,
                    identity,
                )
                .await?;
                match local.push(v, &account.id, repository, url, true).await? {
                    PushResult::Done(result) => Ok(result),
                    PushResult::RefreshRequired => Err(HandError::Forbidden),
                }
            }
        }
    }

    pub(super) async fn local_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        op: LocalOperation,
        identity: &CommitIdentity,
    ) -> Result<Value, HandError> {
        let repository = op.repository().trim().to_owned();
        let (owner, repo) = repository
            .split_once('/')
            .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'))
            .ok_or_else(|| HandError::Invalid("repository must be owner/name".into()))?;
        let url = clone_url("https://github.com", &repository)?;
        let account = selected_account(directory, op.account_id()).await?;
        let local = LocalGit::new(
            &self.workspace_root,
            Provider::GitHub,
            &self.protected_branches,
        )?
        .with_server_push(self.server_push.as_ref());
        match op {
            LocalOperation::Checkout(v) => {
                let token = match &account {
                    Some(a) => match self.repository_token(a, owner, repo, false).await {
                        Err(HandError::UpstreamStatus(404)) if a.auth_type == "github_app" => {
                            String::new()
                        }
                        r => r?,
                    },
                    None => {
                        let public = self.public_transport(directory).await?;
                        let metadata = public
                            .http
                            .json(Method::GET, &["repos", owner, repo], &[], None)
                            .await?;
                        if metadata["private"].as_bool() != Some(false) {
                            return Err(HandError::Forbidden);
                        }
                        public.token
                    }
                };
                let header = if token.is_empty() {
                    String::new()
                } else {
                    basic_header("x-access-token", &token)
                };
                let mut r = local
                    .checkout(
                        &v,
                        CheckoutAccess {
                            url: &url,
                            auth_scope: "https://github.com/",
                            header: &header,
                            fallback_without_auth: false,
                        },
                    )
                    .await?;
                r["repository"] = json!(repository);
                Ok(r)
            }
            LocalOperation::Authorize(v) => {
                let account = account.ok_or(HandError::Forbidden)?;
                identity.require_account(&account.id)?;
                self.authorize_checkout(
                    &local,
                    &account,
                    &repository,
                    (&v.destination, &v.remote),
                    &url,
                    identity,
                )
                .await
            }
            LocalOperation::Push(v) => {
                let account = account.ok_or(HandError::Forbidden)?;
                identity.require_account(&account.id)?;
                self.push_selected(&local, &account, &repository, &url, &v, identity)
                    .await
            }
        }
    }
}
