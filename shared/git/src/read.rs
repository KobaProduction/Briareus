//! Input contracts preserve the deployed provider-specific parameter names.
use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};
use serde::Deserialize;
use serde_json::Value;

use crate::domain::Provider;

pub const GITHUB_READS: &[&str] = &[
    "get_commit",
    "list_tags",
    "list_commits",
    "list_branches",
    "compare",
    "list_directory",
    "get_file",
    "search_code",
];
pub const GITLAB_READS: &[&str] = &[
    "get_commit",
    "get_file",
    "list_tags",
    "list_commits",
    "list_branches",
    "project_status",
    "list_projects",
    "compare",
    "list_tree",
    "search_code",
];

fn one() -> i64 {
    1
}
fn hundred() -> i64 {
    100
}
fn fifty() -> i64 {
    50
}
fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitInput {
    pub account_id: String,
    pub repository: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TagsInput {
    pub account_id: String,
    pub repository: String,
    #[serde(default = "hundred")]
    pub per_page: i64,
    #[serde(default = "one")]
    pub page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubCommits {
    pub account_id: String,
    pub repository: String,
    #[serde(rename = "ref", default)]
    pub ref_name: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default = "fifty")]
    pub per_page: i64,
    #[serde(default = "one")]
    pub page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubBranches {
    pub account_id: String,
    pub repository: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabCommits {
    pub account_id: String,
    pub project: String,
    #[serde(rename = "ref", default)]
    pub ref_name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default = "hundred")]
    pub per_page: i64,
    #[serde(default = "one")]
    pub page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabBranches {
    pub account_id: String,
    pub project: String,
    #[serde(default)]
    pub search: String,
    #[serde(default = "hundred")]
    pub per_page: i64,
    #[serde(default = "one")]
    pub page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectStatus {
    pub account_id: String,
    pub project: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectsInput {
    pub account_id: String,
    #[serde(default)]
    pub search: String,
    #[serde(default = "yes")]
    pub membership: bool,
    #[serde(default)]
    pub owned: bool,
    #[serde(default)]
    pub min_access_level: i64,
    #[serde(default = "hundred")]
    pub per_page: i64,
    #[serde(default = "one")]
    pub page: i64,
}

#[derive(Clone, Copy, Default, Deserialize)]
pub enum FileEncoding {
    #[default]
    #[serde(rename = "utf-8")]
    Utf8,
    #[serde(rename = "base64")]
    Base64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileInput {
    pub account_id: String,
    pub repository: String,
    pub path: String,
    #[serde(rename = "ref", default)]
    pub ref_name: Option<String>,
    #[serde(default)]
    pub encoding: FileEncoding,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryInput {
    pub account_id: String,
    pub repository: String,
    #[serde(default)]
    pub path: String,
    #[serde(rename = "ref", default)]
    pub ref_name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubCompare {
    pub account_id: String,
    pub repository: String,
    pub base: String,
    pub head: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabCompare {
    pub account_id: String,
    pub project: String,
    pub from_ref: String,
    pub to_ref: String,
    #[serde(default)]
    pub straight: bool,
}

fn main_ref() -> String {
    "main".into()
}
fn thirty() -> i64 {
    30
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeInput {
    pub account_id: String,
    pub project: String,
    #[serde(default)]
    pub path: String,
    #[serde(rename = "ref", default = "main_ref")]
    pub ref_name: String,
    #[serde(default)]
    pub recursive: bool,
    #[serde(default = "one")]
    pub page: i64,
    #[serde(default = "hundred")]
    pub per_page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubSearch {
    pub account_id: String,
    pub repository: String,
    pub query: String,
    #[serde(default = "thirty")]
    pub per_page: i64,
    #[serde(default = "one")]
    pub page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabSearch {
    pub account_id: String,
    pub project: String,
    pub search: String,
    #[serde(rename = "ref", default)]
    pub ref_name: String,
    #[serde(default = "one")]
    pub page: i64,
    #[serde(default = "hundred")]
    pub per_page: i64,
}

pub enum ReadOperation {
    Commit(CommitInput),
    Tags(TagsInput),
    GitHubCommits(GitHubCommits),
    GitHubBranches(GitHubBranches),
    GitLabCommits(GitLabCommits),
    GitLabBranches(GitLabBranches),
    ProjectStatus(ProjectStatus),
    Projects(ProjectsInput),
    File(FileInput),
    Directory(DirectoryInput),
    GitHubCompare(GitHubCompare),
    GitLabCompare(GitLabCompare),
    Tree(TreeInput),
    GitHubSearch(GitHubSearch),
    GitLabSearch(GitLabSearch),
}

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, HandError> {
    serde_json::from_value(value).map_err(|_| HandError::Invalid("invalid read arguments".into()))
}

impl ReadOperation {
    pub fn parse(provider: Provider, name: &str, value: Value) -> Result<Self, HandError> {
        Ok(match (provider, name) {
            (_, "get_file") => Self::File(parse(value)?),
            (Provider::GitHub, "list_directory") => Self::Directory(parse(value)?),
            (Provider::GitHub, "compare") => Self::GitHubCompare(parse(value)?),
            (Provider::GitLab, "compare") => Self::GitLabCompare(parse(value)?),
            (Provider::GitLab, "list_tree") => Self::Tree(parse(value)?),
            (Provider::GitHub, "search_code") => Self::GitHubSearch(parse(value)?),
            (Provider::GitLab, "search_code") => Self::GitLabSearch(parse(value)?),
            (_, "get_commit") => Self::Commit(parse(value)?),
            (_, "list_tags") => Self::Tags(parse(value)?),
            (Provider::GitHub, "list_commits") => Self::GitHubCommits(parse(value)?),
            (Provider::GitHub, "list_branches") => Self::GitHubBranches(parse(value)?),
            (Provider::GitLab, "list_commits") => Self::GitLabCommits(parse(value)?),
            (Provider::GitLab, "list_branches") => Self::GitLabBranches(parse(value)?),
            (Provider::GitLab, "project_status") => Self::ProjectStatus(parse(value)?),
            (Provider::GitLab, "list_projects") => Self::Projects(parse(value)?),
            _ => return Err(HandError::Invalid("unknown tool".into())),
        })
    }

    pub fn account_id(&self) -> &str {
        match self {
            Self::Commit(v) => &v.account_id,
            Self::Tags(v) => &v.account_id,
            Self::GitHubCommits(v) => &v.account_id,
            Self::GitHubBranches(v) => &v.account_id,
            Self::GitLabCommits(v) => &v.account_id,
            Self::GitLabBranches(v) => &v.account_id,
            Self::ProjectStatus(v) => &v.account_id,
            Self::Projects(v) => &v.account_id,
            Self::File(v) => &v.account_id,
            Self::Directory(v) => &v.account_id,
            Self::GitHubCompare(v) => &v.account_id,
            Self::GitLabCompare(v) => &v.account_id,
            Self::Tree(v) => &v.account_id,
            Self::GitHubSearch(v) => &v.account_id,
            Self::GitLabSearch(v) => &v.account_id,
        }
    }

    pub fn repository(&self) -> Option<&str> {
        match self {
            Self::Commit(v) => Some(&v.repository),
            Self::Tags(v) => Some(&v.repository),
            Self::GitHubCommits(v) => Some(&v.repository),
            Self::GitHubBranches(v) => Some(&v.repository),
            Self::GitLabCommits(v) => Some(&v.project),
            Self::GitLabBranches(v) => Some(&v.project),
            Self::ProjectStatus(v) => Some(&v.project),
            Self::Projects(_) => None,
            Self::File(v) => Some(&v.repository),
            Self::Directory(v) => Some(&v.repository),
            Self::GitHubCompare(v) => Some(&v.repository),
            Self::GitLabCompare(v) => Some(&v.project),
            Self::Tree(v) => Some(&v.project),
            Self::GitHubSearch(v) => Some(&v.repository),
            Self::GitLabSearch(v) => Some(&v.project),
        }
    }
}

pub fn public_selector(selector: &str) -> bool {
    matches!(
        selector.trim().to_ascii_lowercase().as_str(),
        "public" | "anonymous"
    )
}

/// Resolve the existing account on every invocation; never persist a second copy.
pub async fn selected_account<D: AccountDirectory>(
    directory: &D,
    selector: &str,
) -> Result<Option<ResolvedAccount>, HandError> {
    if public_selector(selector) {
        return Ok(None);
    }
    if selector.is_empty() || selector.len() > 256 {
        return Err(HandError::Invalid(
            "account_id is required (max 256 characters)".into(),
        ));
    }
    let account = directory.resolve(selector).await?;
    if !account.enabled
        || account.provider != directory.provider()
        || account.credential.trim().is_empty()
    {
        return Err(HandError::AccountUnavailable);
    }
    Ok(Some(account))
}
