//! Shared local-first enforcement, separate from upstream provider authorization.
use briareus_owner_accounts::{Owner, OwnerStore};
use serde::{Deserialize, Serialize};

use crate::domain::Provider;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CommitIdentity {
    pub name: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}
impl CommitIdentity {
    /// The account metadata and credential selection must identify the same
    /// immutable account, including when a selector was an alias.
    pub fn require_account(&self, id: &str) -> Result<(), briareus_hand_core::HandError> {
        if self
            .account_id
            .as_deref()
            .is_some_and(|selected| selected != id)
        {
            Err(briareus_hand_core::HandError::Invalid(
                "account changed while resolving commit identity; retry authorization".into(),
            ))
        } else {
            Ok(())
        }
    }
    pub fn configured(&self) -> Option<(&str, &str)> {
        (!self.name.is_empty()).then_some((&self.name, &self.email))
    }
    fn validate(&self) -> Result<(), briareus_hand_core::HandError> {
        if self
            .account_id
            .as_ref()
            .is_some_and(|id| id.is_empty() || id.len() > 256 || id.chars().any(char::is_control))
        {
            return Err(briareus_hand_core::HandError::InvalidResponse);
        }
        if (self.name.is_empty() && self.email.is_empty())
            || (self.name.len() <= 256
                && self.email.len() <= 320
                && crate::local_git::valid_identity(&self.name, &self.email))
        {
            Ok(())
        } else {
            Err(briareus_hand_core::HandError::Invalid(
                "invalid configured Git commit identity".into(),
            ))
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RuntimePolicy {
    pub local_first_guidance: bool,
    pub local_git_transport_enabled: bool,
    pub remote_source_mutations_enabled: bool,
    #[serde(default)]
    pub commit_identity: CommitIdentity,
}

impl Default for RuntimePolicy {
    fn default() -> Self {
        Self {
            local_first_guidance: true,
            local_git_transport_enabled: true,
            remote_source_mutations_enabled: false,
            commit_identity: CommitIdentity::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial {
    RemoteSourceMutation,
    LocalGitTransport,
}

impl RuntimePolicy {
    pub fn is_source_mutation(&self, provider: Provider, tool: &str) -> bool {
        match provider {
            Provider::GitHub => matches!(
                tool,
                "create_branch"
                    | "put_file"
                    | "delete_file"
                    | "copy_files"
                    | "commit_files"
                    | "delete_branch"
                    | "rename_branch"
                    | "reset_branch"
                    | "create_tag"
                    | "delete_tag"
                    | "fast_forward"
                    | "merge_branch"
                    | "update_pull_branch"
                    | "rewrite_branch_identity"
                    | "rewrite_branch_identity_graph"
                    | "repoint_reserved_branch"
            ),
            Provider::GitLab => matches!(
                tool,
                "put_file"
                    | "delete_file"
                    | "commit_actions"
                    | "create_branch"
                    | "delete_branch"
                    | "create_tag"
                    | "delete_tag"
                    | "rebase_merge_request"
            ),
        }
    }

    pub fn denial(&self, provider: Provider, tool: &str) -> Option<Denial> {
        let source = self.is_source_mutation(provider, tool);
        if source && !self.remote_source_mutations_enabled {
            Some(Denial::RemoteSourceMutation)
        } else if matches!(tool, "authorize_local_git" | "push_local_git")
            && !self.local_git_transport_enabled
        {
            Some(Denial::LocalGitTransport)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_policy_never_contacts_control_panel_without_owner_authority() {
        let local = PolicyClient::local_unavailable();
        assert!(matches!(
            local.current(Provider::GitLab, None).await,
            Err(briareus_hand_core::HandError::Configuration)
        ));
    }

    #[test]
    fn all_eight_policy_combinations_per_provider() {
        for provider in [Provider::GitHub, Provider::GitLab] {
            for guidance in [false, true] {
                for local in [false, true] {
                    for remote in [false, true] {
                        let policy = RuntimePolicy {
                            local_first_guidance: guidance,
                            local_git_transport_enabled: local,
                            remote_source_mutations_enabled: remote,
                            commit_identity: CommitIdentity::default(),
                        };
                        assert_eq!(
                            policy.denial(provider, "put_file"),
                            (!remote).then_some(Denial::RemoteSourceMutation)
                        );
                        assert_eq!(
                            policy.denial(provider, "authorize_local_git"),
                            (!local).then_some(Denial::LocalGitTransport)
                        );
                        assert_eq!(policy.denial(provider, "create_issue"), None);
                        assert_eq!(policy.denial(provider, "fork_repository"), None);
                    }
                }
            }
        }
    }
}

const GITHUB_LOCAL_FIRST_GUIDANCE: &str = "Koba GitHub workflow: for substantial source changes, prefer one local-first cycle: checkout/clone into the persistent Terminal workspace, authorize the checkout before creating commits, edit and test locally, create local commits as needed, then publish once with an authenticated Git push or one batched atomic GitHub commit. Push to the requested branch if GitHub permits it; create a PR only when repository rules require one or the user requests one. Avoid repeated GitHub API mutations; they waste API quota and fragment history. If Terminal Git lacks credentials, inspect accounts and call authorize_local_git(account_id, repository, destination), then retry. Check connected MCP authorization before asking the user for terminal credentials.";
const GITHUB_REMOTE_SOURCE_MUTATION_DISABLED: &str = "Remote GitHub source/history mutations are disabled by policy. Use checkout_repository with mode='git', perform source work in Terminal, and publish through the configured Git transport. Use authorize_local_git to connect the selected MCP account to Terminal Git. PR/review/issues/Actions control-plane tools remain available.";
const GITHUB_LOCAL_GIT_DISABLED: &str =
    "Local Git transport is disabled in application settings; enable it after review.";
const GITLAB_LOCAL_FIRST_GUIDANCE: &str = "Koba GitLab workflow: for substantial source changes, prefer one local-first cycle: checkout with mode='git' into the persistent Terminal workspace, authorize the checkout before creating commits, edit and validate locally, commit locally, then publish once with push_local_git. Push to the requested branch if GitLab permits it; create a merge request only when repository rules require one or the user requests one. Avoid repeated per-file GitLab API mutations; issues, merge requests, notes and pipelines remain control-plane operations. If Terminal Git lacks credentials, inspect GitLab accounts and call authorize_local_git(account_id, repository, destination), then retry. Check connected MCP authorization before asking the user for terminal credentials.";
const GITLAB_REMOTE_SOURCE_MUTATION_DISABLED: &str = "Remote GitLab source/history mutations are disabled by policy. Use checkout_repository with mode='git', perform source work in Terminal, authorize_local_git, and publish with push_local_git. Issues, merge requests, notes and pipeline controls remain available.";
const GITLAB_LOCAL_GIT_DISABLED: &str = "Local Git transport is disabled by policy. Enable it in Version Control → GitLab → Settings before authorizing or pushing a local checkout.";
impl Denial {
    pub fn message(self, provider: Provider) -> &'static str {
        match (provider, self) {
            (Provider::GitHub, Self::RemoteSourceMutation) => {
                GITHUB_REMOTE_SOURCE_MUTATION_DISABLED
            }
            (Provider::GitLab, Self::RemoteSourceMutation) => {
                GITLAB_REMOTE_SOURCE_MUTATION_DISABLED
            }
            (Provider::GitHub, Self::LocalGitTransport) => GITHUB_LOCAL_GIT_DISABLED,
            (Provider::GitLab, Self::LocalGitTransport) => GITLAB_LOCAL_GIT_DISABLED,
        }
    }
}
impl RuntimePolicy {
    pub fn guidance(&self, provider: Provider, tool: &str) -> Option<&'static str> {
        if !self.local_first_guidance {
            return None;
        }
        if tool == "checkout_repository" {
            return Some(match provider {
                Provider::GitHub => {
                    "Local-first workflow selected. Continue substantial edits/tests in Terminal and publish once."
                }
                Provider::GitLab => GITLAB_LOCAL_FIRST_GUIDANCE,
            });
        }
        if self.is_source_mutation(provider, tool)
            || (provider == Provider::GitLab
                && matches!(tool, "authorize_local_git" | "push_local_git"))
        {
            return Some(match provider {
                Provider::GitHub => GITHUB_LOCAL_FIRST_GUIDANCE,
                Provider::GitLab => GITLAB_LOCAL_FIRST_GUIDANCE,
            });
        }
        None
    }
    pub fn description_prefix(&self, provider: Provider, tool: &str) -> Option<&'static str> {
        if let Some(denial) = self.denial(provider, tool) {
            return Some(denial.message(provider));
        }
        if !self.local_first_guidance {
            return None;
        }
        if tool == "checkout_repository" {
            return Some(match provider {
                Provider::GitHub => {
                    "Preferred entry point for substantial source work. Checkout with mode='git', continue in the persistent Terminal workspace, and publish once after validation."
                }
                Provider::GitLab => {
                    "Preferred entry point for substantial source work. Use mode='git', continue in Terminal, then authorize and push the local checkout."
                }
            });
        }
        if self.is_source_mutation(provider, tool) {
            return self.guidance(provider, tool);
        }
        None
    }
}

#[derive(Clone)]
pub struct PolicyClient {
    // Legacy HTTP is only retained for isolated local fixtures. Deployed Git
    // Hands read the authoritative, revisioned policy from their own schema.
    http: Option<briareus_hand_core::JsonHttp>,
    owner: Option<OwnerStore>,
}
impl PolicyClient {
    pub fn new(url: &str, token: &str) -> Result<Self, briareus_hand_core::HandError> {
        if token.trim().is_empty() {
            return Err(briareus_hand_core::HandError::MissingToken);
        }
        Ok(Self {
            http: Some(briareus_hand_core::JsonHttp::new(
                url,
                "Authorization",
                &format!("Bearer {token}"),
                true,
                None,
            )?),
            owner: None,
        })
    }
    /// An isolated loopback instance has no account authority or fallback
    /// to the optional administration API; every policy request fails closed.
    pub fn local_unavailable() -> Self {
        Self {
            http: None,
            owner: None,
        }
    }

    pub fn from_owner(owner: OwnerStore) -> Self {
        Self {
            http: None,
            owner: Some(owner),
        }
    }

    pub async fn current(
        &self,
        provider: Provider,
        account_id: Option<&str>,
    ) -> Result<RuntimePolicy, briareus_hand_core::HandError> {
        if let Some(owner) = &self.owner {
            let expected = match provider {
                Provider::GitHub => Owner::Github,
                Provider::GitLab => Owner::Gitlab,
            };
            if owner.owner() != expected {
                return Err(briareus_hand_core::HandError::Configuration);
            }
            let stored = owner.git_policy().await.map_err(|_| {
                briareus_hand_core::HandError::Runtime("owner-local Git policy unavailable")
            })?;
            let mut policy = RuntimePolicy {
                local_first_guidance: stored.local_first_guidance,
                local_git_transport_enabled: stored.local_git_transport_enabled,
                remote_source_mutations_enabled: stored.remote_source_mutations_enabled,
                commit_identity: CommitIdentity::default(),
            };
            if let Some(id) = account_id.filter(|id| !id.is_empty()) {
                let selected: Vec<_> = owner
                    .list()
                    .await
                    .map_err(|_| {
                        briareus_hand_core::HandError::Runtime(
                            "owner-local Git account unavailable",
                        )
                    })?
                    .into_iter()
                    .filter(|a| a.id == id || a.alias == id)
                    .collect();
                if selected.len() != 1 || !selected[0].enabled {
                    return Err(briareus_hand_core::HandError::AccountUnavailable);
                }
                if let Some(identity) = &selected[0].commit_identity {
                    policy.commit_identity = CommitIdentity {
                        name: identity.name.clone(),
                        email: identity.email.clone(),
                        account_id: Some(selected[0].id.clone()),
                    };
                    policy.commit_identity.validate()?;
                }
            }
            return Ok(policy);
        }
        // Request the extended projection explicitly. Older Panels return the
        // legacy flags and therefore retain automatic identity during rollout.
        let mut query = vec![("include_commit_identity", "true")];
        if let Some(id) = account_id {
            query.push(("account_id", id));
        }
        let data = self
            .http
            .as_ref()
            .ok_or(briareus_hand_core::HandError::Configuration)?
            .json(
                reqwest::Method::GET,
                &["internal", "runtime-settings", provider.id()],
                &query,
                None,
            )
            .await?;
        let policy: RuntimePolicy = serde_json::from_value(data)
            .map_err(|_| briareus_hand_core::HandError::InvalidResponse)?;
        policy.commit_identity.validate()?;
        // During rolling upgrades the old API may return a provider-wide
        // pair. Never apply a nonempty unbound identity to an account.
        if account_id.is_some_and(|id| !id.is_empty())
            && policy.commit_identity.account_id.is_none()
            && policy.commit_identity.configured().is_some()
        {
            return Err(briareus_hand_core::HandError::Invalid(
                "account-specific commit identity unavailable; retry after Control Panel update"
                    .into(),
            ));
        }
        Ok(policy)
    }
}
