use super::{GitLab, ci::Api, read::ReadClient};
use briareus_git::{
    collaboration::{comment_payload, require_page},
    read::selected_account,
    review::{ReviewOperation, branch_cleanup_reminder, optional_fields, validate_thread},
};
use briareus_hand_core::{
    AccountDirectory, HandError, ResolvedAccount,
    http::ApiSegment::{Literal, Opaque},
};
use reqwest::Method;
use serde_json::{Value, json};
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn arr(v: &Value) -> Result<&Vec<Value>, HandError> {
    v.as_array().ok_or(HandError::InvalidResponse)
}
fn invalid(s: &str) -> HandError {
    HandError::Invalid(s.into())
}
fn review(project: &str, id: i64, key: &str, data: Value) -> Value {
    let mut result = json!({"project":project,"iid":id});
    result[key] = data;
    result
}
impl Api<'_> {
    pub(super) async fn mr(&self, id: i64) -> Result<Value, HandError> {
        if id < 1 {
            return Err(invalid("merge request iid must be positive"));
        }
        let r = self
            .call(
                Method::GET,
                &[Literal("merge_requests"), Literal(&id.to_string())],
                &[],
                None,
            )
            .await?;
        if !r.body.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(r.body)
    }
}
impl GitLab {
    async fn review_graphql(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        id: i64,
        operation: &str,
        input_type: &str,
        fields: Value,
    ) -> Result<Value, HandError> {
        if id < 1 {
            return Err(invalid("merge request iid must be positive"));
        }
        let project = api.call(Method::GET, &[], &[], None).await?.body;
        let path = project["path_with_namespace"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(HandError::InvalidResponse)?;
        let mut input = json!({"projectPath":path,"iid":id.to_string()});
        input.as_object_mut().unwrap().extend(
            fields
                .as_object()
                .ok_or(HandError::InvalidResponse)?
                .clone(),
        );
        let query = format!(
            "mutation Review($input: {input_type}!) {{ {operation}(input:$input) {{ errors mergeRequest {{ iid title draft }} }} }}"
        );
        let http = self.client_at(account, "api")?;
        let r = http
            .json(
                Method::POST,
                &["graphql"],
                &[],
                Some(&json!({"query":query,"variables":{"input":input}})),
            )
            .await?;
        let mutation = &r["data"][operation];
        if r["errors"].as_array().is_some_and(|v| !v.is_empty())
            || mutation["errors"].as_array().is_some_and(|v| !v.is_empty())
            || !mutation["mergeRequest"].is_object()
        {
            return Err(HandError::InvalidResponse);
        }
        Ok(review(
            api.project,
            id,
            "merge_request",
            mutation["mergeRequest"].clone(),
        ))
    }
    pub(super) async fn review_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReviewOperation,
    ) -> Result<Value, HandError> {
        let project = operation.repository().to_owned();
        let account = selected_account(directory, operation.account_id()).await?;
        super::require_job_operation(
            account.as_ref(),
            matches!(
                &operation,
                ReviewOperation::GitLabListMergeRequests(_)
                    | ReviewOperation::GitLabGetMergeRequest(_)
            ),
        )?;
        let api = Api {
            client: ReadClient::new(self, account.clone())?,
            project: &project,
        };
        if !operation.is_read() && account.is_none() {
            return Err(HandError::Forbidden);
        }
        let profile = &api.client.account_id;
        let result =
            |data: Value| json!({"profile_id":profile,"project":project,"merge_request":data});
        let result = match operation {
            ReviewOperation::GitLabListMergeRequests(v) => {
                let page = v.page.to_string();
                let per = v.per_page.to_string();
                let mut q = vec![("page", page.as_str()), ("per_page", per.as_str())];
                for (key, value) in [
                    ("state", &v.state),
                    ("source_branch", &v.source_branch),
                    ("target_branch", &v.target_branch),
                ] {
                    if !value.is_empty() {
                        q.push((key, value));
                    }
                }
                let r = api
                    .call(Method::GET, &[Literal("merge_requests")], &q, None)
                    .await?;
                Ok(
                    json!({"profile_id":profile,"project":project,"merge_requests":arr(&r.body)?,"next_page":r.next_page}),
                )
            }
            ReviewOperation::GitLabGetMergeRequest(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[Literal("merge_requests"), Literal(&v.iid.to_string())],
                        &[
                            ("include_diverged_commits_count", "true"),
                            ("include_rebase_in_progress", "true"),
                        ],
                        None,
                    )
                    .await?;
                let merged = r.body["state"] == "merged";
                let reminder = branch_cleanup_reminder(
                    text(&r.body["source_branch"]),
                    text(&r.body["target_branch"]),
                    merged,
                );
                let mut data = result(r.body);
                if merged {
                    data["branch_cleanup_reminder"] = json!(reminder);
                }
                Ok(data)
            }
            ReviewOperation::GitLabCreateMergeRequest(v) => {
                let title = if v.draft
                    && !v.title.to_lowercase().starts_with("draft:")
                    && !v.title.to_lowercase().starts_with("wip:")
                {
                    format!("Draft: {}", v.title)
                } else {
                    v.title
                };
                let p = json!({"source_branch":v.source_branch,"target_branch":v.target_branch,"title":title,"description":v.description,"remove_source_branch":v.remove_source_branch,"squash":v.squash});
                let r = api
                    .call(Method::POST, &[Literal("merge_requests")], &[], Some(&p))
                    .await?;
                let mut data = result(r.body);
                data["branch_cleanup_reminder"] = json!(branch_cleanup_reminder(
                    &v.source_branch,
                    &v.target_branch,
                    false
                ));
                Ok(data)
            }
            ReviewOperation::GitLabUpdateMergeRequest(v) => {
                let p = optional_fields(
                    json!({"title":v.title,"description":v.description,"state_event":v.state_event,"target_branch":v.target_branch,"remove_source_branch":v.remove_source_branch,"squash":v.squash}),
                )?;
                Ok(result(
                    api.call(
                        Method::PUT,
                        &[Literal("merge_requests"), Literal(&v.iid.to_string())],
                        &[],
                        Some(&p),
                    )
                    .await?
                    .body,
                ))
            }
            ReviewOperation::GitLabListMergeRequestDiffs(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("merge_requests"),
                            Literal(&v.iid.to_string()),
                            Literal("diffs"),
                        ],
                        &[
                            ("page", &v.page.to_string()),
                            ("per_page", &v.per_page.to_string()),
                        ],
                        None,
                    )
                    .await?;
                Ok(
                    json!({"profile_id":profile,"project":project,"iid":v.iid,"diffs":arr(&r.body)?,"next_page":r.next_page}),
                )
            }
            ReviewOperation::GitLabMergeMergeRequest(v) => {
                let mut p = json!({"merge_when_pipeline_succeeds":v.merge_when_pipeline_succeeds});
                if !v.sha.is_empty() {
                    p["sha"] = json!(v.sha);
                }
                if let Some(b) = v.squash {
                    p["squash"] = json!(b);
                }
                if let Some(b) = v.should_remove_source_branch {
                    p["should_remove_source_branch"] = json!(b);
                }
                if !v.merge_commit_message.is_empty() {
                    p["merge_commit_message"] = json!(v.merge_commit_message);
                }
                if !v.squash_commit_message.is_empty() {
                    p["squash_commit_message"] = json!(v.squash_commit_message);
                }
                let r = api
                    .call(
                        Method::PUT,
                        &[
                            Literal("merge_requests"),
                            Literal(&v.iid.to_string()),
                            Literal("merge"),
                        ],
                        &[],
                        Some(&p),
                    )
                    .await?;
                let reminder = branch_cleanup_reminder(
                    text(&r.body["source_branch"]),
                    text(&r.body["target_branch"]),
                    r.body["state"] == "merged",
                );
                let mut data = result(r.body);
                data["branch_cleanup_reminder"] = json!(reminder);
                Ok(data)
            }
            ReviewOperation::GitLabGetMergeRequestApprovals(v) => {
                if v.iid < 1 {
                    return Err(invalid("merge request iid must be positive"));
                }
                let id = v.iid.to_string();
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("merge_requests"),
                            Literal(&id),
                            Literal("approvals"),
                        ],
                        &[],
                        None,
                    )
                    .await?;
                let mut data = review(&project, v.iid, "approvals", r.body);
                if v.include_rules {
                    data["approval_state"] = api
                        .call(
                            Method::GET,
                            &[
                                Literal("merge_requests"),
                                Literal(&id),
                                Literal("approval_state"),
                            ],
                            &[],
                            None,
                        )
                        .await?
                        .body;
                }
                Ok(data)
            }
            ReviewOperation::GitLabSetMergeRequestApproval(v) => {
                if v.iid < 1
                    || (v.approved && v.expected_head_sha.trim().is_empty())
                    || (!v.approved && !v.expected_head_sha.is_empty())
                {
                    return Err(invalid(
                        "approval requires expected head SHA; unapprove does not support SHA",
                    ));
                }
                let p = v.approved.then(|| json!({"sha":v.expected_head_sha}));
                let r = api
                    .call(
                        Method::POST,
                        &[
                            Literal("merge_requests"),
                            Literal(&v.iid.to_string()),
                            Literal(if v.approved { "approve" } else { "unapprove" }),
                        ],
                        &[],
                        p.as_ref(),
                    )
                    .await?;
                Ok(review(&project, v.iid, "approval", r.body))
            }
            ReviewOperation::ListReviewThreads(v) => {
                if v.number < 1 {
                    return Err(invalid("review request number must be positive"));
                }
                require_page(1, v.per_page)?;
                let page = v.cursor.as_deref().unwrap_or("1");
                if page.is_empty()
                    || !page.bytes().all(|b| b.is_ascii_digit())
                    || !page.parse::<u64>().is_ok_and(|n| n > 0)
                {
                    return Err(invalid(
                        "GitLab review cursor must be a positive page token",
                    ));
                }
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("merge_requests"),
                            Literal(&v.number.to_string()),
                            Literal("discussions"),
                        ],
                        &[("page", page), ("per_page", &v.per_page.to_string())],
                        None,
                    )
                    .await?;
                arr(&r.body)?;
                let mut data = review(&project, v.number, "threads", r.body);
                data["next_cursor"] = json!((!r.next_page.is_empty()).then_some(r.next_page));
                Ok(data)
            }
            ReviewOperation::SetReviewThreadResolved(v) => {
                validate_thread(v.number, &v.thread_id)?;
                let r = api
                    .call(
                        Method::PUT,
                        &[
                            Literal("merge_requests"),
                            Literal(&v.number.to_string()),
                            Literal("discussions"),
                            Opaque(&v.thread_id),
                        ],
                        &[],
                        Some(&json!({"resolved":v.resolved})),
                    )
                    .await?;
                Ok(review(&project, v.number, "discussion", r.body))
            }
            ReviewOperation::GitLabCreateReviewThread(v) => {
                if v.iid < 1 {
                    return Err(invalid("merge request iid must be positive"));
                }
                let mut p = comment_payload(v.body)?;
                if let Some(position) = v.position {
                    position.validate()?;
                    let mr = api.mr(v.iid).await?;
                    let refs = &mr["diff_refs"];
                    if refs["base_sha"] != position.base_sha
                        || refs["start_sha"] != position.start_sha
                        || refs["head_sha"] != position.head_sha
                    {
                        return Err(invalid(
                            "merge request diff version changed; refresh diff refs",
                        ));
                    }
                    let mut pos =
                        serde_json::to_value(position).map_err(|_| HandError::InvalidResponse)?;
                    pos["position_type"] = json!("text");
                    p["position"] = pos;
                }
                let r = api
                    .call(
                        Method::POST,
                        &[
                            Literal("merge_requests"),
                            Literal(&v.iid.to_string()),
                            Literal("discussions"),
                        ],
                        &[],
                        Some(&p),
                    )
                    .await?;
                Ok(review(&project, v.iid, "discussion", r.body))
            }
            ReviewOperation::GitLabReplyToReviewThread(v) => {
                if v.iid < 1 {
                    return Err(invalid("merge request iid must be positive"));
                }
                let r = api
                    .call(
                        Method::POST,
                        &[
                            Literal("merge_requests"),
                            Literal(&v.iid.to_string()),
                            Literal("discussions"),
                            Opaque(&v.thread_id),
                            Literal("notes"),
                        ],
                        &[],
                        Some(&comment_payload(v.body)?),
                    )
                    .await?;
                Ok(review(&project, v.iid, "note", r.body))
            }
            ReviewOperation::GitLabUpdateReviewComment(v) => {
                if v.iid < 1 {
                    return Err(invalid("merge request iid must be positive"));
                }
                let r = api
                    .call(
                        Method::PUT,
                        &[
                            Literal("merge_requests"),
                            Literal(&v.iid.to_string()),
                            Literal("discussions"),
                            Opaque(&v.thread_id),
                            Literal("notes"),
                            Literal(&v.comment_id.to_string()),
                        ],
                        &[],
                        Some(&comment_payload(v.body)?),
                    )
                    .await?;
                Ok(review(&project, v.iid, "note", r.body))
            }
            ReviewOperation::GitLabListReviewers(v) => {
                if v.iid < 1 {
                    return Err(invalid("merge request iid must be positive"));
                }
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("merge_requests"),
                            Literal(&v.iid.to_string()),
                            Literal("reviewers"),
                        ],
                        &[],
                        None,
                    )
                    .await?;
                Ok(review(&project, v.iid, "reviewers", r.body))
            }
            ReviewOperation::GitLabSetReviewers(v) => {
                if v.iid < 1 || v.reviewer_ids.iter().any(|id| *id < 1) {
                    return Err(invalid("reviewer ids and iid must be positive"));
                }
                let r = api
                    .call(
                        Method::PUT,
                        &[Literal("merge_requests"), Literal(&v.iid.to_string())],
                        &[],
                        Some(&json!({"reviewer_ids":v.reviewer_ids})),
                    )
                    .await?;
                Ok(review(&project, v.iid, "merge_request", r.body))
            }
            ReviewOperation::GitLabRequestReviewChanges(v) => {
                let mr = api.mr(v.iid).await?;
                if v.expected_head_sha.is_empty() || mr["sha"] != v.expected_head_sha {
                    return Err(invalid(
                        "merge request head changed or expected SHA is missing",
                    ));
                }
                self.review_graphql(
                    &api,
                    account.as_ref().ok_or(HandError::Forbidden)?,
                    v.iid,
                    "mergeRequestRequestChanges",
                    "MergeRequestRequestChangesInput",
                    json!({}),
                )
                .await
            }
            ReviewOperation::GitLabSetMergeRequestDraft(v) => {
                self.review_graphql(
                    &api,
                    account.as_ref().ok_or(HandError::Forbidden)?,
                    v.iid,
                    "mergeRequestSetDraft",
                    "MergeRequestSetDraftInput",
                    json!({"draft":v.draft}),
                )
                .await
            }
            _ => Err(invalid("unknown GitLab review operation")),
        }?;
        Ok(api.client.annotate(result))
    }
}
