//! Existing source mutation contracts. All writes require explicit account and local-first policy.
use crate::{domain::Provider, read::FileEncoding};
use briareus_hand_core::HandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateBranch {
    pub account_id: String,
    pub repository: String,
    pub branch: String,
    #[serde(default = "default_main")]
    pub from_branch: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteBranch {
    pub account_id: String,
    pub repository: String,
    pub branch: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateTag {
    pub account_id: String,
    pub repository: String,
    pub tag: String,
    pub target_ref: String,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteTag {
    pub account_id: String,
    pub repository: String,
    pub tag: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubPutFile {
    pub account_id: String,
    pub repository: String,
    pub path: String,
    pub content: String,
    pub message: String,
    pub branch: String,
    #[serde(default)]
    pub encoding: FileEncoding,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubDeleteFile {
    pub account_id: String,
    pub repository: String,
    pub path: String,
    pub message: String,
    pub branch: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubFastForward {
    pub account_id: String,
    pub repository: String,
    pub branch: String,
    pub to_ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubRenameBranch {
    pub account_id: String,
    pub repository: String,
    pub branch: String,
    pub new_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubResetBranch {
    pub account_id: String,
    pub repository: String,
    pub branch: String,
    pub target_ref: String,
    pub expected_head_sha: String,
    #[serde(default)]
    pub allow_protected_branch: bool,
    #[serde(default = "default_true")]
    pub dry_run: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubMergeBranch {
    pub account_id: String,
    pub repository: String,
    pub base: String,
    pub head: String,
    #[serde(default)]
    pub commit_message: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubCommitFiles {
    pub account_id: String,
    pub repository: String,
    pub branch: String,
    pub message: String,
    pub changes: Vec<AtomicChange>,
    #[serde(default)]
    pub expected_head_sha: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubCopyFiles {
    pub account_id: String,
    pub repository: String,
    pub source_ref: String,
    pub branch: String,
    pub message: String,
    pub copies: Vec<CopySpec>,
    #[serde(default)]
    pub expected_head_sha: Option<String>,
    #[serde(default = "default_copy")]
    pub operation: String,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubUpdatePullBranch {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    #[serde(default)]
    pub expected_head_sha: Option<String>,
    #[serde(default)]
    pub method: Option<UpdateMethod>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabPutFile {
    pub account_id: String,
    pub project: String,
    pub path: String,
    pub content: String,
    pub branch: String,
    pub commit_message: String,
    #[serde(default)]
    pub last_commit_id: String,
    #[serde(default)]
    pub encoding: FileEncoding,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabDeleteFile {
    pub account_id: String,
    pub project: String,
    pub path: String,
    pub branch: String,
    pub commit_message: String,
    #[serde(default)]
    pub last_commit_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabCommitActions {
    pub account_id: String,
    pub project: String,
    pub branch: String,
    pub commit_message: String,
    pub actions: Vec<CommitAction>,
    #[serde(default)]
    pub start_branch: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabRebaseMergeRequest {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    pub expected_head_sha: String,
}

fn default_main() -> String {
    "main".into()
}
fn default_true() -> bool {
    true
}
fn default_copy() -> String {
    "copy".into()
}
fn current_agent_app() -> String {
    "current_agent_app".into()
}
fn max_linear() -> i64 {
    100
}
fn max_graph() -> i64 {
    500
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RewriteBranchIdentity {
    pub account_id: String,
    pub repository: String,
    pub branch: String,
    pub expected_head_sha: String,
    #[serde(default = "current_agent_app")]
    pub identity_source: String,
    #[serde(default = "default_true")]
    pub preserve_messages: bool,
    #[serde(default = "default_true")]
    pub preserve_trees: bool,
    #[serde(default = "default_true")]
    pub preserve_author_dates: bool,
    #[serde(default)]
    pub base_sha: Option<String>,
    #[serde(default = "max_linear")]
    pub max_commits: i64,
    #[serde(default = "default_true")]
    pub dry_run: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RewriteBranchIdentityGraph {
    pub account_id: String,
    pub repository: String,
    pub branch: String,
    pub expected_head_sha: String,
    #[serde(default = "current_agent_app")]
    pub identity_source: String,
    #[serde(default = "default_true")]
    pub preserve_messages: bool,
    #[serde(default = "default_true")]
    pub preserve_trees: bool,
    #[serde(default = "default_true")]
    pub preserve_author_dates: bool,
    #[serde(default = "max_graph")]
    pub max_commits: i64,
    #[serde(default = "default_true")]
    pub dry_run: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepointReservedBranch {
    pub account_id: String,
    pub repository: String,
    pub branch: String,
    pub expected_head_sha: String,
    pub target_sha: String,
    #[serde(default = "default_true")]
    pub dry_run: bool,
}
pub enum MutationOperation {
    RepointReservedBranch(RepointReservedBranch),
    RewriteBranchIdentityGraph(RewriteBranchIdentityGraph),
    RewriteBranchIdentity(RewriteBranchIdentity),
    CreateBranch(CreateBranch),
    DeleteBranch(DeleteBranch),
    CreateTag(CreateTag),
    DeleteTag(DeleteTag),
    GitHubPutFile(GitHubPutFile),
    GitHubDeleteFile(GitHubDeleteFile),
    GitHubFastForward(GitHubFastForward),
    GitHubRenameBranch(GitHubRenameBranch),
    GitHubResetBranch(GitHubResetBranch),
    GitHubMergeBranch(GitHubMergeBranch),
    GitHubCommitFiles(GitHubCommitFiles),
    GitHubCopyFiles(GitHubCopyFiles),
    GitHubUpdatePullBranch(GitHubUpdatePullBranch),
    GitLabPutFile(GitLabPutFile),
    GitLabDeleteFile(GitLabDeleteFile),
    GitLabCommitActions(GitLabCommitActions),
    GitLabRebaseMergeRequest(GitLabRebaseMergeRequest),
}
fn parse_args<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, HandError> {
    serde_json::from_value(args)
        .map_err(|_| HandError::Invalid("invalid mutation arguments".into()))
}

fn unknown_operation() -> HandError {
    HandError::Invalid("unknown source mutation".into())
}

const GITHUB_TOOLS: &[&str] = &[
    "create_branch",
    "delete_branch",
    "create_tag",
    "delete_tag",
    "put_file",
    "delete_file",
    "fast_forward",
    "rename_branch",
    "reset_branch",
    "merge_branch",
    "commit_files",
    "copy_files",
    "rewrite_branch_identity",
    "rewrite_branch_identity_graph",
    "repoint_reserved_branch",
    "update_pull_branch",
];
const GITLAB_TOOLS: &[&str] = &[
    "create_branch",
    "delete_branch",
    "create_tag",
    "delete_tag",
    "put_file",
    "delete_file",
    "commit_actions",
    "rebase_merge_request",
];

struct Target<'a> {
    account_id: &'a str,
    repository: &'a str,
}

impl<'a> Target<'a> {
    fn new(account_id: &'a str, repository: &'a str) -> Self {
        Self {
            account_id,
            repository,
        }
    }
}

impl MutationOperation {
    pub fn parse(provider: Provider, name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "create_branch" => parse_args(args).map(Self::CreateBranch),
            "delete_branch" => parse_args(args).map(Self::DeleteBranch),
            "create_tag" => parse_args(args).map(Self::CreateTag),
            "delete_tag" => parse_args(args).map(Self::DeleteTag),
            _ => match provider {
                Provider::GitHub => Self::parse_github(name, args),
                Provider::GitLab => Self::parse_gitlab(name, args),
            },
        }
    }

    fn parse_github(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "put_file" => parse_args(args).map(Self::GitHubPutFile),
            "delete_file" => parse_args(args).map(Self::GitHubDeleteFile),
            "fast_forward" => parse_args(args).map(Self::GitHubFastForward),
            "rename_branch" => parse_args(args).map(Self::GitHubRenameBranch),
            "reset_branch" => parse_args(args).map(Self::GitHubResetBranch),
            "merge_branch" => parse_args(args).map(Self::GitHubMergeBranch),
            "commit_files" => parse_args(args).map(Self::GitHubCommitFiles),
            "copy_files" => parse_args(args).map(Self::GitHubCopyFiles),
            "rewrite_branch_identity" => parse_args(args).map(Self::RewriteBranchIdentity),
            "rewrite_branch_identity_graph" => {
                parse_args(args).map(Self::RewriteBranchIdentityGraph)
            }
            "repoint_reserved_branch" => parse_args(args).map(Self::RepointReservedBranch),
            "update_pull_branch" => parse_args(args).map(Self::GitHubUpdatePullBranch),
            _ => Err(unknown_operation()),
        }
    }

    fn parse_gitlab(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "put_file" => parse_args(args).map(Self::GitLabPutFile),
            "delete_file" => parse_args(args).map(Self::GitLabDeleteFile),
            "commit_actions" => parse_args(args).map(Self::GitLabCommitActions),
            "rebase_merge_request" => parse_args(args).map(Self::GitLabRebaseMergeRequest),
            _ => Err(unknown_operation()),
        }
    }

    pub fn tools(provider: Provider) -> &'static [&'static str] {
        match provider {
            Provider::GitHub => GITHUB_TOOLS,
            Provider::GitLab => GITLAB_TOOLS,
        }
    }

    pub fn account_id(&self) -> &str {
        self.target().account_id
    }

    pub fn repository(&self) -> &str {
        self.target().repository
    }

    fn target(&self) -> Target<'_> {
        match self {
            Self::CreateBranch(x) => Target::new(&x.account_id, &x.repository),
            Self::DeleteBranch(x) => Target::new(&x.account_id, &x.repository),
            Self::CreateTag(x) => Target::new(&x.account_id, &x.repository),
            Self::DeleteTag(x) => Target::new(&x.account_id, &x.repository),
            _ => self
                .github_target()
                .or_else(|| self.gitlab_target())
                .expect("every supported mutation operation projects its target"),
        }
    }

    fn github_target(&self) -> Option<Target<'_>> {
        Some(match self {
            Self::GitHubPutFile(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubDeleteFile(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubFastForward(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubRenameBranch(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubResetBranch(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubMergeBranch(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubCommitFiles(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubCopyFiles(x) => Target::new(&x.account_id, &x.repository),
            Self::RewriteBranchIdentity(x) => Target::new(&x.account_id, &x.repository),
            Self::RewriteBranchIdentityGraph(x) => Target::new(&x.account_id, &x.repository),
            Self::RepointReservedBranch(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubUpdatePullBranch(x) => Target::new(&x.account_id, &x.repository),
            _ => return None,
        })
    }

    fn gitlab_target(&self) -> Option<Target<'_>> {
        Some(match self {
            Self::GitLabPutFile(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabDeleteFile(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabCommitActions(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabRebaseMergeRequest(x) => Target::new(&x.account_id, &x.project),
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum UpdateMethod {
    Merge,
    Rebase,
}
impl UpdateMethod {
    pub fn name(self) -> &'static str {
        match self {
            Self::Merge => "MERGE",
            Self::Rebase => "REBASE",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtomicOperation {
    #[default]
    Upsert,
    Create,
    Update,
    Delete,
    Copy,
}
fn default_mode() -> String {
    "100644".into()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtomicChange {
    pub path: String,
    #[serde(default)]
    pub operation: AtomicOperation,
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub content_base64: Option<String>,
    #[serde(default)]
    pub source_path: Option<String>,
    #[serde(default)]
    pub source_ref: Option<String>,
}
impl AtomicChange {
    pub fn validate(&self) -> Result<(), HandError> {
        file_path(&self.path)?;
        if self.valid_fields() {
            Ok(())
        } else {
            Err(HandError::Invalid("invalid atomic change fields".into()))
        }
    }

    fn valid_fields(&self) -> bool {
        let no_content = self.content.is_none() && self.content_base64.is_none();
        let no_source = self.source_path.is_none() && self.source_ref.is_none();
        match self.operation {
            AtomicOperation::Delete => no_content && no_source,
            AtomicOperation::Copy => no_content && self.has_copy_source(),
            AtomicOperation::Upsert | AtomicOperation::Create | AtomicOperation::Update => {
                (self.content.is_some() != self.content_base64.is_some()) && no_source
            }
        }
    }

    fn has_copy_source(&self) -> bool {
        self.source_path.as_ref().is_some_and(|s| !s.is_empty())
            && self.source_ref.as_ref().is_some_and(|s| !s.is_empty())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopySpec {
    pub source_path: String,
    pub destination_path: String,
    #[serde(default)]
    pub mode: Option<String>,
}

#[cfg(test)]
mod atomic_contract {
    use super::*;
    use serde_json::json;

    #[test]
    fn atomic_change_keeps_operation_specific_field_requirements() {
        assert!(valid(json!({"path":"docs/readme","content":"hello"})));
        assert!(!valid(
            json!({"path":"docs/readme","content":"x","content_base64":"eA=="})
        ));
        assert!(valid(json!({"path":"docs/readme","operation":"delete"})));
        assert!(!valid(
            json!({"path":"docs/readme","operation":"delete","content":"hello"})
        ));
        assert!(valid(json!({
            "path":"docs/readme","operation":"copy","source_path":"docs/source","source_ref":"main"
        })));
        assert!(!valid(json!({
            "path":"docs/readme","operation":"copy","source_path":"docs/source","source_ref":""
        })));
    }

    fn valid(value: Value) -> bool {
        serde_json::from_value::<AtomicChange>(value)
            .unwrap()
            .validate()
            .is_ok()
    }
}
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitActionKind {
    Create,
    Update,
    Delete,
    Move,
    Chmod,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CommitAction {
    pub action: CommitActionKind,
    pub file_path: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub previous_path: Option<String>,
    #[serde(default)]
    pub encoding: Option<ActionEncoding>,
    #[serde(default)]
    pub execute_filemode: Option<bool>,
    #[serde(default)]
    pub last_commit_id: Option<String>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionEncoding {
    Text,
    Base64,
}
impl CommitAction {
    pub fn validate(&self) -> Result<(), HandError> {
        file_path(&self.file_path)?;
        match self.action {
            CommitActionKind::Create | CommitActionKind::Update if self.content.is_none() => Err(
                HandError::Invalid("create/update actions require content".into()),
            ),
            CommitActionKind::Move if self.previous_path.as_ref().is_none_or(|s| s.is_empty()) => {
                Err(HandError::Invalid(
                    "move actions require previous_path".into(),
                ))
            }
            _ => Ok(()),
        }
    }
}
pub fn file_path(path: &str) -> Result<String, HandError> {
    let p = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>();
    if p.is_empty()
        || p.iter().any(|s| {
            matches!(*s, "." | "..") || s.contains('\\') || s.chars().any(char::is_control)
        })
    {
        return Err(HandError::Invalid(
            "path must identify a relative repository file".into(),
        ));
    }
    Ok(p.join("/"))
}
pub fn require_branch<'a>(
    branch: &'a str,
    reserved: &std::collections::BTreeSet<String>,
) -> Result<&'a str, HandError> {
    let branch = branch.trim();
    if branch.is_empty() {
        return Err(HandError::Invalid("branch must not be empty".into()));
    }
    if reserved.contains(&branch.to_lowercase()) {
        return Err(HandError::Invalid(format!(
            "direct mutation of reserved branch {branch} is blocked"
        )));
    }
    Ok(branch)
}
