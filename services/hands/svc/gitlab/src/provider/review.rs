use super::{GitLab, ci::Api, read::ReadClient};
use briareus_git::{
    collaboration::{comment_payload, require_page},
    read::selected_account,
    review::{
        DiffPosition, GitLabCreateMergeRequest, GitLabCreateReviewThread, GitLabGetMergeRequest,
        GitLabGetMergeRequestApprovals, GitLabListMergeRequestDiffs, GitLabListMergeRequests,
        GitLabListReviewers, GitLabMergeMergeRequest, GitLabReplyToReviewThread,
        GitLabRequestReviewChanges, GitLabSetMergeRequestApproval, GitLabSetMergeRequestDraft,
        GitLabSetReviewers, GitLabUpdateMergeRequest, GitLabUpdateReviewComment, ListReviewThreads,
        ReviewOperation, SetReviewThreadResolved, branch_cleanup_reminder, optional_fields,
        validate_thread,
    },
};
use briareus_hand_core::{
    AccountDirectory, HandError, ResolvedAccount,
    http::{
        ApiSegment,
        ApiSegment::{Literal, Opaque},
        JsonResponse,
    },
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

fn merge_payload(v: &GitLabMergeMergeRequest) -> Value {
    let mut payload = json!({"merge_when_pipeline_succeeds":v.merge_when_pipeline_succeeds});
    if !v.sha.is_empty() {
        payload["sha"] = json!(v.sha);
    }
    if let Some(squash) = v.squash {
        payload["squash"] = json!(squash);
    }
    if let Some(remove) = v.should_remove_source_branch {
        payload["should_remove_source_branch"] = json!(remove);
    }
    if !v.merge_commit_message.is_empty() {
        payload["merge_commit_message"] = json!(v.merge_commit_message);
    }
    if !v.squash_commit_message.is_empty() {
        payload["squash_commit_message"] = json!(v.squash_commit_message);
    }
    payload
}

fn approval_payload(v: &GitLabSetMergeRequestApproval) -> Result<Option<Value>, HandError> {
    if v.iid < 1
        || (v.approved && v.expected_head_sha.trim().is_empty())
        || (!v.approved && !v.expected_head_sha.is_empty())
    {
        return Err(invalid(
            "approval requires expected head SHA; unapprove does not support SHA",
        ));
    }
    Ok(v.approved.then(|| json!({"sha":v.expected_head_sha})))
}

impl Api<'_> {
    fn review_result(&self, data: Value) -> Value {
        json!({"profile_id":self.client.account_id,"project":self.project,"merge_request":data})
    }

    async fn merge_request(&self, v: GitLabMergeMergeRequest) -> Result<Value, HandError> {
        let payload = merge_payload(&v);
        let response = self
            .mr_write(Method::PUT, v.iid, &[Literal("merge")], &payload)
            .await?;
        let body = response.body;
        let reminder = branch_cleanup_reminder(
            text(&body["source_branch"]),
            text(&body["target_branch"]),
            body["state"] == "merged",
        );
        let mut data = self.review_result(body);
        data["branch_cleanup_reminder"] = json!(reminder);
        Ok(data)
    }

    async fn approval_state(&self, iid: i64) -> Result<Value, HandError> {
        Ok(self
            .call(
                Method::GET,
                &[
                    Literal("merge_requests"),
                    Literal(&iid.to_string()),
                    Literal("approval_state"),
                ],
                &[],
                None,
            )
            .await?
            .body)
    }

    async fn get_approvals(&self, v: GitLabGetMergeRequestApprovals) -> Result<Value, HandError> {
        if v.iid < 1 {
            return Err(invalid("merge request iid must be positive"));
        }
        let response = self.mr_get(v.iid, &[Literal("approvals")], &[]).await?;
        let mut data = review(self.project, v.iid, "approvals", response.body);
        if v.include_rules {
            data["approval_state"] = self.approval_state(v.iid).await?;
        }
        Ok(data)
    }

    async fn set_approval(&self, v: GitLabSetMergeRequestApproval) -> Result<Value, HandError> {
        let payload = approval_payload(&v)?;
        let response = self
            .call(
                Method::POST,
                &[
                    Literal("merge_requests"),
                    Literal(&v.iid.to_string()),
                    Literal(if v.approved { "approve" } else { "unapprove" }),
                ],
                &[],
                payload.as_ref(),
            )
            .await?;
        Ok(review(self.project, v.iid, "approval", response.body))
    }
}

fn review_page(cursor: Option<&str>) -> Result<&str, HandError> {
    let page = cursor.unwrap_or("1");
    if page.is_empty()
        || !page.bytes().all(|byte| byte.is_ascii_digit())
        || !page.parse::<u64>().is_ok_and(|number| number > 0)
    {
        return Err(invalid(
            "GitLab review cursor must be a positive page token",
        ));
    }
    Ok(page)
}

impl Api<'_> {
    async fn review_threads(&self, v: ListReviewThreads) -> Result<Value, HandError> {
        if v.number < 1 {
            return Err(invalid("review request number must be positive"));
        }
        require_page(1, v.per_page)?;
        let page = review_page(v.cursor.as_deref())?;
        let per_page = v.per_page.to_string();
        let response = self
            .mr_get(
                v.number,
                &[Literal("discussions")],
                &[("page", page), ("per_page", &per_page)],
            )
            .await?;
        arr(&response.body)?;
        let mut data = review(self.project, v.number, "threads", response.body);
        data["next_cursor"] = json!((!response.next_page.is_empty()).then_some(response.next_page));
        Ok(data)
    }

    async fn resolve_thread(&self, v: SetReviewThreadResolved) -> Result<Value, HandError> {
        validate_thread(v.number, &v.thread_id)?;
        let response = self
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
        Ok(review(self.project, v.number, "discussion", response.body))
    }

    async fn checked_position(&self, iid: i64, position: DiffPosition) -> Result<Value, HandError> {
        position.validate()?;
        let mr = self.mr(iid).await?;
        let refs = &mr["diff_refs"];
        if refs["base_sha"] != position.base_sha
            || refs["start_sha"] != position.start_sha
            || refs["head_sha"] != position.head_sha
        {
            return Err(invalid(
                "merge request diff version changed; refresh diff refs",
            ));
        }
        let mut value = serde_json::to_value(position).map_err(|_| HandError::InvalidResponse)?;
        value["position_type"] = json!("text");
        Ok(value)
    }

    async fn create_thread(&self, v: GitLabCreateReviewThread) -> Result<Value, HandError> {
        if v.iid < 1 {
            return Err(invalid("merge request iid must be positive"));
        }
        let mut payload = comment_payload(v.body)?;
        if let Some(position) = v.position {
            payload["position"] = self.checked_position(v.iid, position).await?;
        }
        let response = self
            .mr_write(Method::POST, v.iid, &[Literal("discussions")], &payload)
            .await?;
        Ok(review(self.project, v.iid, "discussion", response.body))
    }

    async fn reply_thread(&self, v: GitLabReplyToReviewThread) -> Result<Value, HandError> {
        if v.iid < 1 {
            return Err(invalid("merge request iid must be positive"));
        }
        let payload = comment_payload(v.body)?;
        let response = self
            .mr_write(
                Method::POST,
                v.iid,
                &[
                    Literal("discussions"),
                    Opaque(&v.thread_id),
                    Literal("notes"),
                ],
                &payload,
            )
            .await?;
        Ok(review(self.project, v.iid, "note", response.body))
    }

    async fn update_thread_comment(
        &self,
        v: GitLabUpdateReviewComment,
    ) -> Result<Value, HandError> {
        if v.iid < 1 {
            return Err(invalid("merge request iid must be positive"));
        }
        let payload = comment_payload(v.body)?;
        let response = self
            .mr_write(
                Method::PUT,
                v.iid,
                &[
                    Literal("discussions"),
                    Opaque(&v.thread_id),
                    Literal("notes"),
                    Literal(&v.comment_id.to_string()),
                ],
                &payload,
            )
            .await?;
        Ok(review(self.project, v.iid, "note", response.body))
    }

    async fn list_reviewers(&self, v: GitLabListReviewers) -> Result<Value, HandError> {
        if v.iid < 1 {
            return Err(invalid("merge request iid must be positive"));
        }
        let response = self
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
        Ok(review(self.project, v.iid, "reviewers", response.body))
    }

    async fn set_reviewers(&self, v: GitLabSetReviewers) -> Result<Value, HandError> {
        if v.iid < 1 || v.reviewer_ids.iter().any(|id| *id < 1) {
            return Err(invalid("reviewer ids and iid must be positive"));
        }
        let payload = json!({"reviewer_ids":v.reviewer_ids});
        let response = self
            .call(
                Method::PUT,
                &[Literal("merge_requests"), Literal(&v.iid.to_string())],
                &[],
                Some(&payload),
            )
            .await?;
        Ok(review(self.project, v.iid, "merge_request", response.body))
    }
}

fn merge_list_query<'a>(
    v: &'a GitLabListMergeRequests,
    page: &'a str,
    per_page: &'a str,
) -> Vec<(&'static str, &'a str)> {
    let mut query = vec![("page", page), ("per_page", per_page)];
    for (name, value) in [
        ("state", &v.state),
        ("source_branch", &v.source_branch),
        ("target_branch", &v.target_branch),
    ] {
        if !value.is_empty() {
            query.push((name, value));
        }
    }
    query
}

fn create_merge_payload(v: &GitLabCreateMergeRequest) -> Value {
    json!({
        "source_branch":v.source_branch,
        "target_branch":v.target_branch,
        "title":draft_title(v),
        "description":v.description,
        "remove_source_branch":v.remove_source_branch,
        "squash":v.squash
    })
}

fn draft_title(v: &GitLabCreateMergeRequest) -> String {
    let lower = v.title.to_lowercase();
    if v.draft && !lower.starts_with("draft:") && !lower.starts_with("wip:") {
        format!("Draft: {}", v.title)
    } else {
        v.title.clone()
    }
}

impl Api<'_> {
    async fn list_merge_requests(&self, v: GitLabListMergeRequests) -> Result<Value, HandError> {
        let page = v.page.to_string();
        let per_page = v.per_page.to_string();
        let query = merge_list_query(&v, &page, &per_page);
        let response = self
            .call(Method::GET, &[Literal("merge_requests")], &query, None)
            .await?;
        Ok(
            json!({"profile_id":self.client.account_id,"project":self.project,
            "merge_requests":arr(&response.body)?,"next_page":response.next_page}),
        )
    }

    async fn get_merge_request(&self, v: GitLabGetMergeRequest) -> Result<Value, HandError> {
        let response = self
            .mr_get(
                v.iid,
                &[],
                &[
                    ("include_diverged_commits_count", "true"),
                    ("include_rebase_in_progress", "true"),
                ],
            )
            .await?;
        Ok(self.with_merge_reminder(response.body))
    }

    async fn create_merge_request(&self, v: GitLabCreateMergeRequest) -> Result<Value, HandError> {
        let payload = create_merge_payload(&v);
        let response = self
            .call(
                Method::POST,
                &[Literal("merge_requests")],
                &[],
                Some(&payload),
            )
            .await?;
        let mut data = self.review_result(response.body);
        data["branch_cleanup_reminder"] = json!(branch_cleanup_reminder(
            &v.source_branch,
            &v.target_branch,
            false
        ));
        Ok(data)
    }

    async fn update_merge_request(&self, v: GitLabUpdateMergeRequest) -> Result<Value, HandError> {
        let payload = optional_fields(json!({
            "title":v.title,"description":v.description,"state_event":v.state_event,
            "target_branch":v.target_branch,"remove_source_branch":v.remove_source_branch,
            "squash":v.squash
        }))?;
        let response = self
            .call(
                Method::PUT,
                &[Literal("merge_requests"), Literal(&v.iid.to_string())],
                &[],
                Some(&payload),
            )
            .await?;
        Ok(self.review_result(response.body))
    }

    async fn list_merge_request_diffs(
        &self,
        v: GitLabListMergeRequestDiffs,
    ) -> Result<Value, HandError> {
        let response = self
            .mr_get(
                v.iid,
                &[Literal("diffs")],
                &[
                    ("page", &v.page.to_string()),
                    ("per_page", &v.per_page.to_string()),
                ],
            )
            .await?;
        Ok(
            json!({"profile_id":self.client.account_id,"project":self.project,
            "iid":v.iid,"diffs":arr(&response.body)?,"next_page":response.next_page}),
        )
    }
}

enum ReviewMutation {
    RequestChanges,
    Draft(bool),
}

impl ReviewMutation {
    fn contract(&self) -> (&'static str, &'static str) {
        match self {
            Self::RequestChanges => (
                "mergeRequestRequestChanges",
                "MergeRequestRequestChangesInput",
            ),
            Self::Draft(_) => ("mergeRequestSetDraft", "MergeRequestSetDraftInput"),
        }
    }

    fn fields(&self) -> Value {
        match self {
            Self::RequestChanges => json!({}),
            Self::Draft(draft) => json!({"draft":draft}),
        }
    }
}

fn mutation_query(operation: &str, input_type: &str) -> String {
    format!(
        "mutation Review($input: {input_type}!) {{ {operation}(input:$input) {{ errors mergeRequest {{ iid title draft }} }} }}"
    )
}

fn mutation_result(
    response: &Value,
    operation: &str,
    project: &str,
    id: i64,
) -> Result<Value, HandError> {
    let mutation = &response["data"][operation];
    let errors = |value: &Value| value.as_array().is_some_and(|items| !items.is_empty());
    if errors(&response["errors"])
        || errors(&mutation["errors"])
        || !mutation["mergeRequest"].is_object()
    {
        return Err(HandError::InvalidResponse);
    }
    Ok(review(
        project,
        id,
        "merge_request",
        mutation["mergeRequest"].clone(),
    ))
}

impl Api<'_> {
    async fn project_path(&self) -> Result<String, HandError> {
        let project = self.call(Method::GET, &[], &[], None).await?.body;
        project["path_with_namespace"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .ok_or(HandError::InvalidResponse)
    }
}

fn mutation_input(path: &str, id: i64, fields: Value) -> Result<Value, HandError> {
    let mut input = json!({"projectPath":path,"iid":id.to_string()});
    input
        .as_object_mut()
        .ok_or(HandError::InvalidResponse)?
        .extend(
            fields
                .as_object()
                .ok_or(HandError::InvalidResponse)?
                .clone(),
        );
    Ok(input)
}

impl Api<'_> {
    async fn execute_review(&self, operation: ReviewOperation) -> Result<Value, HandError> {
        match operation {
            ReviewOperation::GitLabListMergeRequests(v) => self.list_merge_requests(v).await,
            ReviewOperation::GitLabGetMergeRequest(v) => self.get_merge_request(v).await,
            ReviewOperation::GitLabCreateMergeRequest(v) => self.create_merge_request(v).await,
            ReviewOperation::GitLabUpdateMergeRequest(v) => self.update_merge_request(v).await,
            ReviewOperation::GitLabListMergeRequestDiffs(v) => {
                self.list_merge_request_diffs(v).await
            }
            ReviewOperation::GitLabMergeMergeRequest(v) => self.merge_request(v).await,
            ReviewOperation::GitLabGetMergeRequestApprovals(v) => self.get_approvals(v).await,
            ReviewOperation::GitLabSetMergeRequestApproval(v) => self.set_approval(v).await,
            operation => self.execute_discussion(operation).await,
        }
    }
}

impl Api<'_> {
    async fn mr_get(
        &self,
        iid: i64,
        suffix: &[ApiSegment<'_>],
        query: &[(&str, &str)],
    ) -> Result<JsonResponse, HandError> {
        let id = iid.to_string();
        let mut path = vec![Literal("merge_requests"), Literal(&id)];
        path.extend_from_slice(suffix);
        self.call(Method::GET, &path, query, None).await
    }

    async fn mr_write(
        &self,
        method: Method,
        iid: i64,
        suffix: &[ApiSegment<'_>],
        payload: &Value,
    ) -> Result<JsonResponse, HandError> {
        let id = iid.to_string();
        let mut path = vec![Literal("merge_requests"), Literal(&id)];
        path.extend_from_slice(suffix);
        self.call(method, &path, &[], Some(payload)).await
    }

    fn with_merge_reminder(&self, body: Value) -> Value {
        let merged = body["state"] == "merged";
        let reminder = branch_cleanup_reminder(
            text(&body["source_branch"]),
            text(&body["target_branch"]),
            merged,
        );
        let mut result = self.review_result(body);
        if merged {
            result["branch_cleanup_reminder"] = json!(reminder);
        }
        result
    }
}

impl Api<'_> {
    async fn execute_discussion(&self, operation: ReviewOperation) -> Result<Value, HandError> {
        match operation {
            ReviewOperation::ListReviewThreads(v) => self.review_threads(v).await,
            ReviewOperation::SetReviewThreadResolved(v) => self.resolve_thread(v).await,
            ReviewOperation::GitLabCreateReviewThread(v) => self.create_thread(v).await,
            ReviewOperation::GitLabReplyToReviewThread(v) => self.reply_thread(v).await,
            ReviewOperation::GitLabUpdateReviewComment(v) => self.update_thread_comment(v).await,
            ReviewOperation::GitLabListReviewers(v) => self.list_reviewers(v).await,
            ReviewOperation::GitLabSetReviewers(v) => self.set_reviewers(v).await,
            _ => Err(invalid("unknown GitLab review operation")),
        }
    }
}

fn job_token_review_allowed(operation: &ReviewOperation) -> bool {
    matches!(
        operation,
        ReviewOperation::GitLabListMergeRequests(_) | ReviewOperation::GitLabGetMergeRequest(_)
    )
}
impl GitLab {
    async fn review_graphql(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        id: i64,
        action: ReviewMutation,
    ) -> Result<Value, HandError> {
        if id < 1 {
            return Err(invalid("merge request iid must be positive"));
        }
        let path = api.project_path().await?;
        let (operation, input_type) = action.contract();
        let query = mutation_query(operation, input_type);
        let input = mutation_input(&path, id, action.fields())?;
        let payload = json!({"query":query,"variables":{"input":input}});
        let response = self
            .client_at(account, "api")?
            .json(Method::POST, &["graphql"], &[], Some(&payload))
            .await?;
        mutation_result(&response, operation, api.project, id)
    }

    async fn request_review_changes(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        v: GitLabRequestReviewChanges,
    ) -> Result<Value, HandError> {
        let mr = api.mr(v.iid).await?;
        if v.expected_head_sha.is_empty() || mr["sha"] != v.expected_head_sha {
            return Err(invalid(
                "merge request head changed or expected SHA is missing",
            ));
        }
        self.review_graphql(api, account, v.iid, ReviewMutation::RequestChanges)
            .await
    }

    async fn set_merge_request_draft(
        &self,
        api: &Api<'_>,
        account: &ResolvedAccount,
        v: GitLabSetMergeRequestDraft,
    ) -> Result<Value, HandError> {
        self.review_graphql(api, account, v.iid, ReviewMutation::Draft(v.draft))
            .await
    }

    async fn dispatch_review(
        &self,
        api: &Api<'_>,
        account: Option<&ResolvedAccount>,
        operation: ReviewOperation,
    ) -> Result<Value, HandError> {
        match operation {
            ReviewOperation::GitLabRequestReviewChanges(v) => {
                self.request_review_changes(api, account.ok_or(HandError::Forbidden)?, v)
                    .await
            }
            ReviewOperation::GitLabSetMergeRequestDraft(v) => {
                self.set_merge_request_draft(api, account.ok_or(HandError::Forbidden)?, v)
                    .await
            }
            operation => api.execute_review(operation).await,
        }
    }

    pub(super) async fn review_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReviewOperation,
    ) -> Result<Value, HandError> {
        let project = operation.repository().to_owned();
        let account = selected_account(directory, operation.account_id()).await?;
        super::require_job_operation(account.as_ref(), job_token_review_allowed(&operation))?;
        if !operation.is_read() && account.is_none() {
            return Err(HandError::Forbidden);
        }
        let api = Api {
            client: ReadClient::new(self, account.clone())?,
            project: &project,
        };
        let result = self
            .dispatch_review(&api, account.as_ref(), operation)
            .await?;
        Ok(api.client.annotate(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_payload_keeps_optional_controls_and_messages() {
        let v: GitLabMergeMergeRequest = serde_json::from_value(json!({
            "account_id":"a","project":"team/repo","iid":4,
            "sha":"abc","squash":false,"should_remove_source_branch":true,
            "merge_when_pipeline_succeeds":true,
            "merge_commit_message":"merge title","squash_commit_message":"squash title"
        }))
        .unwrap();
        assert_eq!(
            merge_payload(&v),
            json!({
                "merge_when_pipeline_succeeds":true,"sha":"abc","squash":false,
                "should_remove_source_branch":true,
                "merge_commit_message":"merge title","squash_commit_message":"squash title"
            })
        );
    }

    #[test]
    fn merge_payload_omits_unspecified_optional_controls() {
        let v: GitLabMergeMergeRequest = serde_json::from_value(json!({
            "account_id":"a","project":"team/repo","iid":4
        }))
        .unwrap();
        assert_eq!(
            merge_payload(&v),
            json!({"merge_when_pipeline_succeeds":false})
        );
    }

    #[test]
    fn review_page_rejects_non_positive_and_non_numeric_cursors() {
        assert_eq!(review_page(None).unwrap(), "1");
        assert_eq!(review_page(Some("002")).unwrap(), "002");
        for bad in ["", "0", "-2", "2x", " 3", "18446744073709551616"] {
            assert!(review_page(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn approval_requires_sha_only_for_approve() {
        for (approved, sha, ok) in [
            (true, "abc", true),
            (true, "  ", false),
            (false, "", true),
            (false, "abc", false),
        ] {
            let v: GitLabSetMergeRequestApproval = serde_json::from_value(json!({
                "account_id":"a","project":"team/repo","iid":4,
                "approved":approved,"expected_head_sha":sha
            }))
            .unwrap();
            assert_eq!(approval_payload(&v).is_ok(), ok);
        }
    }

    #[test]
    fn draft_title_does_not_duplicate_existing_prefix() {
        for (title, expected) in [
            ("proposal", "Draft: proposal"),
            ("Draft: existing", "Draft: existing"),
            ("WIP: existing", "WIP: existing"),
        ] {
            let v: GitLabCreateMergeRequest = serde_json::from_value(json!({
                "account_id":"a","project":"team/repo","source_branch":"feat",
                "target_branch":"main","title":title,"draft":true
            }))
            .unwrap();
            assert_eq!(draft_title(&v), expected);
        }
    }

    #[test]
    fn review_mutations_preserve_typed_graphql_contract() {
        let action = ReviewMutation::Draft(false);
        assert_eq!(
            action.contract(),
            ("mergeRequestSetDraft", "MergeRequestSetDraftInput")
        );
        assert_eq!(
            mutation_input("team/repo", 4, action.fields()).unwrap(),
            json!({"projectPath":"team/repo","iid":"4","draft":false})
        );
        let changes = ReviewMutation::RequestChanges;
        assert_eq!(
            changes.contract(),
            (
                "mergeRequestRequestChanges",
                "MergeRequestRequestChangesInput"
            )
        );
        assert_eq!(changes.fields(), json!({}));
    }
}
