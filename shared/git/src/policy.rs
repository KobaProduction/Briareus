//! Shared local-first enforcement, separate from upstream provider authorization.
use briareus_provider_accounts::{ProviderAccountStore, ProviderHand};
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

const GITHUB_SOURCE_MUTATIONS: &[&str] = &[
    "create_branch",
    "put_file",
    "delete_file",
    "copy_files",
    "commit_files",
    "delete_branch",
    "rename_branch",
    "reset_branch",
    "create_tag",
    "delete_tag",
    "fast_forward",
    "merge_branch",
    "update_pull_branch",
    "rewrite_branch_identity",
    "rewrite_branch_identity_graph",
    "repoint_reserved_branch",
];
const GITLAB_SOURCE_MUTATIONS: &[&str] = &[
    "put_file",
    "delete_file",
    "commit_actions",
    "create_branch",
    "delete_branch",
    "create_tag",
    "delete_tag",
    "rebase_merge_request",
];

impl RuntimePolicy {
    pub fn is_source_mutation(&self, provider: Provider, tool: &str) -> bool {
        let mutations = match provider {
            Provider::GitHub => GITHUB_SOURCE_MUTATIONS,
            Provider::GitLab => GITLAB_SOURCE_MUTATIONS,
        };
        mutations.contains(&tool)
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

    fn assert_policy_rules(provider: Provider, policy: &RuntimePolicy) {
        assert_eq!(
            policy.denial(provider, "put_file"),
            (!policy.remote_source_mutations_enabled).then_some(Denial::RemoteSourceMutation)
        );
        assert_eq!(
            policy.denial(provider, "authorize_local_git"),
            (!policy.local_git_transport_enabled).then_some(Denial::LocalGitTransport)
        );
        assert_eq!(policy.denial(provider, "create_issue"), None);
        assert_eq!(policy.denial(provider, "fork_repository"), None);
    }

    #[test]
    fn all_eight_policy_combinations_per_provider() {
        for provider in [Provider::GitHub, Provider::GitLab] {
            for mask in 0..8 {
                let policy = RuntimePolicy {
                    local_first_guidance: mask & 1 != 0,
                    local_git_transport_enabled: mask & 2 != 0,
                    remote_source_mutations_enabled: mask & 4 != 0,
                    commit_identity: CommitIdentity::default(),
                };
                assert_policy_rules(provider, &policy);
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
fn mutation_guidance(provider: Provider) -> &'static str {
    match provider {
        Provider::GitHub => GITHUB_LOCAL_FIRST_GUIDANCE,
        Provider::GitLab => GITLAB_LOCAL_FIRST_GUIDANCE,
    }
}

fn checkout_description(provider: Provider) -> &'static str {
    match provider {
        Provider::GitHub => {
            "Preferred entry point for substantial source work. Checkout with mode='git', continue in the persistent Terminal workspace, and publish once after validation."
        }
        Provider::GitLab => {
            "Preferred entry point for substantial source work. Use mode='git', continue in Terminal, then authorize and push the local checkout."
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
        let local_git = provider == Provider::GitLab
            && matches!(tool, "authorize_local_git" | "push_local_git");
        (self.is_source_mutation(provider, tool) || local_git).then(|| mutation_guidance(provider))
    }
    pub fn description_prefix(&self, provider: Provider, tool: &str) -> Option<&'static str> {
        if let Some(denial) = self.denial(provider, tool) {
            return Some(denial.message(provider));
        }
        if !self.local_first_guidance {
            return None;
        }
        if tool == "checkout_repository" {
            return Some(checkout_description(provider));
        }
        self.is_source_mutation(provider, tool)
            .then(|| mutation_guidance(provider))
    }
}

#[derive(Clone)]
pub struct PolicyClient {
    owner: Option<ProviderAccountStore>,
    #[cfg(debug_assertions)]
    fixture: Option<std::sync::Arc<FixtureResolver>>,
}

#[cfg(debug_assertions)]
type FixtureResolver = dyn Fn(Provider, Option<&str>) -> Result<RuntimePolicy, briareus_hand_core::HandError>
    + Send
    + Sync;

fn expected_git_provider_hand(provider: Provider) -> ProviderHand {
    match provider {
        Provider::GitHub => ProviderHand::Github,
        Provider::GitLab => ProviderHand::Gitlab,
    }
}

fn git_policy_from_provider_accounts(
    stored: briareus_provider_accounts::GitRuntimePolicy,
) -> RuntimePolicy {
    RuntimePolicy {
        local_first_guidance: stored.local_first_guidance,
        local_git_transport_enabled: stored.local_git_transport_enabled,
        remote_source_mutations_enabled: stored.remote_source_mutations_enabled,
        commit_identity: CommitIdentity::default(),
    }
}

fn bound_commit_identity(
    account: &briareus_provider_accounts::AccountPublic,
) -> Result<CommitIdentity, briareus_hand_core::HandError> {
    let Some(identity) = &account.commit_identity else {
        return Ok(CommitIdentity::default());
    };
    let selected = CommitIdentity {
        name: identity.name.clone(),
        email: identity.email.clone(),
        account_id: Some(account.id.clone()),
    };
    selected.validate()?;
    Ok(selected)
}

async fn selected_commit_identity(
    owner: &ProviderAccountStore,
    selector: &str,
) -> Result<CommitIdentity, briareus_hand_core::HandError> {
    let accounts = owner.list().await.map_err(|_| {
        briareus_hand_core::HandError::Runtime("owner-local Git account unavailable")
    })?;
    let selected: Vec<_> = accounts
        .into_iter()
        .filter(|account| account.id == selector || account.alias == selector)
        .collect();
    let [account] = selected.as_slice() else {
        return Err(briareus_hand_core::HandError::AccountUnavailable);
    };
    if !account.enabled {
        return Err(briareus_hand_core::HandError::AccountUnavailable);
    }
    bound_commit_identity(account)
}

async fn current_provider_git_policy(
    owner: &ProviderAccountStore,
    provider: Provider,
    account_id: Option<&str>,
) -> Result<RuntimePolicy, briareus_hand_core::HandError> {
    if owner.provider_hand() != expected_git_provider_hand(provider) {
        return Err(briareus_hand_core::HandError::Configuration);
    }
    let stored = owner.git_policy().await.map_err(|_| {
        briareus_hand_core::HandError::Runtime("owner-local Git policy unavailable")
    })?;
    let mut policy = git_policy_from_provider_accounts(stored);
    if let Some(selector) = account_id.filter(|id| !id.is_empty()) {
        policy.commit_identity = selected_commit_identity(owner, selector).await?;
    }
    Ok(policy)
}

impl PolicyClient {
    /// Local development has no account authority and never falls back to admin HTTP.
    pub fn local_unavailable() -> Self {
        Self {
            owner: None,
            #[cfg(debug_assertions)]
            fixture: None,
        }
    }

    pub fn from_provider_accounts(owner: ProviderAccountStore) -> Self {
        Self {
            owner: Some(owner),
            #[cfg(debug_assertions)]
            fixture: None,
        }
    }

    /// Available only in non-release debug builds for isolated synthetic MCP fixtures.
    #[cfg(debug_assertions)]
    pub fn fixture<F>(resolver: F) -> Self
    where
        F: Fn(Provider, Option<&str>) -> Result<RuntimePolicy, briareus_hand_core::HandError>
            + Send
            + Sync
            + 'static,
    {
        Self {
            owner: None,
            fixture: Some(std::sync::Arc::new(resolver)),
        }
    }

    pub async fn current(
        &self,
        provider: Provider,
        account_id: Option<&str>,
    ) -> Result<RuntimePolicy, briareus_hand_core::HandError> {
        if let Some(owner) = &self.owner {
            return current_provider_git_policy(owner, provider, account_id).await;
        }
        #[cfg(debug_assertions)]
        if let Some(resolver) = &self.fixture {
            return resolver(provider, account_id);
        }
        Err(briareus_hand_core::HandError::Configuration)
    }
}
