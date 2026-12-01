//! Existing issue/comment input contracts, shared across provider adapters.
use crate::domain::Provider;
use briareus_hand_core::HandError;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetIssue {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateIssue {
    pub account_id: String,
    pub repository: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateIssue {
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
    pub labels: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubListIssues {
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
pub struct GitHubListConversationComments {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    #[serde(default = "default_1")]
    pub page: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubAddIssueComment {
    pub account_id: String,
    pub repository: String,
    pub number: i64,
    pub body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubUpdateIssueComment {
    pub account_id: String,
    pub repository: String,
    pub comment_id: i64,
    pub body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubDeleteIssueComment {
    pub account_id: String,
    pub repository: String,
    pub comment_id: i64,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabListIssues {
    pub account_id: String,
    pub project: String,
    #[serde(default = "default_opened")]
    pub state: String,
    #[serde(default)]
    pub search: String,
    #[serde(default = "default_1")]
    pub page: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabListNotes {
    pub account_id: String,
    pub project: String,
    pub target: NoteTarget,
    pub iid: i64,
    #[serde(default = "default_1")]
    pub page: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabAddNote {
    pub account_id: String,
    pub project: String,
    pub target: NoteTarget,
    pub iid: i64,
    pub body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabUpdateNote {
    pub account_id: String,
    pub project: String,
    pub target: NoteTarget,
    pub iid: i64,
    pub note_id: i64,
    pub body: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitLabDeleteNote {
    pub account_id: String,
    pub project: String,
    pub target: NoteTarget,
    pub iid: i64,
    pub note_id: i64,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteTarget {
    Issue,
    MergeRequest,
}
impl NoteTarget {
    pub fn collection(self) -> &'static str {
        match self {
            Self::Issue => "issues",
            Self::MergeRequest => "merge_requests",
        }
    }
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
fn default_100() -> i64 {
    100
}
fn default_opened() -> String {
    "opened".into()
}
pub enum Collaboration {
    GetIssue(GetIssue),
    CreateIssue(CreateIssue),
    UpdateIssue(UpdateIssue),
    GitHubListIssues(GitHubListIssues),
    GitHubListConversationComments(GitHubListConversationComments),
    GitHubAddIssueComment(GitHubAddIssueComment),
    GitHubUpdateIssueComment(GitHubUpdateIssueComment),
    GitHubDeleteIssueComment(GitHubDeleteIssueComment),
    GitLabListIssues(GitLabListIssues),
    GitLabListNotes(GitLabListNotes),
    GitLabAddNote(GitLabAddNote),
    GitLabUpdateNote(GitLabUpdateNote),
    GitLabDeleteNote(GitLabDeleteNote),
}
impl Collaboration {
    pub fn parse(provider: Provider, name: &str, args: Value) -> Result<Self, HandError> {
        fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, HandError> {
            serde_json::from_value(args)
                .map_err(|_| HandError::Invalid("invalid collaboration arguments".into()))
        }
        Ok(match (provider, name) {
            (_, "get_issue") => Self::GetIssue(parse(args)?),
            (_, "create_issue") => Self::CreateIssue(parse(args)?),
            (_, "update_issue") => Self::UpdateIssue(parse(args)?),
            (Provider::GitHub, "list_issues") => Self::GitHubListIssues(parse(args)?),
            (Provider::GitHub, "list_conversation_comments") => {
                Self::GitHubListConversationComments(parse(args)?)
            }
            (Provider::GitHub, "add_issue_comment") => Self::GitHubAddIssueComment(parse(args)?),
            (Provider::GitHub, "update_issue_comment") => {
                Self::GitHubUpdateIssueComment(parse(args)?)
            }
            (Provider::GitHub, "delete_issue_comment") => {
                Self::GitHubDeleteIssueComment(parse(args)?)
            }
            (Provider::GitLab, "list_issues") => Self::GitLabListIssues(parse(args)?),
            (Provider::GitLab, "list_notes") => Self::GitLabListNotes(parse(args)?),
            (Provider::GitLab, "add_note") => Self::GitLabAddNote(parse(args)?),
            (Provider::GitLab, "update_note") => Self::GitLabUpdateNote(parse(args)?),
            (Provider::GitLab, "delete_note") => Self::GitLabDeleteNote(parse(args)?),
            _ => return Err(HandError::Invalid("unknown collaboration operation".into())),
        })
    }
    pub fn tools(provider: Provider) -> &'static [&'static str] {
        match provider {
            Provider::GitHub => &[
                "get_issue",
                "create_issue",
                "update_issue",
                "list_issues",
                "list_conversation_comments",
                "add_issue_comment",
                "update_issue_comment",
                "delete_issue_comment",
            ],
            Provider::GitLab => &[
                "get_issue",
                "create_issue",
                "update_issue",
                "list_issues",
                "list_notes",
                "add_note",
                "update_note",
                "delete_note",
            ],
        }
    }
    pub fn account_id(&self) -> &str {
        match self {
            Self::GetIssue(x) => &x.account_id,
            Self::CreateIssue(x) => &x.account_id,
            Self::UpdateIssue(x) => &x.account_id,
            Self::GitHubListIssues(x) => &x.account_id,
            Self::GitHubListConversationComments(x) => &x.account_id,
            Self::GitHubAddIssueComment(x) => &x.account_id,
            Self::GitHubUpdateIssueComment(x) => &x.account_id,
            Self::GitHubDeleteIssueComment(x) => &x.account_id,
            Self::GitLabListIssues(x) => &x.account_id,
            Self::GitLabListNotes(x) => &x.account_id,
            Self::GitLabAddNote(x) => &x.account_id,
            Self::GitLabUpdateNote(x) => &x.account_id,
            Self::GitLabDeleteNote(x) => &x.account_id,
        }
    }
    pub fn repository(&self) -> &str {
        match self {
            Self::GetIssue(x) => &x.repository,
            Self::CreateIssue(x) => &x.repository,
            Self::UpdateIssue(x) => &x.repository,
            Self::GitHubListIssues(x) => &x.repository,
            Self::GitHubListConversationComments(x) => &x.repository,
            Self::GitHubAddIssueComment(x) => &x.repository,
            Self::GitHubUpdateIssueComment(x) => &x.repository,
            Self::GitHubDeleteIssueComment(x) => &x.repository,
            Self::GitLabListIssues(x) => &x.project,
            Self::GitLabListNotes(x) => &x.project,
            Self::GitLabAddNote(x) => &x.project,
            Self::GitLabUpdateNote(x) => &x.project,
            Self::GitLabDeleteNote(x) => &x.project,
        }
    }
    pub fn is_read(&self) -> bool {
        matches!(
            self,
            Self::GetIssue(_)
                | Self::GitHubListIssues(_)
                | Self::GitHubListConversationComments(_)
                | Self::GitLabListIssues(_)
                | Self::GitLabListNotes(_)
        )
    }
}
pub fn issue_payload(
    provider: Provider,
    title: Option<String>,
    body: Option<String>,
    state: Option<String>,
    labels: Option<Vec<String>>,
) -> Result<Value, HandError> {
    let mut value = serde_json::Map::new();
    if let Some(title) = title {
        value.insert("title".into(), json!(title));
    }
    if let Some(body) = body {
        value.insert(
            if provider == Provider::GitHub {
                "body"
            } else {
                "description"
            }
            .into(),
            json!(body),
        );
    }
    if let Some(state) = state {
        let (key, value_text) = match (provider, state.as_str()) {
            (Provider::GitHub, "open") => ("state", "open"),
            (Provider::GitHub, "closed") => ("state", "closed"),
            (Provider::GitLab, "open") => ("state_event", "reopen"),
            (Provider::GitLab, "closed") => ("state_event", "close"),
            _ => return Err(HandError::Invalid("state must be open or closed".into())),
        };
        value.insert(key.into(), json!(value_text));
    }
    if let Some(labels) = labels {
        value.insert(
            "labels".into(),
            if provider == Provider::GitHub {
                json!(labels)
            } else {
                json!(labels.join(","))
            },
        );
    }
    if value.is_empty() {
        return Err(HandError::Invalid("no issue fields were supplied".into()));
    }
    Ok(Value::Object(value))
}
pub fn comment_payload(body: String) -> Result<Value, HandError> {
    if body.trim().is_empty() {
        return Err(HandError::Invalid("comment body must not be empty".into()));
    }
    Ok(json!({"body":body}))
}
pub fn require_comment_deletion(id: i64, confirm: bool) -> Result<(), HandError> {
    if id <= 0 {
        return Err(HandError::Invalid(
            "comment ID must be a positive integer".into(),
        ));
    }
    if !confirm {
        return Err(HandError::Invalid(
            "deleting a comment requires confirm=true".into(),
        ));
    }
    Ok(())
}
pub fn require_page(page: i64, per_page: i64) -> Result<(), HandError> {
    if page < 1 || !(1..=100).contains(&per_page) {
        return Err(HandError::Invalid(
            "page must be positive and per_page must be between 1 and 100".into(),
        ));
    }
    Ok(())
}
