use super::{GitHub, ci::Api};
use briareus_git::{
    collaboration::{comment_payload, require_page},
    review::{self, ReviewOperation, branch_cleanup_reminder, optional_fields, validate_thread},
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp,
    http::{
        ApiSegment,
        ApiSegment::{Literal, Opaque},
        JsonResponse,
    },
};
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::BTreeMap;
mod comments;
mod gates;
mod pulls;
mod threads;

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn num(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn flag(v: &Value) -> bool {
    v.as_bool().unwrap_or(false)
}
fn arr(v: &Value) -> Result<&Vec<Value>, HandError> {
    v.as_array().ok_or(HandError::InvalidResponse)
}
fn compact(v: &Value) -> Value {
    json!({"number":num(&v["number"]),"title":text(&v["title"]),"state":text(&v["state"]),"draft":flag(&v["draft"]),
        "head":text(&v["head"]["ref"]),"head_sha":text(&v["head"]["sha"]),"base":text(&v["base"]["ref"]),"merged":flag(&v["merged"]),"html_url":text(&v["html_url"])})
}
fn reviewers(users: Option<Vec<String>>, teams: Option<Vec<String>>) -> Result<Value, HandError> {
    let mut p = json!({});
    if let Some(v) = users.filter(|v| !v.is_empty()) {
        p["reviewers"] = json!(v);
    }
    if let Some(v) = teams.filter(|v| !v.is_empty()) {
        p["team_reviewers"] = json!(v);
    }
    if p.as_object().unwrap().is_empty() {
        return Err(HandError::Invalid(
            "at least one reviewer or team reviewer is required".into(),
        ));
    }
    Ok(p)
}
fn invalid(message: &str) -> HandError {
    HandError::Invalid(message.into())
}
impl Api<'_> {
    pub(super) async fn pull(&self, id: i64) -> Result<Value, HandError> {
        let r = self
            .call(
                Method::GET,
                &[Literal("pulls"), Literal(&id.to_string())],
                &[],
                None,
            )
            .await?;
        if !r.body.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(r.body)
    }
    pub(super) async fn graph(&self, query: &str, variables: Value) -> Result<Value, HandError> {
        let r = self
            .http
            .json(
                Method::POST,
                &["graphql"],
                &[],
                Some(&json!({"query":query,"variables":variables})),
            )
            .await?;
        if r["errors"].as_array().is_some_and(|x| !x.is_empty()) || !r["data"].is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(r["data"].clone())
    }
    async fn reviews(&self, id: i64) -> Result<Value, HandError> {
        Ok(self
            .call(
                Method::GET,
                &[
                    Literal("pulls"),
                    Literal(&id.to_string()),
                    Literal("reviews"),
                ],
                &[("per_page", "100")],
                None,
            )
            .await?
            .body)
    }
    async fn checks(&self, reference: &str) -> Result<BTreeMap<String, Value>, HandError> {
        let r = self
            .call(
                Method::GET,
                &[Literal("commits"), Opaque(reference), Literal("check-runs")],
                &[("per_page", "100")],
                None,
            )
            .await?;
        if !r.body.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(r.body["check_runs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v.is_object())
            .map(|v| (text(&v["name"]).to_owned(), v.clone()))
            .collect())
    }
}

fn object(body: Value) -> Result<Value, HandError> {
    if !body.is_object() {
        return Err(HandError::InvalidResponse);
    }
    Ok(body)
}

fn merge_method(name: &str) -> Result<(), HandError> {
    if !matches!(name, "merge" | "squash" | "rebase") {
        return Err(invalid("merge_method must be merge, squash, or rebase"));
    }
    Ok(())
}

impl Api<'_> {
    fn repository(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    async fn pull_get(
        &self,
        number: i64,
        suffix: &[ApiSegment<'_>],
        query: &[(&str, &str)],
    ) -> Result<JsonResponse, HandError> {
        let id = number.to_string();
        let mut path = vec![Literal("pulls"), Literal(&id)];
        path.extend_from_slice(suffix);
        self.call(Method::GET, &path, query, None).await
    }

    async fn pull_write(
        &self,
        method: Method,
        number: i64,
        suffix: &[ApiSegment<'_>],
        payload: &Value,
    ) -> Result<JsonResponse, HandError> {
        let id = number.to_string();
        let mut path = vec![Literal("pulls"), Literal(&id)];
        path.extend_from_slice(suffix);
        self.call(method, &path, &[], Some(payload)).await
    }

    async fn pull_object(
        &self,
        method: Method,
        number: i64,
        suffix: &[ApiSegment<'_>],
        payload: &Value,
    ) -> Result<Value, HandError> {
        object(self.pull_write(method, number, suffix, payload).await?.body)
    }
}

fn reviewed_head<'a>(reviewed: &'a Value, expected: Option<&str>) -> Result<&'a str, HandError> {
    let sha = text(&reviewed["head_sha"]);
    if !sha.is_empty() && expected.filter(|s| !s.is_empty()).is_some_and(|s| s != sha) {
        return Err(invalid(
            "expected pull request head differs from reviewed head",
        ));
    }
    Ok(sha)
}

fn confirmed_head<'a>(
    pull: &'a Value,
    repository: &str,
    reviewed: &str,
    expected: Option<&str>,
) -> Result<&'a str, HandError> {
    if !text(&pull["head"]["repo"]["full_name"]).eq_ignore_ascii_case(repository)
        || !text(&pull["base"]["repo"]["full_name"]).eq_ignore_ascii_case(repository)
    {
        return Err(invalid("cross-repository pull request merge is disabled"));
    }
    let sha = text(&pull["head"]["sha"]);
    if sha.is_empty()
        || (!reviewed.is_empty() && sha != reviewed)
        || expected.filter(|s| !s.is_empty()).is_some_and(|s| s != sha)
    {
        return Err(invalid("pull request head changed or missing"));
    }
    Ok(sha)
}

fn merge_payload(v: &review::GitHubMergePullRequest, sha: &str) -> Value {
    let mut payload = json!({"merge_method":v.merge_method,"sha":sha});
    if let Some(title) = v.commit_title.as_deref().filter(|value| !value.is_empty()) {
        payload["commit_title"] = json!(title);
    }
    if let Some(message) = v
        .commit_message
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        payload["commit_message"] = json!(message);
    }
    payload
}

fn merge_result(
    repository: &str,
    v: &review::GitHubMergePullRequest,
    pull: &Value,
    response: &Value,
    sha: &str,
) -> Value {
    let merged = flag(&response["merged"]);
    let source = text(&pull["head"]["ref"]);
    let target = text(&pull["base"]["ref"]);
    json!({"repository":repository,"number":v.number,"merged":merged,
        "sha":text(&response["sha"]),"message":text(&response["message"]),
        "merge_method":v.merge_method,"source_branch":source,"source_head_sha":sha,
        "target_branch":target,
        "branch_cleanup_reminder":branch_cleanup_reminder(source,target,merged)})
}

impl GitHub {
    async fn execute_review(
        &self,
        api: &Api<'_>,
        operation: ReviewOperation,
    ) -> Result<Value, HandError> {
        match operation {
            ReviewOperation::GitHubRequiredChecks(v) => {
                self.required_checks_for(api, &api.repository(), &v.ref_name)
                    .await
            }
            ReviewOperation::GitHubRequiredReviews(v) => {
                self.required_reviews_for(api, &api.repository(), v.number)
                    .await
            }
            ReviewOperation::GitHubMergePullRequest(v) => self.merge_pull(api, v).await,
            operation => api.execute_pull(operation).await,
        }
    }
}
impl Api<'_> {
    async fn execute_pull(&self, operation: ReviewOperation) -> Result<Value, HandError> {
        match operation {
            ReviewOperation::GitHubListPullRequests(v) => self.list_pulls(v).await,
            ReviewOperation::GitHubGetPullRequest(v) => self.get_pull(v).await,
            ReviewOperation::GitHubCreatePullRequest(v) => self.create_pull(v).await,
            ReviewOperation::GitHubUpdatePullRequest(v) => self.update_pull(v).await,
            ReviewOperation::GitHubPullFiles(v) => self.pull_files(v).await,
            operation => self.execute_comments(operation).await,
        }
    }

    async fn execute_comments(&self, operation: ReviewOperation) -> Result<Value, HandError> {
        match operation {
            ReviewOperation::GitHubListReviews(v) => self.list_reviews(v).await,
            ReviewOperation::GitHubCreateReview(v) => self.create_review(v).await,
            ReviewOperation::GitHubListReviewComments(v) => self.list_review_comments(v).await,
            ReviewOperation::GitHubUpdateReviewComment(v) => self.update_review_comment(v).await,
            ReviewOperation::GitHubReplyToReviewComment(v) => self.reply_to_review_comment(v).await,
            ReviewOperation::GitHubRequestReviewers(v) => self.request_reviewers(v).await,
            ReviewOperation::GitHubRemoveRequestedReviewers(v) => {
                self.remove_requested_reviewers(v).await
            }
            ReviewOperation::GitHubMarkPullReadyForReview(v) => self.mark_ready(v).await,
            ReviewOperation::ListReviewThreads(v) => self.review_threads(v).await,
            ReviewOperation::SetReviewThreadResolved(v) => self.set_thread_resolved(v).await,
            _ => Err(invalid("unknown GitHub review operation")),
        }
    }
}

fn review_states(reviews: &Value) -> Result<BTreeMap<String, (String, String)>, HandError> {
    let mut states = BTreeMap::new();
    for item in arr(reviews)? {
        let login = text(&item["user"]["login"]).to_lowercase();
        let state = text(&item["state"]).to_uppercase();
        if !login.is_empty()
            && matches!(
                state.as_str(),
                "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED"
            )
        {
            states.insert(login, (state, text(&item["commit_id"]).to_owned()));
        }
    }
    Ok(states)
}

fn require_current_approvals(
    required: &[String],
    reviews: &Value,
    sha: &str,
) -> Result<(), HandError> {
    let states = review_states(reviews)?;
    if required.iter().any(|name| {
        !states
            .get(name)
            .is_some_and(|(state, commit)| state == "APPROVED" && commit.as_str() == sha)
    }) {
        return Err(invalid(
            "required independent reviews not satisfied for current PR head",
        ));
    }
    Ok(())
}

fn require_successful_checks(
    required: &[String],
    checks: &BTreeMap<String, Value>,
) -> Result<(), HandError> {
    for name in required {
        let matches = matching(name, checks);
        if matches.is_empty()
            || matches
                .iter()
                .any(|check| check["status"] != "completed" || check["conclusion"] != "success")
        {
            return Err(invalid("required checks not satisfied"));
        }
    }
    Ok(())
}

fn named_check_exists(required: &[String], checks: &BTreeMap<String, Value>) -> bool {
    required
        .iter()
        .any(|name| !matching(name, checks).is_empty())
}

fn graphql_review_required(operation: &ReviewOperation) -> bool {
    matches!(
        operation,
        ReviewOperation::ListReviewThreads(_)
            | ReviewOperation::SetReviewThreadResolved(_)
            | ReviewOperation::GitHubMarkPullReadyForReview(_)
    )
}

fn repository_parts(repository: &str) -> Result<(&str, &str), HandError> {
    repository
        .split_once('/')
        .filter(|(owner, name)| !owner.is_empty() && !name.is_empty() && !name.contains('/'))
        .ok_or_else(|| invalid("repository must be owner/name"))
}

fn matching<'a>(name: &str, checks: &'a BTreeMap<String, Value>) -> Vec<&'a Value> {
    if let Some(v) = checks.get(name) {
        return vec![v];
    }
    let prefix = format!("{name} (");
    checks
        .iter()
        .filter(|(k, _)| k.starts_with(&prefix))
        .map(|(_, v)| v)
        .collect()
}
impl GitHub {
    async fn review_http<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: &ReviewOperation,
        owner: &str,
        repo: &str,
    ) -> Result<(JsonHttp, bool), HandError> {
        let account = operation.account_id();
        let selected_public = briareus_git::read::public_selector(account);
        let (http, public) = if operation.is_read() && !graphql_review_required(operation) {
            self.read_client(directory, account, owner, repo).await?
        } else {
            (
                self.write_client(directory, account, owner, repo).await?,
                false,
            )
        };
        Ok((http, public && !selected_public))
    }

    pub(super) async fn review_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReviewOperation,
    ) -> Result<Value, HandError> {
        let repository = operation.repository().trim().to_owned();
        let (owner, repo) = repository_parts(&repository)?;
        let (http, fallback) = self.review_http(directory, &operation, owner, repo).await?;
        let api = Api { http, owner, repo };
        let mut result = self.execute_review(&api, operation).await?;
        if fallback {
            result["access_mode"] = json!("public_read_fallback");
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::comments::{review_event, review_payload};
    use super::threads::thread_cursor;
    use super::*;

    #[test]
    fn merge_inputs_preserve_sha_and_optional_commit_fields() {
        let v: review::GitHubMergePullRequest = serde_json::from_value(json!({
            "account_id":"fixture","repository":"o/r","number":3,"merge_method":"rebase",
            "expected_head_sha":"abc","commit_title":"title","commit_message":"body"
        }))
        .unwrap();
        assert_eq!(
            merge_payload(&v, "abc"),
            json!({"merge_method":"rebase","sha":"abc",
                "commit_title":"title","commit_message":"body"})
        );
        assert!(merge_method("invalid").is_err());
    }

    #[test]
    fn merge_requires_current_in_repository_head() {
        let pull = json!({"head":{"sha":"abc","repo":{"full_name":"O/R"}},
            "base":{"repo":{"full_name":"o/r"}}});
        assert_eq!(
            confirmed_head(&pull, "o/r", "abc", Some("abc")).unwrap(),
            "abc"
        );
        assert!(confirmed_head(&pull, "o/r", "old", None).is_err());
        assert!(confirmed_head(&pull, "o/r", "", Some("old")).is_err());
        assert!(confirmed_head(&pull, "other/r", "", None).is_err());
    }

    #[test]
    fn reviews_require_latest_approval_for_current_head() {
        let required = vec!["alice".to_string()];
        let review = json!({"user":{"login":"Alice"},"state":"approved","commit_id":"abc"});
        let rejected = json!({"user":{"login":"Alice"},"state":"changes_requested"});
        assert!(require_current_approvals(&required, &json!([review.clone()]), "abc").is_ok());
        assert!(require_current_approvals(&required, &json!([review.clone()]), "old").is_err());
        assert!(require_current_approvals(&required, &json!([review, rejected]), "abc").is_err());
    }

    #[test]
    fn required_checks_must_exist_and_complete_successfully() {
        let required = vec!["build".to_string()];
        let success = json!({"status":"completed","conclusion":"success"});
        let bad = json!({"status":"completed","conclusion":"failure"});
        let checks = BTreeMap::from([("build".to_string(), success)]);
        assert!(require_successful_checks(&required, &checks).is_ok());
        assert!(require_successful_checks(&required, &BTreeMap::new()).is_err());
        assert!(
            require_successful_checks(&required, &BTreeMap::from([("build".to_string(), bad)]))
                .is_err()
        );
    }

    #[test]
    fn graphql_review_cursor_requires_verified_page_info() {
        assert!(
            thread_cursor(&json!({"pageInfo":{"hasNextPage":false}}))
                .unwrap()
                .is_none()
        );
        assert_eq!(
            thread_cursor(&json!({"pageInfo":{"hasNextPage":true,
            "endCursor":"cursor"}}))
            .unwrap(),
            Some("cursor")
        );
        assert!(thread_cursor(&json!({"pageInfo":{"hasNextPage":true}})).is_err());
        assert!(thread_cursor(&json!({})).is_err());
    }

    #[test]
    fn create_review_validates_event_and_preserves_commit() {
        let v: review::GitHubCreateReview = serde_json::from_value(json!({
            "account_id":"fixture","repository":"o/r","number":3,
            "event":"approve","body":"ok","commit_id":"abc"
        }))
        .unwrap();
        assert_eq!(
            review_payload(&v).unwrap(),
            json!({"event":"APPROVE","body":"ok","commit_id":"abc"})
        );
        assert!(review_event("BAD").is_err());
    }
}
