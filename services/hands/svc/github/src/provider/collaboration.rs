use super::GitHub;
use briareus_git::{
    collaboration::{
        Collaboration, comment_payload, issue_payload, require_comment_deletion, require_page,
    },
    domain::Provider,
    read::selected_account,
};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp, http::ApiSegment::Literal};
use reqwest::Method;
use serde_json::{Value, json};

impl GitHub {
    pub(super) async fn write_client<D: AccountDirectory>(
        &self,
        directory: &D,
        selector: &str,
        owner: &str,
        repo: &str,
    ) -> Result<JsonHttp, HandError> {
        let account = selected_account(directory, selector)
            .await?
            .ok_or(HandError::Forbidden)?;
        self.selected_repository_client(&account, owner, repo).await
    }

    pub(super) async fn collaborate_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: Collaboration,
    ) -> Result<Value, HandError> {
        let repository = operation.repository().trim().to_owned();
        let (owner, repo) = repository
            .split_once('/')
            .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'))
            .ok_or_else(|| HandError::Invalid("repository must be owner/name".into()))?;
        let selected_public = briareus_git::read::public_selector(operation.account_id());
        let (http, public) = if operation.is_read() {
            self.read_client(directory, operation.account_id(), owner, repo)
                .await?
        } else {
            (
                self.write_client(directory, operation.account_id(), owner, repo)
                    .await?,
                false,
            )
        };
        let call = |method,
                    segments: Vec<String>,
                    query: Vec<(String, String)>,
                    payload: Option<Value>| {
            let http = http.clone();
            let owner = owner.to_owned();
            let repo = repo.to_owned();
            async move {
                let mut path = vec![Literal("repos"), Literal(&owner), Literal(&repo)];
                path.extend(segments.iter().map(|s| Literal(s)));
                let query: Vec<_> = query
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                Ok::<_, HandError>(
                    http.json_response(method, &path, &query, payload.as_ref())
                        .await?
                        .body,
                )
            }
        };
        let empty = Vec::new();
        let fallback = public && !selected_public;
        let result = match operation {
            Collaboration::GitHubListIssues(v) => {
                if !matches!(v.state.as_str(), "open" | "closed" | "all") {
                    return Err(HandError::Invalid(
                        "state must be open, closed, or all".into(),
                    ));
                }
                let response = call(
                    Method::GET,
                    vec!["issues".into()],
                    vec![
                        ("state".into(), v.state),
                        ("per_page".into(), v.per_page.clamp(1, 100).to_string()),
                        ("page".into(), v.page.max(1).to_string()),
                    ],
                    None,
                )
                .await?;
                let issues = response
                    .as_array()
                    .ok_or(HandError::InvalidResponse)?
                    .iter()
                    .filter(|v| v.is_object() && v.get("pull_request").is_none())
                    .map(compact_issue)
                    .collect::<Vec<_>>();
                Ok(json!({"repository":repository,"issues":issues,"page":v.page}))
            }
            Collaboration::GetIssue(v) => {
                let data = call(
                    Method::GET,
                    vec!["issues".into(), v.number.to_string()],
                    empty,
                    None,
                )
                .await?;
                if !data.is_object() || data.get("pull_request").is_some() {
                    return Err(HandError::Invalid(
                        "number does not refer to an issue".into(),
                    ));
                }
                Ok(json!({"repository":repository,"issue":compact_issue(&data)}))
            }
            Collaboration::CreateIssue(v) => {
                let payload = issue_payload(
                    Provider::GitHub,
                    Some(v.title),
                    Some(v.body),
                    None,
                    v.labels,
                )?;
                let data = call(Method::POST, vec!["issues".into()], empty, Some(payload)).await?;
                issue_result(&repository, data)
            }
            Collaboration::UpdateIssue(v) => {
                let payload = issue_payload(Provider::GitHub, v.title, v.body, v.state, v.labels)?;
                let data = call(
                    Method::PATCH,
                    vec!["issues".into(), v.number.to_string()],
                    empty,
                    Some(payload),
                )
                .await?;
                issue_result(&repository, data)
            }
            Collaboration::GitHubAddIssueComment(v) => {
                let data = call(
                    Method::POST,
                    vec!["issues".into(), v.number.to_string(), "comments".into()],
                    empty,
                    Some(comment_payload(v.body)?),
                )
                .await?;
                if !data.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"repository":repository,"number":v.number,"comment_id":data["id"].as_i64().unwrap_or_default(),"html_url":text(&data["html_url"])}),
                )
            }
            Collaboration::GitHubUpdateIssueComment(v) => {
                if v.comment_id <= 0 {
                    return Err(HandError::Invalid(
                        "comment_id must be a positive integer".into(),
                    ));
                }
                let data = call(
                    Method::PATCH,
                    vec!["issues".into(), "comments".into(), v.comment_id.to_string()],
                    empty,
                    Some(comment_payload(v.body)?),
                )
                .await?;
                if !data.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"repository":repository,"comment_id":data["id"].as_i64().unwrap_or_default(),"html_url":text(&data["html_url"]),"body":text(&data["body"]),"updated":true}),
                )
            }
            Collaboration::GitHubDeleteIssueComment(v) => {
                require_comment_deletion(v.comment_id, v.confirm)?;
                call(
                    Method::DELETE,
                    vec!["issues".into(), "comments".into(), v.comment_id.to_string()],
                    empty,
                    None,
                )
                .await?;
                Ok(json!({"repository":repository,"comment_id":v.comment_id,"deleted":true}))
            }
            Collaboration::GitHubListConversationComments(v) => {
                require_page(v.page, v.per_page)?;
                let data = call(
                    Method::GET,
                    vec!["issues".into(), v.number.to_string(), "comments".into()],
                    vec![
                        ("per_page".into(), v.per_page.to_string()),
                        ("page".into(), v.page.to_string()),
                    ],
                    None,
                )
                .await?;
                let items = data.as_array().ok_or(HandError::InvalidResponse)?;
                let comments:Vec<_>=items.iter().filter(|v|v.is_object()).map(|v|json!({
                    "id":v["id"].as_i64().unwrap_or_default(),"user":text(&v["user"]["login"]),"body":text(&v["body"]),
                    "created_at":text(&v["created_at"]),"updated_at":text(&v["updated_at"]),"html_url":text(&v["html_url"])
                })).collect();
                let next = items.len() as i64 == v.per_page;
                Ok(
                    json!({"repository":repository,"number":v.number,"comments":comments,"page":v.page,"per_page":v.per_page,
                    "returned_count":comments.len(),"has_next_page":next,"next_page":if next{v.page.checked_add(1)}else{None}}),
                )
            }
            _ => Err(HandError::Invalid(
                "unknown GitHub collaboration operation".into(),
            )),
        }?;
        let mut result = result;
        if fallback {
            result["access_mode"] = json!("public_read_fallback");
        }
        Ok(result)
    }
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn compact_issue(v: &Value) -> Value {
    json!({"number":v["number"].as_i64().unwrap_or_default(),"title":text(&v["title"]),"state":text(&v["state"]),"body":text(&v["body"]),"html_url":text(&v["html_url"])})
}
fn issue_result(repo: &str, data: Value) -> Result<Value, HandError> {
    if !data.is_object() {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({"repository":repo,"issue":compact_issue(&data)}))
}
