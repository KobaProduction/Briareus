use super::GitLab;
use briareus_git::{
    domain::Provider,
    local_git::{
        Authority, Checkout, CheckoutAccess, LocalGit, LocalOperation, Push, PushResult,
        basic_header, clone_url, credential_url, valid_identity,
    },
    policy::CommitIdentity,
    read::selected_account,
};
use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};
use reqwest::Method;
use serde_json::{Value, json};
use std::path::Path;

// Respect the authenticated user's commit email, including a provider-issued
// private address. GitLab Self-Managed may use a custom noreply hostname.
// Never guess an address or silently fall back from an invalid explicit choice.
fn git_signature(user: &Value) -> Result<(&str, &str), HandError> {
    let username = user["username"].as_str().unwrap_or_default().trim();
    if username.is_empty() {
        return Err(HandError::InvalidResponse);
    }
    let name = user["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(username);
    let email = ["commit_email", "email", "public_email"]
        .iter()
        .find_map(|k| user[*k].as_str().map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or_default();
    if !valid_identity(name, email) {
        return Err(HandError::Invalid("GitLab did not return a usable commit email for the selected account; configure its commit email in GitLab".into()));
    }
    Ok((name, email))
}

struct LocalContext<'a> {
    provider: &'a GitLab,
    local: LocalGit<'a>,
    account: Option<ResolvedAccount>,
    identity: &'a CommitIdentity,
    project: String,
    base: String,
    url: String,
}

impl<'a> LocalContext<'a> {
    fn new(
        provider: &'a GitLab,
        account: Option<ResolvedAccount>,
        identity: &'a CommitIdentity,
        project: String,
    ) -> Result<Self, HandError> {
        let base = account
            .as_ref()
            .map(|account| account.base_url.as_str())
            .unwrap_or("https://gitlab.com")
            .trim_end_matches('/')
            .to_owned();
        let url = clone_url(&base, &project)?;
        let local = local_checkout(provider)?;
        Ok(Self {
            provider,
            local,
            account,
            identity,
            project,
            base,
            url,
        })
    }

    fn authenticated(&self) -> Result<&ResolvedAccount, HandError> {
        let account = self.account.as_ref().ok_or(HandError::Forbidden)?;
        self.identity.require_account(&account.id)?;
        Ok(account)
    }

    fn checkout_header(&self) -> Result<String, HandError> {
        self.account
            .as_ref()
            .map(scoped_checkout_header)
            .transpose()
            .map(|header| header.unwrap_or_default())
    }

    fn job_token(&self) -> bool {
        self.account
            .as_ref()
            .is_some_and(|a| a.auth_type == "job_token")
    }

    async fn checkout(&self, v: Checkout) -> Result<Value, HandError> {
        let header = self.checkout_header()?;
        let scope = format!("{}/", self.base);
        let mut result = self
            .local
            .checkout(
                &v,
                CheckoutAccess {
                    url: &self.url,
                    auth_scope: &scope,
                    header: &header,
                    fallback_without_auth: !self.job_token(),
                },
            )
            .await?;
        self.annotate_checkout(&mut result, &v);
        Ok(result)
    }

    async fn signed_identity(
        &self,
        account: &ResolvedAccount,
    ) -> Result<(String, String), HandError> {
        let http = self.provider.client(account)?;
        let user = http.json(Method::GET, &["user"], &[], None).await?;
        // Never substitute configured identity for a failed or empty authenticated /user response.
        if user["username"]
            .as_str()
            .is_none_or(|name| name.trim().is_empty())
        {
            return Err(HandError::InvalidResponse);
        }
        let (name, email) = match self.identity.configured() {
            Some(pair) => pair,
            None => git_signature(&user)?,
        };
        Ok((name.into(), email.into()))
    }

    async fn authorize(&self, destination: &str, remote: &str) -> Result<Value, HandError> {
        let account = self.authenticated()?;
        let (name, email) = self.signed_identity(account).await?;
        let credential = credential_url(&self.url, "oauth2", account.credential.trim())?;
        let authority = self.git_authority(account, &name, &email, &credential);
        let mut result = self.local.authorize(destination, remote, authority).await?;
        result["git_identity"]["source"] = json!(if self.identity.configured().is_some() {
            "account_settings"
        } else {
            "provider_account"
        });
        Ok(result)
    }

    async fn push(&self, v: Push) -> Result<Value, HandError> {
        let account = self.authenticated()?;
        // Refresh the currently selected GitLab account's credentials and verified
        // commit identity before every push, never reusing an old checkout account.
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

    fn push_selection<'v>(
        &'v self,
        account: &'v ResolvedAccount,
        refreshed: bool,
    ) -> briareus_git::local_git::PushSelection<'v> {
        briareus_git::local_git::PushSelection {
            account_id: &account.id,
            repository: &self.project,
            expected_url: &self.url,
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

fn scoped_checkout_header(account: &ResolvedAccount) -> Result<String, HandError> {
    let token = account.credential.trim();
    match account.auth_type.as_str() {
        "private_token" => Ok(basic_header("oauth2", token)),
        "bearer" => Ok(format!("Authorization: Bearer {token}")),
        "job_token" => Ok(basic_header("gitlab-ci-token", token)),
        _ => Err(HandError::Forbidden),
    }
}

fn local_checkout(provider: &GitLab) -> Result<LocalGit<'_>, HandError> {
    let root = provider
        .workspace_root
        .as_deref()
        .unwrap_or(Path::new("/workspace"));
    Ok(
        LocalGit::new(root, Provider::GitLab, &provider.protected_branches)?
            .with_server_push(provider.server_push.as_ref()),
    )
}

impl LocalContext<'_> {
    fn annotate_checkout(&self, result: &mut Value, v: &Checkout) {
        let job = self.job_token();
        if job {
            result["access_mode"] = json!("ci_job_token");
        }
        if job && v.mode.trim().eq_ignore_ascii_case("git") {
            result["local_git_hint"] = json!(
                "CI job token checkout is read-only in Briareus; select an authorized persistent account before local author/committer authorization or push."
            );
        }
        result["project"] = json!(self.project);
        result["profile_id"] = json!(
            self.account
                .as_ref()
                .map(|account| account.id.as_str())
                .unwrap_or("public")
        );
    }

    fn git_authority<'a>(
        &'a self,
        account: &'a ResolvedAccount,
        name: &'a str,
        email: &'a str,
        credential: &'a str,
    ) -> Authority<'a> {
        Authority {
            repository: &self.project,
            account_id: &account.id,
            url: &self.url,
            accepted: vec![self.url.clone()],
            name,
            email,
            credential,
        }
    }
}
impl GitLab {
    pub(super) async fn local_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        op: LocalOperation,
        identity: &CommitIdentity,
    ) -> Result<Value, HandError> {
        let project = op.repository().trim().trim_matches('/').to_owned();
        if project.is_empty() {
            return Err(HandError::Invalid("project is required".into()));
        }
        let account = selected_account(directory, op.account_id()).await?;
        super::require_job_operation(account.as_ref(), matches!(&op, LocalOperation::Checkout(_)))?;
        let context = LocalContext::new(self, account, identity, project)?;
        match op {
            LocalOperation::Checkout(v) => context.checkout(v).await,
            LocalOperation::Authorize(v) => context.authorize(&v.destination, &v.remote).await,
            LocalOperation::Push(v) => context.push(v).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gitlab_identity_uses_provider_commit_email_and_never_guesses() {
        let user = json!({"username":"fixture","name":"Fixture User","commit_email":"42-fixture@private.example.test","email":"primary@example.test","public_email":"public@example.test"});
        assert_eq!(
            git_signature(&user).unwrap(),
            ("Fixture User", "42-fixture@private.example.test")
        );
        let user = json!({"username":"fixture","name":" ","email":"primary@example.test"});
        assert_eq!(
            git_signature(&user).unwrap(),
            ("fixture", "primary@example.test")
        );
        assert!(git_signature(&json!({"username":"fixture","name":"Fixture"})).is_err());
        assert!(git_signature(&json!({"username":"fixture","commit_email":"_private","email":"primary@example.test"})).is_err());
        assert!(git_signature(&json!({"name":"Fixture","email":"primary@example.test"})).is_err());
    }
}
