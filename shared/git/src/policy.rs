//! Shared local-first enforcement, separate from upstream provider authorization.
use serde::{Deserialize, Serialize};

use crate::domain::Provider;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RuntimePolicy {
    pub local_first_guidance: bool,
    pub local_git_transport_enabled: bool,
    pub remote_source_mutations_enabled: bool,
}

impl Default for RuntimePolicy {
    fn default() -> Self {
        Self {
            local_first_guidance: true,
            local_git_transport_enabled: true,
            remote_source_mutations_enabled: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial {
    RemoteSourceMutation,
    LocalGitTransport,
}

impl RuntimePolicy {
    pub fn denial(self, provider: Provider, tool: &str) -> Option<Denial> {
        let source = match provider {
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
        };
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
