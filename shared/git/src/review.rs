//! Existing PR/MR and review wire contracts.
use crate::domain::Provider;
use briareus_hand_core::HandError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListReviewThreads {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetReviewThreadResolved {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    pub thread_id: String,
    pub resolved: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubListPullRequests {
    pub account_id: String,
    pub repository: String,
    #[serde(default = "default_open")]
    pub state: String,
    #[serde(default = "default_50")]
    pub per_page: i64,
    #[serde(default = "default_1")]
    pub page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubGetPullRequest {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubCreatePullRequest {
    pub account_id: String,
    pub repository: String,
    pub title: String,
    pub head: String,
    pub base: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubUpdatePullRequest {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubPullFiles {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubListReviews {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubCreateReview {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    pub event: String,
    pub body: String,
    #[serde(default)]
    pub comments: Option<Vec<ReviewComment>>,
    #[serde(default)]
    pub commit_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubListReviewComments {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubUpdateReviewComment {
    pub account_id: String,
    pub repository: String,
    pub comment_id: i64,
    pub body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubReplyToReviewComment {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    pub comment_id: i64,
    pub body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubRequestReviewers {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    #[serde(default)]
    pub reviewers: Option<Vec<String>>,
    #[serde(default)]
    pub team_reviewers: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubRemoveRequestedReviewers {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    #[serde(default)]
    pub reviewers: Option<Vec<String>>,
    #[serde(default)]
    pub team_reviewers: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubMarkPullReadyForReview {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubMergePullRequest {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    #[serde(default = "default_squash")]
    pub merge_method: String,
    #[serde(default)]
    pub commit_title: Option<String>,
    #[serde(default)]
    pub commit_message: Option<String>,
    #[serde(default)]
    pub expected_head_sha: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubRequiredReviews {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubRequiredChecks {
    pub account_id: String,
    pub repository: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabListMergeRequests {
    pub account_id: String,
    pub project: String,
    #[serde(default = "default_opened")]
    pub state: String,
    #[serde(default)]
    pub source_branch: String,
    #[serde(default)]
    pub target_branch: String,
    #[serde(default = "default_1")]
    pub page: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabGetMergeRequest {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabCreateMergeRequest {
    pub account_id: String,
    pub project: String,
    pub source_branch: String,
    pub target_branch: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub remove_source_branch: bool,
    #[serde(default)]
    pub squash: bool,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabUpdateMergeRequest {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state_event: Option<String>,
    #[serde(default)]
    pub target_branch: Option<String>,
    #[serde(default)]
    pub remove_source_branch: Option<bool>,
    #[serde(default)]
    pub squash: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabListMergeRequestDiffs {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    #[serde(default = "default_1")]
    pub page: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabMergeMergeRequest {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    #[serde(default)]
    pub sha: String,
    #[serde(default)]
    pub squash: Option<bool>,
    #[serde(default)]
    pub should_remove_source_branch: Option<bool>,
    #[serde(default)]
    pub merge_when_pipeline_succeeds: bool,
    #[serde(default)]
    pub merge_commit_message: String,
    #[serde(default)]
    pub squash_commit_message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabGetMergeRequestApprovals {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    #[serde(default)]
    pub include_rules: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabSetMergeRequestApproval {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    pub approved: bool,
    #[serde(default)]
    pub expected_head_sha: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabCreateReviewThread {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    pub body: String,
    #[serde(default)]
    pub position: Option<DiffPosition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabReplyToReviewThread {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    pub thread_id: String,
    pub body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabListReviewers {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabSetReviewers {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    pub reviewer_ids: Vec<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabRequestReviewChanges {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    pub expected_head_sha: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabSetMergeRequestDraft {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    pub draft: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabUpdateReviewComment {
    pub account_id: String,
    pub project: String,
    pub iid: i64,
    pub thread_id: String,
    pub comment_id: i64,
    pub body: String,
}

fn default_100() -> i64 {
    100
}
fn default_open() -> String {
    "open".into()
}
fn default_50() -> i64 {
    50
}
fn default_1() -> i64 {
    1
}
fn default_squash() -> String {
    "squash".into()
}
fn default_opened() -> String {
    "opened".into()
}
pub enum ReviewOperation {
    ListReviewThreads(ListReviewThreads),
    SetReviewThreadResolved(SetReviewThreadResolved),
    GitHubListPullRequests(GitHubListPullRequests),
    GitHubGetPullRequest(GitHubGetPullRequest),
    GitHubCreatePullRequest(GitHubCreatePullRequest),
    GitHubUpdatePullRequest(GitHubUpdatePullRequest),
    GitHubPullFiles(GitHubPullFiles),
    GitHubListReviews(GitHubListReviews),
    GitHubCreateReview(GitHubCreateReview),
    GitHubListReviewComments(GitHubListReviewComments),
    GitHubUpdateReviewComment(GitHubUpdateReviewComment),
    GitHubReplyToReviewComment(GitHubReplyToReviewComment),
    GitHubRequestReviewers(GitHubRequestReviewers),
    GitHubRemoveRequestedReviewers(GitHubRemoveRequestedReviewers),
    GitHubMarkPullReadyForReview(GitHubMarkPullReadyForReview),
    GitHubMergePullRequest(GitHubMergePullRequest),
    GitHubRequiredReviews(GitHubRequiredReviews),
    GitHubRequiredChecks(GitHubRequiredChecks),
    GitLabListMergeRequests(GitLabListMergeRequests),
    GitLabGetMergeRequest(GitLabGetMergeRequest),
    GitLabCreateMergeRequest(GitLabCreateMergeRequest),
    GitLabUpdateMergeRequest(GitLabUpdateMergeRequest),
    GitLabListMergeRequestDiffs(GitLabListMergeRequestDiffs),
    GitLabMergeMergeRequest(GitLabMergeMergeRequest),
    GitLabGetMergeRequestApprovals(GitLabGetMergeRequestApprovals),
    GitLabSetMergeRequestApproval(GitLabSetMergeRequestApproval),
    GitLabCreateReviewThread(GitLabCreateReviewThread),
    GitLabReplyToReviewThread(GitLabReplyToReviewThread),
    GitLabListReviewers(GitLabListReviewers),
    GitLabSetReviewers(GitLabSetReviewers),
    GitLabRequestReviewChanges(GitLabRequestReviewChanges),
    GitLabSetMergeRequestDraft(GitLabSetMergeRequestDraft),
    GitLabUpdateReviewComment(GitLabUpdateReviewComment),
}
fn parse_args<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, HandError> {
    serde_json::from_value(args).map_err(|_| HandError::Invalid("invalid review arguments".into()))
}

fn unknown_operation() -> HandError {
    HandError::Invalid("unknown review operation".into())
}

const GITHUB_TOOLS: &[&str] = &[
    "list_review_threads",
    "set_review_thread_resolved",
    "list_pull_requests",
    "get_pull_request",
    "create_pull_request",
    "update_pull_request",
    "pull_files",
    "list_reviews",
    "create_review",
    "list_review_comments",
    "update_review_comment",
    "reply_to_review_comment",
    "request_reviewers",
    "remove_requested_reviewers",
    "mark_pull_ready_for_review",
    "merge_pull_request",
    "required_reviews",
    "required_checks",
];
const GITLAB_TOOLS: &[&str] = &[
    "list_review_threads",
    "set_review_thread_resolved",
    "list_merge_requests",
    "get_merge_request",
    "create_merge_request",
    "update_merge_request",
    "list_merge_request_diffs",
    "merge_merge_request",
    "get_merge_request_approvals",
    "set_merge_request_approval",
    "create_review_thread",
    "reply_to_review_thread",
    "list_reviewers",
    "set_reviewers",
    "request_review_changes",
    "set_merge_request_draft",
    "update_review_comment",
];

struct Target<'a> {
    account_id: &'a str,
    repository: &'a str,
}

#[cfg(test)]
mod dispatch_contract {
    use super::*;
    use serde_json::json;

    #[test]
    fn pull_and_merge_request_catalogs_keep_provider_specific_targets() {
        assert_target(
            Provider::GitHub,
            "list_pull_requests",
            json!({"account_id":"chosen","repository":"team/project"}),
        );
        assert_target(
            Provider::GitLab,
            "list_merge_requests",
            json!({"account_id":"chosen","project":"team/project"}),
        );
        assert!(ReviewOperation::tools(Provider::GitHub).contains(&"list_pull_requests"));
        assert!(!ReviewOperation::tools(Provider::GitLab).contains(&"list_pull_requests"));
    }

    #[test]
    fn shared_review_threads_require_the_original_repository_key() {
        for provider in [Provider::GitHub, Provider::GitLab] {
            assert_target(
                provider,
                "list_review_threads",
                json!({"account_id":"chosen","repository":"team/project","number":1}),
            );
        }
    }

    fn assert_target(provider: Provider, name: &str, args: Value) {
        let command = ReviewOperation::parse(provider, name, args).unwrap();
        assert!(command.is_read());
        assert_eq!(command.account_id(), "chosen");
        assert_eq!(command.repository(), "team/project");
    }
}

impl<'a> Target<'a> {
    fn new(account_id: &'a str, repository: &'a str) -> Self {
        Self {
            account_id,
            repository,
        }
    }
}

impl ReviewOperation {
    pub fn parse(provider: Provider, name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "list_review_threads" => parse_args(args).map(Self::ListReviewThreads),
            "set_review_thread_resolved" => parse_args(args).map(Self::SetReviewThreadResolved),
            _ => match provider {
                Provider::GitHub => Self::parse_github_pulls(name, args),
                Provider::GitLab => Self::parse_gitlab_merge(name, args),
            },
        }
    }

    fn parse_github_pulls(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "list_pull_requests" => parse_args(args).map(Self::GitHubListPullRequests),
            "get_pull_request" => parse_args(args).map(Self::GitHubGetPullRequest),
            "create_pull_request" => parse_args(args).map(Self::GitHubCreatePullRequest),
            "update_pull_request" => parse_args(args).map(Self::GitHubUpdatePullRequest),
            "pull_files" => parse_args(args).map(Self::GitHubPullFiles),
            "mark_pull_ready_for_review" => {
                parse_args(args).map(Self::GitHubMarkPullReadyForReview)
            }
            "merge_pull_request" => parse_args(args).map(Self::GitHubMergePullRequest),
            "required_reviews" => parse_args(args).map(Self::GitHubRequiredReviews),
            "required_checks" => parse_args(args).map(Self::GitHubRequiredChecks),
            _ => Self::parse_github_reviews(name, args),
        }
    }

    fn parse_github_reviews(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "list_reviews" => parse_args(args).map(Self::GitHubListReviews),
            "create_review" => parse_args(args).map(Self::GitHubCreateReview),
            "list_review_comments" => parse_args(args).map(Self::GitHubListReviewComments),
            "update_review_comment" => parse_args(args).map(Self::GitHubUpdateReviewComment),
            "reply_to_review_comment" => parse_args(args).map(Self::GitHubReplyToReviewComment),
            "request_reviewers" => parse_args(args).map(Self::GitHubRequestReviewers),
            "remove_requested_reviewers" => {
                parse_args(args).map(Self::GitHubRemoveRequestedReviewers)
            }
            _ => Err(unknown_operation()),
        }
    }

    fn parse_gitlab_merge(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "list_merge_requests" => parse_args(args).map(Self::GitLabListMergeRequests),
            "get_merge_request" => parse_args(args).map(Self::GitLabGetMergeRequest),
            "create_merge_request" => parse_args(args).map(Self::GitLabCreateMergeRequest),
            "update_merge_request" => parse_args(args).map(Self::GitLabUpdateMergeRequest),
            "list_merge_request_diffs" => parse_args(args).map(Self::GitLabListMergeRequestDiffs),
            "merge_merge_request" => parse_args(args).map(Self::GitLabMergeMergeRequest),
            "get_merge_request_approvals" => {
                parse_args(args).map(Self::GitLabGetMergeRequestApprovals)
            }
            "set_merge_request_approval" => {
                parse_args(args).map(Self::GitLabSetMergeRequestApproval)
            }
            _ => Self::parse_gitlab_discussions(name, args),
        }
    }

    fn parse_gitlab_discussions(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "create_review_thread" => parse_args(args).map(Self::GitLabCreateReviewThread),
            "reply_to_review_thread" => parse_args(args).map(Self::GitLabReplyToReviewThread),
            "list_reviewers" => parse_args(args).map(Self::GitLabListReviewers),
            "set_reviewers" => parse_args(args).map(Self::GitLabSetReviewers),
            "request_review_changes" => parse_args(args).map(Self::GitLabRequestReviewChanges),
            "set_merge_request_draft" => parse_args(args).map(Self::GitLabSetMergeRequestDraft),
            "update_review_comment" => parse_args(args).map(Self::GitLabUpdateReviewComment),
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
            Self::ListReviewThreads(x) => Target::new(&x.account_id, &x.repository),
            Self::SetReviewThreadResolved(x) => Target::new(&x.account_id, &x.repository),
            _ => self
                .github_pulls_target()
                .or_else(|| self.github_reviews_target())
                .or_else(|| self.gitlab_merge_target())
                .or_else(|| self.gitlab_discussions_target())
                .expect("every supported review operation projects its target"),
        }
    }

    fn github_pulls_target(&self) -> Option<Target<'_>> {
        Some(match self {
            Self::GitHubListPullRequests(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubGetPullRequest(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubCreatePullRequest(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubUpdatePullRequest(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubPullFiles(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubMarkPullReadyForReview(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubMergePullRequest(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubRequiredReviews(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubRequiredChecks(x) => Target::new(&x.account_id, &x.repository),
            _ => return None,
        })
    }

    fn github_reviews_target(&self) -> Option<Target<'_>> {
        Some(match self {
            Self::GitHubListReviews(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubCreateReview(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubListReviewComments(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubUpdateReviewComment(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubReplyToReviewComment(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubRequestReviewers(x) => Target::new(&x.account_id, &x.repository),
            Self::GitHubRemoveRequestedReviewers(x) => Target::new(&x.account_id, &x.repository),
            _ => return None,
        })
    }

    fn gitlab_merge_target(&self) -> Option<Target<'_>> {
        Some(match self {
            Self::GitLabListMergeRequests(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabGetMergeRequest(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabCreateMergeRequest(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabUpdateMergeRequest(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabListMergeRequestDiffs(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabMergeMergeRequest(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabGetMergeRequestApprovals(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabSetMergeRequestApproval(x) => Target::new(&x.account_id, &x.project),
            _ => return None,
        })
    }

    fn gitlab_discussions_target(&self) -> Option<Target<'_>> {
        Some(match self {
            Self::GitLabCreateReviewThread(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabReplyToReviewThread(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabListReviewers(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabSetReviewers(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabRequestReviewChanges(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabSetMergeRequestDraft(x) => Target::new(&x.account_id, &x.project),
            Self::GitLabUpdateReviewComment(x) => Target::new(&x.account_id, &x.project),
            _ => return None,
        })
    }

    pub fn is_read(&self) -> bool {
        matches!(
            self,
            Self::ListReviewThreads(_)
                | Self::GitHubListPullRequests(_)
                | Self::GitHubGetPullRequest(_)
                | Self::GitHubPullFiles(_)
                | Self::GitHubListReviews(_)
                | Self::GitHubListReviewComments(_)
                | Self::GitHubRequiredReviews(_)
                | Self::GitHubRequiredChecks(_)
                | Self::GitLabListMergeRequests(_)
                | Self::GitLabGetMergeRequest(_)
                | Self::GitLabListMergeRequestDiffs(_)
                | Self::GitLabGetMergeRequestApprovals(_)
                | Self::GitLabListReviewers(_)
        )
    }
}
#[derive(Deserialize, Serialize)]
pub struct ReviewComment {
    pub path: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_side: Option<Side>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<i64>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Side {
    Left,
    Right,
}
impl ReviewComment {
    pub fn validate(&self) -> Result<(), HandError> {
        if self.path.is_empty()
            || self.body.is_empty()
            || [self.line, self.start_line, self.position]
                .into_iter()
                .flatten()
                .any(|v| v <= 0)
            || (self.start_line.is_some() && self.line.is_none())
            || (self.start_side.is_some() && self.start_line.is_none())
        {
            return Err(HandError::Invalid(
                "invalid review comment coordinates or body".into(),
            ));
        }
        Ok(())
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DiffPosition {
    pub base_sha: String,
    pub start_sha: String,
    pub head_sha: String,
    pub old_path: String,
    pub new_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_line: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_line: Option<i64>,
}
impl DiffPosition {
    pub fn validate(&self) -> Result<(), HandError> {
        if [
            &self.base_sha,
            &self.start_sha,
            &self.head_sha,
            &self.old_path,
            &self.new_path,
        ]
        .iter()
        .any(|v| v.is_empty())
            || (self.old_line.is_none() && self.new_line.is_none())
            || [self.old_line, self.new_line]
                .into_iter()
                .flatten()
                .any(|v| v < 1)
        {
            return Err(HandError::Invalid("invalid pinned diff position".into()));
        }
        Ok(())
    }
}
pub fn branch_cleanup_reminder(source: &str, target: &str, merged: bool) -> String {
    if !merged {
        return "After a confirmed merge, review whether the source branch is still needed. Do not delete an unmerged or merely queued branch.".into();
    }
    let detail = if !source.is_empty() && !target.is_empty() {
        format!("Source '{source}', target '{target}'. ")
    } else {
        String::new()
    };
    detail
        + "Merge confirmed. Check whether the source branch still exists and is needed. If no longer needed, verify the exact repository and unchanged merged head SHA, check other open requests, worktrees and protected/default branches, then remove only an authorized obsolete source branch. Never delete a fork's branch implicitly."
}
pub fn validate_thread(number: i64, thread: &str) -> Result<(), HandError> {
    if number < 1 || thread.trim().is_empty() {
        return Err(HandError::Invalid(
            "a positive review request number and a thread ID are required".into(),
        ));
    }
    Ok(())
}
pub fn optional_fields(value: Value) -> Result<Value, HandError> {
    let mut fields = value
        .as_object()
        .cloned()
        .ok_or(HandError::InvalidResponse)?;
    fields.retain(|_, v| !v.is_null());
    if fields.is_empty() {
        return Err(HandError::Invalid("no fields were supplied".into()));
    }
    Ok(Value::Object(fields))
}
