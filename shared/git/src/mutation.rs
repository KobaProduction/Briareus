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
impl MutationOperation {
    pub fn parse(provider: Provider, name: &str, args: Value) -> Result<Self, HandError> {
        fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, HandError> {
            serde_json::from_value(args)
                .map_err(|_| HandError::Invalid("invalid mutation arguments".into()))
        }
        Ok(match (provider, name) {
            (_, "create_branch") => Self::CreateBranch(parse(args)?),
            (_, "delete_branch") => Self::DeleteBranch(parse(args)?),
            (_, "create_tag") => Self::CreateTag(parse(args)?),
            (_, "delete_tag") => Self::DeleteTag(parse(args)?),
            (Provider::GitHub, "put_file") => Self::GitHubPutFile(parse(args)?),
            (Provider::GitHub, "delete_file") => Self::GitHubDeleteFile(parse(args)?),
            (Provider::GitHub, "fast_forward") => Self::GitHubFastForward(parse(args)?),
            (Provider::GitHub, "rename_branch") => Self::GitHubRenameBranch(parse(args)?),
            (Provider::GitHub, "reset_branch") => Self::GitHubResetBranch(parse(args)?),
            (Provider::GitHub, "merge_branch") => Self::GitHubMergeBranch(parse(args)?),
            (Provider::GitHub, "commit_files") => Self::GitHubCommitFiles(parse(args)?),
            (Provider::GitHub, "copy_files") => Self::GitHubCopyFiles(parse(args)?),
            (Provider::GitHub, "rewrite_branch_identity") => {
                Self::RewriteBranchIdentity(parse(args)?)
            }
            (Provider::GitHub, "rewrite_branch_identity_graph") => {
                Self::RewriteBranchIdentityGraph(parse(args)?)
            }
            (Provider::GitHub, "repoint_reserved_branch") => {
                Self::RepointReservedBranch(parse(args)?)
            }
            (Provider::GitHub, "update_pull_branch") => Self::GitHubUpdatePullBranch(parse(args)?),
            (Provider::GitLab, "put_file") => Self::GitLabPutFile(parse(args)?),
            (Provider::GitLab, "delete_file") => Self::GitLabDeleteFile(parse(args)?),
            (Provider::GitLab, "commit_actions") => Self::GitLabCommitActions(parse(args)?),
            (Provider::GitLab, "rebase_merge_request") => {
                Self::GitLabRebaseMergeRequest(parse(args)?)
            }
            _ => return Err(HandError::Invalid("unknown source mutation".into())),
        })
    }
    pub fn tools(provider: Provider) -> &'static [&'static str] {
        match provider {
            Provider::GitHub => &[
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
            ],
            Provider::GitLab => &[
                "create_branch",
                "delete_branch",
                "create_tag",
                "delete_tag",
                "put_file",
                "delete_file",
                "commit_actions",
                "rebase_merge_request",
            ],
        }
    }
    pub fn account_id(&self) -> &str {
        match self {
            Self::CreateBranch(x) => &x.account_id,
            Self::DeleteBranch(x) => &x.account_id,
            Self::CreateTag(x) => &x.account_id,
            Self::DeleteTag(x) => &x.account_id,
            Self::GitHubPutFile(x) => &x.account_id,
            Self::GitHubDeleteFile(x) => &x.account_id,
            Self::GitHubFastForward(x) => &x.account_id,
            Self::GitHubRenameBranch(x) => &x.account_id,
            Self::GitHubResetBranch(x) => &x.account_id,
            Self::GitHubMergeBranch(x) => &x.account_id,
            Self::GitHubCommitFiles(x) => &x.account_id,
            Self::GitHubCopyFiles(x) => &x.account_id,
            Self::RewriteBranchIdentity(x) => &x.account_id,
            Self::RewriteBranchIdentityGraph(x) => &x.account_id,
            Self::RepointReservedBranch(x) => &x.account_id,
            Self::GitHubUpdatePullBranch(x) => &x.account_id,
            Self::GitLabPutFile(x) => &x.account_id,
            Self::GitLabDeleteFile(x) => &x.account_id,
            Self::GitLabCommitActions(x) => &x.account_id,
            Self::GitLabRebaseMergeRequest(x) => &x.account_id,
        }
    }
    pub fn repository(&self) -> &str {
        match self {
            Self::CreateBranch(x) => &x.repository,
            Self::DeleteBranch(x) => &x.repository,
            Self::CreateTag(x) => &x.repository,
            Self::DeleteTag(x) => &x.repository,
            Self::GitHubPutFile(x) => &x.repository,
            Self::GitHubDeleteFile(x) => &x.repository,
            Self::GitHubFastForward(x) => &x.repository,
            Self::GitHubRenameBranch(x) => &x.repository,
            Self::GitHubResetBranch(x) => &x.repository,
            Self::GitHubMergeBranch(x) => &x.repository,
            Self::GitHubCommitFiles(x) => &x.repository,
            Self::GitHubCopyFiles(x) => &x.repository,
            Self::RewriteBranchIdentity(x) => &x.repository,
            Self::RewriteBranchIdentityGraph(x) => &x.repository,
            Self::RepointReservedBranch(x) => &x.repository,
            Self::GitHubUpdatePullBranch(x) => &x.repository,
            Self::GitLabPutFile(x) => &x.project,
            Self::GitLabDeleteFile(x) => &x.project,
            Self::GitLabCommitActions(x) => &x.project,
            Self::GitLabRebaseMergeRequest(x) => &x.project,
        }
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
        match self.operation {
            AtomicOperation::Delete
                if self.content.is_none()
                    && self.content_base64.is_none()
                    && self.source_path.is_none()
                    && self.source_ref.is_none() =>
            {
                Ok(())
            }
            AtomicOperation::Copy
                if self.content.is_none()
                    && self.content_base64.is_none()
                    && self.source_path.as_ref().is_some_and(|s| !s.is_empty())
                    && self.source_ref.as_ref().is_some_and(|s| !s.is_empty()) =>
            {
                Ok(())
            }
            AtomicOperation::Upsert | AtomicOperation::Create | AtomicOperation::Update
                if self.content.is_some() != self.content_base64.is_some()
                    && self.source_path.is_none()
                    && self.source_ref.is_none() =>
            {
                Ok(())
            }
            _ => Err(HandError::Invalid("invalid atomic change fields".into())),
        }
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
