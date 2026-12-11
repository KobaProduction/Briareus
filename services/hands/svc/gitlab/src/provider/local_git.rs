use super::GitLab;
use briareus_git::{
    domain::Provider,
    local_git::{
        Authority, CheckoutAccess, LocalGit, LocalOperation, PushResult, basic_header, clone_url,
        credential_url, valid_identity,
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

impl GitLab {
    async fn authorize_checkout(
        &self,
        local: &LocalGit<'_>,
        account: &ResolvedAccount,
        project: &str,
        checkout: (&str, &str),
        url: &str,
        identity: &CommitIdentity,
    ) -> Result<Value, HandError> {
        let (destination, remote) = checkout;
        let http = self.client(account)?;
        let user = http.json(Method::GET, &["user"], &[], None).await?;
        // The configured pair can supply a missing provider email, but never
        // substitute for a successful authenticated /user response.
        if user["username"]
            .as_str()
            .is_none_or(|name| name.trim().is_empty())
        {
            return Err(HandError::InvalidResponse);
        }
        let (name, email) = match identity.configured() {
            Some(pair) => pair,
            None => git_signature(&user)?,
        };
        let credential = credential_url(url, "oauth2", account.credential.trim())?;
        let mut result = local
            .authorize(
                destination,
                remote,
                Authority {
                    repository: project,
                    account_id: &account.id,
                    url,
                    accepted: vec![url.into()],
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
        project: &str,
        url: &str,
        v: &briareus_git::local_git::Push,
        identity: &CommitIdentity,
    ) -> Result<Value, HandError> {
        // Selected account resolution and credential refresh happen before
        // a push; no stale account ID in common Git state can block it.
        self.authorize_checkout(
            local,
            account,
            project,
            (&v.destination, &v.remote),
            url,
            identity,
        )
        .await?;
        match local.push(v, &account.id, project, url, false).await? {
            PushResult::Done(result) => Ok(result),
            PushResult::RefreshRequired => {
                self.authorize_checkout(
                    local,
                    account,
                    project,
                    (&v.destination, &v.remote),
                    url,
                    identity,
                )
                .await?;
                match local.push(v, &account.id, project, url, true).await? {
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
        let project = op.repository().trim().trim_matches('/').to_owned();
        if project.is_empty() {
            return Err(HandError::Invalid("project is required".into()));
        }
        let account = selected_account(directory, op.account_id()).await?;
        super::require_job_operation(account.as_ref(), matches!(&op, LocalOperation::Checkout(_)))?;
        let base = account
            .as_ref()
            .map(|a| a.base_url.as_str())
            .unwrap_or("https://gitlab.com")
            .trim_end_matches('/');
        let url = clone_url(base, &project)?;
        let root = self
            .workspace_root
            .as_deref()
            .unwrap_or(Path::new("/workspace"));
        let local = LocalGit::new(root, Provider::GitLab, &self.protected_branches)?
            .with_server_push(self.server_push.as_ref());
        match op {
            LocalOperation::Checkout(v) => {
                let header = match &account {
                    None => String::new(),
                    Some(a) => match a.auth_type.as_str() {
                        "private_token" => basic_header("oauth2", a.credential.trim()),
                        "bearer" => format!("Authorization: Bearer {}", a.credential.trim()),
                        "job_token" => basic_header("gitlab-ci-token", a.credential.trim()),
                        _ => return Err(HandError::Forbidden),
                    },
                };
                let job_token = account.as_ref().is_some_and(|a| a.auth_type == "job_token");
                let mut r = local
                    .checkout(
                        &v,
                        CheckoutAccess {
                            url: &url,
                            auth_scope: &format!("{base}/"),
                            header: &header,
                            fallback_without_auth: !job_token,
                        },
                    )
                    .await?;
                if job_token {
                    r["access_mode"] = json!("ci_job_token");
                }
                if job_token && v.mode.trim().eq_ignore_ascii_case("git") {
                    r["local_git_hint"] = json!(
                        "CI job token checkout is read-only in Briareus; select an authorized persistent account before local author/committer authorization or push."
                    );
                }
                r["project"] = json!(project);
                r["profile_id"] =
                    json!(account.as_ref().map(|a| a.id.as_str()).unwrap_or("public"));
                Ok(r)
            }
            LocalOperation::Authorize(v) => {
                let account = account.ok_or(HandError::Forbidden)?;
                identity.require_account(&account.id)?;
                self.authorize_checkout(
                    &local,
                    &account,
                    &project,
                    (&v.destination, &v.remote),
                    &url,
                    identity,
                )
                .await
            }
            LocalOperation::Push(v) => {
                let account = account.ok_or(HandError::Forbidden)?;
                identity.require_account(&account.id)?;
                self.push_selected(&local, &account, &project, &url, &v, identity)
                    .await
            }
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
