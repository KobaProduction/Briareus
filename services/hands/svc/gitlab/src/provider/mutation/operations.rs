use super::*;

fn tag_payload(v: &mutation::CreateTag) -> (Value, bool) {
    let annotated = v.message.as_ref().is_some_and(|s| !s.is_empty());
    let mut payload = json!({"tag_name":v.tag,"ref":v.target_ref});
    if annotated {
        payload["message"] = json!(v.message);
    }
    (payload, annotated)
}

fn confirmed_tag(
    v: &mutation::CreateTag,
    data: &Value,
    annotated: bool,
    project: &str,
) -> Result<Value, HandError> {
    let sha = data["commit"]["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(HandError::InvalidResponse)?;
    if data["name"] != v.tag {
        return Err(HandError::InvalidResponse);
    }
    Ok(json!({"repository":project,"tag":v.tag,"target_sha":sha,"annotated":annotated}))
}

fn put_file_payload(v: &mutation::GitLabPutFile, branch: &str) -> Result<Value, HandError> {
    let mut payload = json!({"branch":branch,"content":v.content,
        "commit_message":v.commit_message});
    if matches!(v.encoding, FileEncoding::Base64) {
        encode_content(&v.content, v.encoding)?;
        payload["encoding"] = json!("base64");
    }
    if !v.last_commit_id.is_empty() {
        payload["last_commit_id"] = json!(v.last_commit_id);
    }
    Ok(payload)
}

fn delete_file_payload(v: &mutation::GitLabDeleteFile, branch: &str) -> Value {
    let mut payload = json!({"branch":branch,"commit_message":v.commit_message});
    if !v.last_commit_id.is_empty() {
        payload["last_commit_id"] = json!(v.last_commit_id);
    }
    payload
}

fn commit_actions_payload(
    v: &mutation::GitLabCommitActions,
    branch: &str,
) -> Result<Value, HandError> {
    if v.actions.is_empty() {
        return Err(HandError::Invalid("actions must not be empty".into()));
    }
    for action in &v.actions {
        action.validate()?;
    }
    let mut payload = json!({"branch":branch,"commit_message":v.commit_message,
        "actions":v.actions});
    if !v.start_branch.is_empty() {
        payload["start_branch"] = json!(v.start_branch);
    }
    Ok(payload)
}

fn validate_rebase<'a>(
    mr: &'a Value,
    v: &mutation::GitLabRebaseMergeRequest,
) -> Result<&'a str, HandError> {
    if v.expected_head_sha.is_empty() || mr["sha"] != v.expected_head_sha {
        return Err(HandError::Invalid(
            "merge request head changed or expected SHA is missing".into(),
        ));
    }
    if mr["source_project_id"].as_u64().unwrap_or_default() == 0
        || mr["source_project_id"] != mr["target_project_id"]
    {
        return Err(HandError::Invalid(
            "cross-project rebase is not supported".into(),
        ));
    }
    Ok(mr["source_branch"].as_str().unwrap_or_default())
}

fn file_operation(method: &Method) -> &'static str {
    if *method == Method::POST {
        "create"
    } else {
        "update"
    }
}

impl MutationContext<'_, '_> {
    fn deleted_file(&self, v: &mutation::GitLabDeleteFile, branch: &str, body: Value) -> Value {
        json!({"profile_id":self.api.client.account_id,"project":self.project,
            "path":v.path,"branch":branch,"result":body})
    }
}
impl MutationContext<'_, '_> {
    fn branch<'a>(&self, branch: &'a str) -> Result<&'a str, HandError> {
        require_branch(branch, &self.provider.protected_branches)
    }

    async fn file_method(
        &self,
        segments: &[briareus_hand_core::http::ApiSegment<'_>],
        branch: &str,
    ) -> Result<Method, HandError> {
        let http = self
            .api
            .client
            .authenticated
            .as_ref()
            .ok_or(HandError::Forbidden)?;
        match http
            .json_response(Method::GET, segments, &[("ref", branch)], None)
            .await
        {
            Ok(_) => Ok(Method::PUT),
            Err(HandError::UpstreamStatus(404)) => Ok(Method::POST),
            Err(error) => Err(error),
        }
    }

    fn file_segments<'a>(&'a self, path: &'a str) -> [briareus_hand_core::http::ApiSegment<'a>; 5] {
        [
            Literal("projects"),
            Opaque(self.project.trim()),
            Literal("repository"),
            Literal("files"),
            Opaque(path),
        ]
    }

    async fn upsert_file(
        &self,
        path: &str,
        branch: &str,
        payload: &Value,
    ) -> Result<(briareus_hand_core::http::JsonResponse, &'static str), HandError> {
        let segments = self.file_segments(path);
        let method = self.file_method(&segments, branch).await?;
        let http = self
            .api
            .client
            .authenticated
            .as_ref()
            .ok_or(HandError::Forbidden)?;
        let response = http
            .json_response(method.clone(), &segments, &[], Some(payload))
            .await?;
        Ok((response, file_operation(&method)))
    }
}
impl MutationContext<'_, '_> {
    async fn create_branch(&self, v: mutation::CreateBranch) -> Result<Value, HandError> {
        let branch = require_branch(&v.branch, &self.provider.protected_branches)?;
        let r = self
            .api
            .call(
                Method::POST,
                &[Literal("repository"), Literal("branches")],
                &[("branch", branch), ("ref", &v.from_branch)],
                None,
            )
            .await?;
        Ok(json!({"profile_id":self.api.client.account_id,"project":self.project,"branch":r.body}))
    }

    async fn delete_branch(&self, v: mutation::DeleteBranch) -> Result<Value, HandError> {
        let branch = require_branch(&v.branch, &self.provider.protected_branches)?;
        let r = self
            .api
            .call(
                Method::DELETE,
                &[Literal("repository"), Literal("branches"), Opaque(branch)],
                &[],
                None,
            )
            .await?;
        Ok(
            json!({"profile_id":self.api.client.account_id,"project":self.project,"branch":branch,"status":r.status,"deleted":true}),
        )
    }

    async fn create_tag(&self, v: mutation::CreateTag) -> Result<Value, HandError> {
        let (payload, annotated) = tag_payload(&v);
        let response = self
            .api
            .call(
                Method::POST,
                &[Literal("repository"), Literal("tags")],
                &[],
                Some(&payload),
            )
            .await?;
        confirmed_tag(&v, &response.body, annotated, self.project)
    }

    async fn delete_tag(&self, v: mutation::DeleteTag) -> Result<Value, HandError> {
        let r = self
            .api
            .call(
                Method::DELETE,
                &[Literal("repository"), Literal("tags"), Opaque(&v.tag)],
                &[],
                None,
            )
            .await?;
        Ok(json!({"repository":self.project,"tag":v.tag,"deleted":true,"status":r.status}))
    }

    async fn git_lab_put_file(&self, v: mutation::GitLabPutFile) -> Result<Value, HandError> {
        let branch = self.branch(&v.branch)?;
        let path = v.path.trim_matches('/');
        let payload = put_file_payload(&v, branch)?;
        let (response, operation) = self.upsert_file(path, branch, &payload).await?;
        Ok(
            json!({"profile_id":self.api.client.account_id,"project":self.project,
        "path":v.path,"branch":branch,"operation":operation,"result":response.body}),
        )
    }

    async fn git_lab_delete_file(&self, v: mutation::GitLabDeleteFile) -> Result<Value, HandError> {
        let branch = self.branch(&v.branch)?;
        let payload = delete_file_payload(&v, branch);
        let response = self
            .api
            .call(
                Method::DELETE,
                &[
                    Literal("repository"),
                    Literal("files"),
                    Opaque(v.path.trim_matches('/')),
                ],
                &[],
                Some(&payload),
            )
            .await?;
        Ok(self.deleted_file(&v, branch, response.body))
    }

    async fn git_lab_commit_actions(
        &self,
        v: mutation::GitLabCommitActions,
    ) -> Result<Value, HandError> {
        let branch = self.branch(&v.branch)?;
        let payload = commit_actions_payload(&v, branch)?;
        let response = self
            .api
            .call(
                Method::POST,
                &[Literal("repository"), Literal("commits")],
                &[],
                Some(&payload),
            )
            .await?;
        Ok(
            json!({"profile_id":self.api.client.account_id,"project":self.project,
        "branch":branch,"commit":response.body}),
        )
    }

    async fn git_lab_rebase_merge_request(
        &self,
        v: mutation::GitLabRebaseMergeRequest,
    ) -> Result<Value, HandError> {
        let mr = self.api.mr(v.iid).await?;
        let source = validate_rebase(&mr, &v)?;
        self.branch(source)?;
        let response = self
            .api
            .call(
                Method::PUT,
                &[
                    Literal("merge_requests"),
                    Literal(&v.iid.to_string()),
                    Literal("rebase"),
                ],
                &[],
                None,
            )
            .await?;
        Ok(json!({"project":self.project,"iid":v.iid,"rebase":response.body}))
    }
    pub(super) async fn execute(&self, operation: MutationOperation) -> Result<Value, HandError> {
        match operation {
            MutationOperation::CreateBranch(v) => self.create_branch(v).await,
            MutationOperation::DeleteBranch(v) => self.delete_branch(v).await,
            MutationOperation::CreateTag(v) => self.create_tag(v).await,
            MutationOperation::DeleteTag(v) => self.delete_tag(v).await,
            MutationOperation::GitLabPutFile(v) => self.git_lab_put_file(v).await,
            MutationOperation::GitLabDeleteFile(v) => self.git_lab_delete_file(v).await,
            MutationOperation::GitLabCommitActions(v) => self.git_lab_commit_actions(v).await,
            MutationOperation::GitLabRebaseMergeRequest(v) => {
                self.git_lab_rebase_merge_request(v).await
            }
            _ => Err(HandError::Invalid("unknown GitLab source mutation".into())),
        }
    }
}

#[cfg(test)]
mod mutation_contracts {
    use super::*;

    fn rebase_input() -> mutation::GitLabRebaseMergeRequest {
        mutation::GitLabRebaseMergeRequest {
            account_id: "a".into(),
            project: "team/repo".into(),
            iid: 3,
            expected_head_sha: "abc".into(),
        }
    }

    #[test]
    fn rebase_rejects_stale_and_cross_project() {
        let v = rebase_input();
        assert!(
            validate_rebase(
                &json!({"sha":"old","source_project_id":7,"target_project_id":7}),
                &v,
            )
            .is_err()
        );
        assert!(
            validate_rebase(
                &json!({"sha":"abc","source_project_id":8,"target_project_id":7}),
                &v,
            )
            .is_err()
        );
    }

    #[test]
    fn rebase_requires_current_sha_and_single_project() {
        let v = rebase_input();
        let same = json!({"sha":"abc","source_project_id":7,
            "target_project_id":7,"source_branch":"feature"});
        assert_eq!(validate_rebase(&same, &v).unwrap(), "feature");
    }
}
