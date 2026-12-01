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
impl ReviewOperation {
    pub fn parse(provider: Provider, name: &str, args: Value) -> Result<Self, HandError> {
        fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, HandError> {
            serde_json::from_value(args)
                .map_err(|_| HandError::Invalid("invalid review arguments".into()))
        }
        Ok(match (provider, name) {
            (_, "list_review_threads") => Self::ListReviewThreads(parse(args)?),
            (_, "set_review_thread_resolved") => Self::SetReviewThreadResolved(parse(args)?),
            (Provider::GitHub, "list_pull_requests") => Self::GitHubListPullRequests(parse(args)?),
            (Provider::GitHub, "get_pull_request") => Self::GitHubGetPullRequest(parse(args)?),
            (Provider::GitHub, "create_pull_request") => {
                Self::GitHubCreatePullRequest(parse(args)?)
            }
            (Provider::GitHub, "update_pull_request") => {
                Self::GitHubUpdatePullRequest(parse(args)?)
            }
            (Provider::GitHub, "pull_files") => Self::GitHubPullFiles(parse(args)?),
            (Provider::GitHub, "list_reviews") => Self::GitHubListReviews(parse(args)?),
            (Provider::GitHub, "create_review") => Self::GitHubCreateReview(parse(args)?),
            (Provider::GitHub, "list_review_comments") => {
                Self::GitHubListReviewComments(parse(args)?)
            }
            (Provider::GitHub, "update_review_comment") => {
                Self::GitHubUpdateReviewComment(parse(args)?)
            }
            (Provider::GitHub, "reply_to_review_comment") => {
                Self::GitHubReplyToReviewComment(parse(args)?)
            }
            (Provider::GitHub, "request_reviewers") => Self::GitHubRequestReviewers(parse(args)?),
            (Provider::GitHub, "remove_requested_reviewers") => {
                Self::GitHubRemoveRequestedReviewers(parse(args)?)
            }
            (Provider::GitHub, "mark_pull_ready_for_review") => {
                Self::GitHubMarkPullReadyForReview(parse(args)?)
            }
            (Provider::GitHub, "merge_pull_request") => Self::GitHubMergePullRequest(parse(args)?),
            (Provider::GitHub, "required_reviews") => Self::GitHubRequiredReviews(parse(args)?),
            (Provider::GitHub, "required_checks") => Self::GitHubRequiredChecks(parse(args)?),
            (Provider::GitLab, "list_merge_requests") => {
                Self::GitLabListMergeRequests(parse(args)?)
            }
            (Provider::GitLab, "get_merge_request") => Self::GitLabGetMergeRequest(parse(args)?),
            (Provider::GitLab, "create_merge_request") => {
                Self::GitLabCreateMergeRequest(parse(args)?)
            }
            (Provider::GitLab, "update_merge_request") => {
                Self::GitLabUpdateMergeRequest(parse(args)?)
            }
            (Provider::GitLab, "list_merge_request_diffs") => {
                Self::GitLabListMergeRequestDiffs(parse(args)?)
            }
            (Provider::GitLab, "merge_merge_request") => {
                Self::GitLabMergeMergeRequest(parse(args)?)
            }
            (Provider::GitLab, "get_merge_request_approvals") => {
                Self::GitLabGetMergeRequestApprovals(parse(args)?)
            }
            (Provider::GitLab, "set_merge_request_approval") => {
                Self::GitLabSetMergeRequestApproval(parse(args)?)
            }
            (Provider::GitLab, "create_review_thread") => {
                Self::GitLabCreateReviewThread(parse(args)?)
            }
            (Provider::GitLab, "reply_to_review_thread") => {
                Self::GitLabReplyToReviewThread(parse(args)?)
            }
            (Provider::GitLab, "list_reviewers") => Self::GitLabListReviewers(parse(args)?),
            (Provider::GitLab, "set_reviewers") => Self::GitLabSetReviewers(parse(args)?),
            (Provider::GitLab, "request_review_changes") => {
                Self::GitLabRequestReviewChanges(parse(args)?)
            }
            (Provider::GitLab, "set_merge_request_draft") => {
                Self::GitLabSetMergeRequestDraft(parse(args)?)
            }
            (Provider::GitLab, "update_review_comment") => {
                Self::GitLabUpdateReviewComment(parse(args)?)
            }
            _ => return Err(HandError::Invalid("unknown review operation".into())),
        })
    }
    pub fn tools(provider: Provider) -> &'static [&'static str] {
        match provider {
            Provider::GitHub => &[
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
            ],
            Provider::GitLab => &[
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
            ],
        }
    }
    pub fn account_id(&self) -> &str {
        match self {
            Self::ListReviewThreads(x) => &x.account_id,
            Self::SetReviewThreadResolved(x) => &x.account_id,
            Self::GitHubListPullRequests(x) => &x.account_id,
            Self::GitHubGetPullRequest(x) => &x.account_id,
            Self::GitHubCreatePullRequest(x) => &x.account_id,
            Self::GitHubUpdatePullRequest(x) => &x.account_id,
            Self::GitHubPullFiles(x) => &x.account_id,
            Self::GitHubListReviews(x) => &x.account_id,
            Self::GitHubCreateReview(x) => &x.account_id,
            Self::GitHubListReviewComments(x) => &x.account_id,
            Self::GitHubUpdateReviewComment(x) => &x.account_id,
            Self::GitHubReplyToReviewComment(x) => &x.account_id,
            Self::GitHubRequestReviewers(x) => &x.account_id,
            Self::GitHubRemoveRequestedReviewers(x) => &x.account_id,
            Self::GitHubMarkPullReadyForReview(x) => &x.account_id,
            Self::GitHubMergePullRequest(x) => &x.account_id,
            Self::GitHubRequiredReviews(x) => &x.account_id,
            Self::GitHubRequiredChecks(x) => &x.account_id,
            Self::GitLabListMergeRequests(x) => &x.account_id,
            Self::GitLabGetMergeRequest(x) => &x.account_id,
            Self::GitLabCreateMergeRequest(x) => &x.account_id,
            Self::GitLabUpdateMergeRequest(x) => &x.account_id,
            Self::GitLabListMergeRequestDiffs(x) => &x.account_id,
            Self::GitLabMergeMergeRequest(x) => &x.account_id,
            Self::GitLabGetMergeRequestApprovals(x) => &x.account_id,
            Self::GitLabSetMergeRequestApproval(x) => &x.account_id,
            Self::GitLabCreateReviewThread(x) => &x.account_id,
            Self::GitLabReplyToReviewThread(x) => &x.account_id,
            Self::GitLabListReviewers(x) => &x.account_id,
            Self::GitLabSetReviewers(x) => &x.account_id,
            Self::GitLabRequestReviewChanges(x) => &x.account_id,
            Self::GitLabSetMergeRequestDraft(x) => &x.account_id,
            Self::GitLabUpdateReviewComment(x) => &x.account_id,
        }
    }
    pub fn repository(&self) -> &str {
        match self {
            Self::ListReviewThreads(x) => &x.repository,
            Self::SetReviewThreadResolved(x) => &x.repository,
            Self::GitHubListPullRequests(x) => &x.repository,
            Self::GitHubGetPullRequest(x) => &x.repository,
            Self::GitHubCreatePullRequest(x) => &x.repository,
            Self::GitHubUpdatePullRequest(x) => &x.repository,
            Self::GitHubPullFiles(x) => &x.repository,
            Self::GitHubListReviews(x) => &x.repository,
            Self::GitHubCreateReview(x) => &x.repository,
            Self::GitHubListReviewComments(x) => &x.repository,
            Self::GitHubUpdateReviewComment(x) => &x.repository,
            Self::GitHubReplyToReviewComment(x) => &x.repository,
            Self::GitHubRequestReviewers(x) => &x.repository,
            Self::GitHubRemoveRequestedReviewers(x) => &x.repository,
            Self::GitHubMarkPullReadyForReview(x) => &x.repository,
            Self::GitHubMergePullRequest(x) => &x.repository,
            Self::GitHubRequiredReviews(x) => &x.repository,
            Self::GitHubRequiredChecks(x) => &x.repository,
            Self::GitLabListMergeRequests(x) => &x.project,
            Self::GitLabGetMergeRequest(x) => &x.project,
            Self::GitLabCreateMergeRequest(x) => &x.project,
            Self::GitLabUpdateMergeRequest(x) => &x.project,
            Self::GitLabListMergeRequestDiffs(x) => &x.project,
            Self::GitLabMergeMergeRequest(x) => &x.project,
            Self::GitLabGetMergeRequestApprovals(x) => &x.project,
            Self::GitLabSetMergeRequestApproval(x) => &x.project,
            Self::GitLabCreateReviewThread(x) => &x.project,
            Self::GitLabReplyToReviewThread(x) => &x.project,
            Self::GitLabListReviewers(x) => &x.project,
            Self::GitLabSetReviewers(x) => &x.project,
            Self::GitLabRequestReviewChanges(x) => &x.project,
            Self::GitLabSetMergeRequestDraft(x) => &x.project,
            Self::GitLabUpdateReviewComment(x) => &x.project,
        }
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
