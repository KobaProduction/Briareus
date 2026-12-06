use super::{GitHub, ci::Api};
use briareus_git::{
    collaboration::{comment_payload, require_page},
    review::{ReviewOperation, branch_cleanup_reminder, optional_fields, validate_thread},
};
use briareus_hand_core::{
    AccountDirectory, HandError,
    http::ApiSegment::{Literal, Opaque},
};
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::BTreeMap;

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
    async fn required_checks_for(
        &self,
        api: &Api<'_>,
        repository: &str,
        reference: &str,
    ) -> Result<Value, HandError> {
        let checks = api.checks(reference).await?;
        let required = &self.required_checks;
        if !required.is_empty() && !required.iter().any(|n| !matching(n, &checks).is_empty()) {
            let metadata = api.call(Method::GET, &[], &[], None).await?.body;
            let default = text(&metadata["default_branch"]);
            let baseline = if default.is_empty() {
                BTreeMap::new()
            } else {
                api.checks(default).await?
            };
            if !required.iter().any(|n| !matching(n, &baseline).is_empty()) {
                return Ok(
                    json!({"repository":repository,"ref":reference,"required":required,"status":"delegated_to_github"}),
                );
            }
        }
        for name in required {
            let matches = matching(name, &checks);
            if matches.is_empty()
                || matches
                    .iter()
                    .any(|v| v["status"] != "completed" || v["conclusion"] != "success")
            {
                return Err(invalid("required checks not satisfied"));
            }
        }
        Ok(json!({"repository":repository,"ref":reference,"required":required,"status":"ok"}))
    }
    async fn required_reviews_for(
        &self,
        api: &Api<'_>,
        repository: &str,
        id: i64,
    ) -> Result<Value, HandError> {
        let required = &self.required_reviewers;
        if required.is_empty() {
            return Ok(
                json!({"repository":repository,"number":id,"required_reviewers":[],"status":"not_configured"}),
            );
        }
        let pull = api.pull(id).await?;
        let sha = text(&pull["head"]["sha"]);
        if sha.is_empty() {
            return Err(HandError::InvalidResponse);
        }
        let reviews = api.reviews(id).await?;
        let mut states = BTreeMap::new();
        for v in arr(&reviews)? {
            let login = text(&v["user"]["login"]).to_lowercase();
            let state = text(&v["state"]).to_uppercase();
            if !login.is_empty()
                && matches!(
                    state.as_str(),
                    "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED"
                )
            {
                states.insert(login, (state, text(&v["commit_id"])));
            }
        }
        if required.iter().any(|n| {
            !states
                .get(n)
                .is_some_and(|(state, commit)| state == "APPROVED" && *commit == sha)
        }) {
            return Err(invalid(
                "required independent reviews not satisfied for current PR head",
            ));
        }
        Ok(
            json!({"repository":repository,"number":id,"head_sha":sha,"required_reviewers":required,"status":"ok"}),
        )
    }
    pub(super) async fn review_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReviewOperation,
    ) -> Result<Value, HandError> {
        let repository = operation.repository().trim().to_owned();
        let (owner, repo) = repository
            .split_once('/')
            .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'))
            .ok_or_else(|| invalid("repository must be owner/name"))?;
        // GraphQL discussion access requires the selected installed/user account, as in Python.
        let graph = matches!(
            operation,
            ReviewOperation::ListReviewThreads(_)
                | ReviewOperation::SetReviewThreadResolved(_)
                | ReviewOperation::GitHubMarkPullReadyForReview(_)
        );
        let selected_public = briareus_git::read::public_selector(operation.account_id());
        let (http, public) = if operation.is_read() && !graph {
            self.read_client(directory, operation.account_id(), owner, repo)
                .await?
        } else {
            (
                self.write_client(directory, operation.account_id(), owner, repo)
                    .await?,
                false,
            )
        };
        let api = Api { http, owner, repo };
        let fallback = public && !selected_public;
        let result = match operation {
            ReviewOperation::GitHubListPullRequests(v) => {
                if !matches!(v.state.as_str(), "open" | "closed" | "all") {
                    return Err(invalid("state must be open, closed, or all"));
                }
                let r = api
                    .call(
                        Method::GET,
                        &[Literal("pulls")],
                        &[
                            ("state", &v.state),
                            ("per_page", &v.per_page.clamp(1, 100).to_string()),
                            ("page", &v.page.max(1).to_string()),
                        ],
                        None,
                    )
                    .await?;
                Ok(
                    json!({"repository":repository,"pull_requests":arr(&r.body)?.iter().filter(|v|v.is_object()).map(compact).collect::<Vec<_>>(),"page":v.page}),
                )
            }
            ReviewOperation::GitHubGetPullRequest(v) => {
                let data = api.pull(v.number).await?;
                let mut p = compact(&data);
                p["body"] = json!(text(&data["body"]));
                p["mergeable"] = data["mergeable"].clone();
                p["mergeable_state"] = json!(text(&data["mergeable_state"]));
                let mut result = json!({"repository":repository,"pull_request":p});
                if flag(&data["merged"]) {
                    result["branch_cleanup_reminder"] = json!(branch_cleanup_reminder(
                        text(&data["head"]["ref"]),
                        text(&data["base"]["ref"]),
                        true
                    ));
                }
                Ok(result)
            }
            ReviewOperation::GitHubCreatePullRequest(v) => {
                if v.head.contains(':') || v.base.contains(':') || v.head == v.base {
                    return Err(invalid(
                        "cross-repository or identical pull request branches are not allowed",
                    ));
                }
                let r=api.call(Method::POST,&[Literal("pulls")],&[],Some(&json!({"title":v.title,"head":v.head,"base":v.base,"body":v.body,"draft":v.draft}))).await?;
                if !r.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"repository":repository,"pull_request":compact(&r.body),"branch_cleanup_reminder":branch_cleanup_reminder(&v.head,&v.base,false)}),
                )
            }
            ReviewOperation::GitHubUpdatePullRequest(v) => {
                if v.base.as_deref().is_some_and(|b| b.contains(':'))
                    || v.state
                        .as_deref()
                        .is_some_and(|s| !matches!(s, "open" | "closed"))
                {
                    return Err(invalid(
                        "invalid pull request state or cross-repository base",
                    ));
                }
                let p = optional_fields(
                    json!({"title":v.title,"body":v.body,"state":v.state,"base":v.base}),
                )?;
                let r = api
                    .call(
                        Method::PATCH,
                        &[Literal("pulls"), Literal(&v.number.to_string())],
                        &[],
                        Some(&p),
                    )
                    .await?;
                if !r.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(json!({"repository":repository,"pull_request":compact(&r.body)}))
            }
            ReviewOperation::GitHubPullFiles(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("pulls"),
                            Literal(&v.number.to_string()),
                            Literal("files"),
                        ],
                        &[("per_page", "100")],
                        None,
                    )
                    .await?;
                let files=arr(&r.body)?.iter().filter(|x|x.is_object()).map(|x|json!({"filename":text(&x["filename"]),"status":text(&x["status"]),"additions":num(&x["additions"]),"deletions":num(&x["deletions"]),"patch":x["patch"]})).collect::<Vec<_>>();
                Ok(json!({"repository":repository,"number":v.number,"files":files}))
            }
            ReviewOperation::GitHubListReviews(v) => {
                let r = api.reviews(v.number).await?;
                let reviews=arr(&r)?.iter().filter(|x|x.is_object()).map(|x|json!({"id":num(&x["id"]),"user":text(&x["user"]["login"]),"state":text(&x["state"]),"body":text(&x["body"]),"submitted_at":text(&x["submitted_at"])})).collect::<Vec<_>>();
                Ok(json!({"repository":repository,"number":v.number,"reviews":reviews}))
            }
            ReviewOperation::GitHubCreateReview(v) => {
                let event = v.event.to_uppercase();
                if !matches!(event.as_str(), "APPROVE" | "REQUEST_CHANGES" | "COMMENT") {
                    return Err(invalid(
                        "event must be APPROVE, REQUEST_CHANGES, or COMMENT",
                    ));
                }
                let mut p = json!({"event":event,"body":v.body});
                if let Some(commit) = v.commit_id.filter(|s| !s.is_empty()) {
                    p["commit_id"] = json!(commit);
                }
                if let Some(comments) = v.comments.filter(|c| !c.is_empty()) {
                    for c in &comments {
                        c.validate()?;
                    }
                    p["comments"] =
                        serde_json::to_value(comments).map_err(|_| HandError::InvalidResponse)?;
                }
                let r = api
                    .call(
                        Method::POST,
                        &[
                            Literal("pulls"),
                            Literal(&v.number.to_string()),
                            Literal("reviews"),
                        ],
                        &[],
                        Some(&p),
                    )
                    .await?;
                if !r.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"repository":repository,"number":v.number,"review_id":num(&r.body["id"]),"state":text(&r.body["state"]),"commit_id":text(&r.body["commit_id"])}),
                )
            }
            ReviewOperation::GitHubListReviewComments(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("pulls"),
                            Literal(&v.number.to_string()),
                            Literal("comments"),
                        ],
                        &[("per_page", "100")],
                        None,
                    )
                    .await?;
                let comments=arr(&r.body)?.iter().filter(|x|x.is_object()).map(|x|json!({"id":num(&x["id"]),"user":text(&x["user"]["login"]),"path":text(&x["path"]),"line":x["line"],"side":x["side"],"body":text(&x["body"]),"commit_id":text(&x["commit_id"]),"html_url":text(&x["html_url"])})).collect::<Vec<_>>();
                Ok(json!({"repository":repository,"number":v.number,"comments":comments}))
            }
            ReviewOperation::GitHubUpdateReviewComment(v) => {
                let r = api
                    .call(
                        Method::PATCH,
                        &[
                            Literal("pulls"),
                            Literal("comments"),
                            Literal(&v.comment_id.to_string()),
                        ],
                        &[],
                        Some(&comment_payload(v.body)?),
                    )
                    .await?;
                if !r.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"repository":repository,"comment_id":r.body["id"].as_i64().unwrap_or(v.comment_id),"body":text(&r.body["body"]),"html_url":text(&r.body["html_url"])}),
                )
            }
            ReviewOperation::GitHubReplyToReviewComment(v) => {
                let r = api
                    .call(
                        Method::POST,
                        &[
                            Literal("pulls"),
                            Literal(&v.number.to_string()),
                            Literal("comments"),
                            Literal(&v.comment_id.to_string()),
                            Literal("replies"),
                        ],
                        &[],
                        Some(&comment_payload(v.body)?),
                    )
                    .await?;
                if !r.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"repository":repository,"number":v.number,"comment_id":num(&r.body["id"]),"in_reply_to_id":r.body["in_reply_to_id"].as_i64().unwrap_or(v.comment_id),"html_url":text(&r.body["html_url"])}),
                )
            }
            ReviewOperation::GitHubRequestReviewers(v) => {
                let p = reviewers(v.reviewers, v.team_reviewers)?;
                let r = api
                    .call(
                        Method::POST,
                        &[
                            Literal("pulls"),
                            Literal(&v.number.to_string()),
                            Literal("requested_reviewers"),
                        ],
                        &[],
                        Some(&p),
                    )
                    .await?;
                if !r.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                let users = r.body["requested_reviewers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|v| v.is_object())
                    .map(|v| text(&v["login"]))
                    .collect::<Vec<_>>();
                let teams = r.body["requested_teams"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|v| v.is_object())
                    .map(|v| text(&v["slug"]))
                    .collect::<Vec<_>>();
                Ok(
                    json!({"repository":repository,"number":v.number,"reviewers":users,"teams":teams}),
                )
            }
            ReviewOperation::GitHubRemoveRequestedReviewers(v) => {
                api.call(
                    Method::DELETE,
                    &[
                        Literal("pulls"),
                        Literal(&v.number.to_string()),
                        Literal("requested_reviewers"),
                    ],
                    &[],
                    Some(&reviewers(v.reviewers, v.team_reviewers)?),
                )
                .await?;
                Ok(json!({"repository":repository,"number":v.number,"removed":true}))
            }
            ReviewOperation::GitHubRequiredChecks(v) => {
                self.required_checks_for(&api, &repository, &v.ref_name)
                    .await
            }
            ReviewOperation::GitHubRequiredReviews(v) => {
                self.required_reviews_for(&api, &repository, v.number).await
            }
            ReviewOperation::GitHubMergePullRequest(v) => {
                if !matches!(v.merge_method.as_str(), "merge" | "squash" | "rebase") {
                    return Err(invalid("merge_method must be merge, squash, or rebase"));
                }
                let reviewed = self
                    .required_reviews_for(&api, &repository, v.number)
                    .await?;
                let reviewed_sha = text(&reviewed["head_sha"]);
                if !reviewed_sha.is_empty()
                    && v.expected_head_sha
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .is_some_and(|s| s != reviewed_sha)
                {
                    return Err(invalid(
                        "expected pull request head differs from reviewed head",
                    ));
                }
                let pull = api.pull(v.number).await?;
                if !text(&pull["head"]["repo"]["full_name"]).eq_ignore_ascii_case(&repository)
                    || !text(&pull["base"]["repo"]["full_name"]).eq_ignore_ascii_case(&repository)
                {
                    return Err(invalid("cross-repository pull request merge is disabled"));
                }
                let sha = text(&pull["head"]["sha"]);
                if sha.is_empty()
                    || (!reviewed_sha.is_empty() && sha != reviewed_sha)
                    || v.expected_head_sha
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .is_some_and(|s| s != sha)
                {
                    return Err(invalid("pull request head changed or missing"));
                }
                self.required_checks_for(&api, &repository, sha).await?;
                let mut p = json!({"merge_method":v.merge_method,"sha":sha});
                if let Some(s) = v.commit_title.filter(|s| !s.is_empty()) {
                    p["commit_title"] = json!(s);
                }
                if let Some(s) = v.commit_message.filter(|s| !s.is_empty()) {
                    p["commit_message"] = json!(s);
                }
                let r = api
                    .call(
                        Method::PUT,
                        &[
                            Literal("pulls"),
                            Literal(&v.number.to_string()),
                            Literal("merge"),
                        ],
                        &[],
                        Some(&p),
                    )
                    .await?;
                if !r.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                let merged = flag(&r.body["merged"]);
                let source = text(&pull["head"]["ref"]);
                let target = text(&pull["base"]["ref"]);
                Ok(
                    json!({"repository":repository,"number":v.number,"merged":merged,"sha":text(&r.body["sha"]),"message":text(&r.body["message"]),"merge_method":v.merge_method,"source_branch":source,"source_head_sha":sha,"target_branch":target,"branch_cleanup_reminder":branch_cleanup_reminder(source,target,merged)}),
                )
            }
            ReviewOperation::GitHubMarkPullReadyForReview(v) => {
                let pull = api.pull(v.number).await?;
                let id = text(&pull["node_id"]);
                if id.is_empty() {
                    return Err(HandError::InvalidResponse);
                }
                let r=api.graph("mutation MarkReady($input: MarkPullRequestReadyForReviewInput!) { markPullRequestReadyForReview(input: $input) { pullRequest { number isDraft } } }",json!({"input":{"pullRequestId":id}})).await?;
                let result = &r["markPullRequestReadyForReview"]["pullRequest"];
                if !result.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"repository":repository,"number":result["number"].as_i64().unwrap_or(v.number),"draft":flag(&result["isDraft"])}),
                )
            }
            ReviewOperation::ListReviewThreads(v) => {
                if v.number < 1 {
                    return Err(invalid("review request number must be positive"));
                }
                require_page(1, v.per_page)?;
                let q = "query PullReviewThreads($owner: String!, $name: String!, $number: Int!, $first: Int!, $after: String) { repository(owner:$owner,name:$name) { pullRequest(number:$number) { reviewThreads(first:$first,after:$after) { pageInfo { hasNextPage endCursor } nodes { id isResolved isOutdated path line startLine comments(first:100) { pageInfo { hasNextPage } nodes { id databaseId body author { login } createdAt url } } } } } } }";
                let r=api.graph(q,json!({"owner":owner,"name":repo,"number":v.number,"first":v.per_page,"after":v.cursor})).await?;
                let threads = &r["repository"]["pullRequest"]["reviewThreads"];
                let items = arr(&threads["nodes"])?;
                if !threads["pageInfo"].is_object() {
                    return Err(HandError::InvalidResponse);
                }
                let nodes=items.iter().filter(|x|x.is_object()).map(|x|{
                    let comments=x["comments"]["nodes"].as_array().into_iter().flatten().filter(|c|c.is_object()).map(|c|json!({"id":text(&c["id"]),"database_id":c["databaseId"],"author":text(&c["author"]["login"]),"body":text(&c["body"]),"created_at":text(&c["createdAt"]),"url":text(&c["url"])})).collect::<Vec<_>>();
                    json!({"id":text(&x["id"]),"resolved":flag(&x["isResolved"]),"outdated":flag(&x["isOutdated"]),"path":text(&x["path"]),"line":x["line"],"start_line":x["startLine"],"comments":comments,"comments_truncated":flag(&x["comments"]["pageInfo"]["hasNextPage"])})
                }).collect::<Vec<_>>();
                let cursor = if flag(&threads["pageInfo"]["hasNextPage"]) {
                    Some(
                        threads["pageInfo"]["endCursor"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .ok_or(HandError::InvalidResponse)?,
                    )
                } else {
                    None
                };
                Ok(
                    json!({"repository":repository,"number":v.number,"threads":nodes,"next_cursor":cursor}),
                )
            }
            ReviewOperation::SetReviewThreadResolved(v) => {
                validate_thread(v.number, &v.thread_id)?;
                let r=api.graph("query ReviewThreadOwner($id: ID!) { node(id:$id) { ... on PullRequestReviewThread { id repository { nameWithOwner } pullRequest { number } } } }",json!({"id":v.thread_id})).await?;
                let node = &r["node"];
                if node["id"] != v.thread_id
                    || !text(&node["repository"]["nameWithOwner"]).eq_ignore_ascii_case(&repository)
                    || num(&node["pullRequest"]["number"]) != v.number
                {
                    return Err(invalid(
                        "review thread does not belong to selected repository/PR",
                    ));
                }
                let (field, input) = if v.resolved {
                    ("resolveReviewThread", "ResolveReviewThreadInput")
                } else {
                    ("unresolveReviewThread", "UnresolveReviewThreadInput")
                };
                let q = format!(
                    "mutation ReviewThreadState($input: {input}!) {{ {field}(input:$input) {{ thread {{ id isResolved }} }} }}"
                );
                let r = api
                    .graph(&q, json!({"input":{"threadId":v.thread_id}}))
                    .await?;
                let thread = &r[field]["thread"];
                if !thread.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(
                    json!({"repository":repository,"thread_id":thread["id"].as_str().unwrap_or(&v.thread_id),"resolved":flag(&thread["isResolved"])}),
                )
            }
            _ => Err(invalid("unknown GitHub review operation")),
        }?;
        let mut result = result;
        if fallback {
            result["access_mode"] = json!("public_read_fallback");
        }
        Ok(result)
    }
}
