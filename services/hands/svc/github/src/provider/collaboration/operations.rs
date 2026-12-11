use super::*;

fn issue_list(data: &Value) -> Result<Vec<Value>, HandError> {
    Ok(data
        .as_array()
        .ok_or(HandError::InvalidResponse)?
        .iter()
        .filter(|item| item.is_object() && item.get("pull_request").is_none())
        .map(compact_issue)
        .collect())
}

fn conversation_comment(item: &Value) -> Value {
    json!({"id":item["id"].as_i64().unwrap_or_default(),
        "user":text(&item["user"]["login"]),"body":text(&item["body"]),
        "created_at":text(&item["created_at"]),"updated_at":text(&item["updated_at"]),
        "html_url":text(&item["html_url"])})
}

fn conversation_page(
    repository: &str,
    request: &collaboration::GitHubListConversationComments,
    items: &[Value],
) -> Value {
    let comments = items
        .iter()
        .filter(|item| item.is_object())
        .map(conversation_comment)
        .collect::<Vec<_>>();
    let next = items.len() as i64 == request.per_page;
    json!({"repository":repository,"number":request.number,"comments":comments,
        "page":request.page,"per_page":request.per_page,
        "returned_count":comments.len(),"has_next_page":next,
        "next_page":if next{request.page.checked_add(1)}else{None}})
}

impl Api<'_> {}
impl Api<'_> {
    async fn collab_call(
        &self,
        method: Method,
        segments: Vec<String>,
        query: Vec<(String, String)>,
        payload: Option<Value>,
    ) -> Result<Value, HandError> {
        let mut path = vec![Literal("repos"), Literal(self.owner), Literal(self.repo)];
        path.extend(segments.iter().map(|segment| Literal(segment)));
        let query: Vec<_> = query
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        Ok(self
            .http
            .json_response(method, &path, &query, payload.as_ref())
            .await?
            .body)
    }
    async fn git_hub_list_issues(
        &self,
        repository: &str,
        v: collaboration::GitHubListIssues,
    ) -> Result<Value, HandError> {
        if !matches!(v.state.as_str(), "open" | "closed" | "all") {
            return Err(HandError::Invalid(
                "state must be open, closed, or all".into(),
            ));
        }
        let response = self
            .collab_call(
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
        Ok(json!({"repository":repository,"issues":issue_list(&response)?,"page":v.page}))
    }

    async fn get_issue(
        &self,
        repository: &str,
        v: collaboration::GetIssue,
    ) -> Result<Value, HandError> {
        let empty = Vec::new();
        let data = self
            .collab_call(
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

    async fn create_issue(
        &self,
        repository: &str,
        v: collaboration::CreateIssue,
    ) -> Result<Value, HandError> {
        let empty = Vec::new();
        let payload = issue_payload(
            Provider::GitHub,
            Some(v.title),
            Some(v.body),
            None,
            v.labels,
        )?;
        let data = self
            .collab_call(Method::POST, vec!["issues".into()], empty, Some(payload))
            .await?;
        issue_result(repository, data)
    }

    async fn update_issue(
        &self,
        repository: &str,
        v: collaboration::UpdateIssue,
    ) -> Result<Value, HandError> {
        let empty = Vec::new();
        let payload = issue_payload(Provider::GitHub, v.title, v.body, v.state, v.labels)?;
        let data = self
            .collab_call(
                Method::PATCH,
                vec!["issues".into(), v.number.to_string()],
                empty,
                Some(payload),
            )
            .await?;
        issue_result(repository, data)
    }

    async fn git_hub_add_issue_comment(
        &self,
        repository: &str,
        v: collaboration::GitHubAddIssueComment,
    ) -> Result<Value, HandError> {
        let empty = Vec::new();
        let data = self
            .collab_call(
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

    fn updated_issue_comment(repository: &str, data: &Value) -> Result<Value, HandError> {
        if !data.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(json!({"repository":repository,
        "comment_id":data["id"].as_i64().unwrap_or_default(),
        "html_url":text(&data["html_url"]),"body":text(&data["body"]),
        "updated":true}))
    }

    async fn git_hub_update_issue_comment(
        &self,
        repository: &str,
        v: collaboration::GitHubUpdateIssueComment,
    ) -> Result<Value, HandError> {
        if v.comment_id <= 0 {
            return Err(HandError::Invalid(
                "comment_id must be a positive integer".into(),
            ));
        }
        let data = self
            .collab_call(
                Method::PATCH,
                vec!["issues".into(), "comments".into(), v.comment_id.to_string()],
                Vec::new(),
                Some(comment_payload(v.body)?),
            )
            .await?;
        Self::updated_issue_comment(repository, &data)
    }

    async fn git_hub_delete_issue_comment(
        &self,
        repository: &str,
        v: collaboration::GitHubDeleteIssueComment,
    ) -> Result<Value, HandError> {
        let empty = Vec::new();
        require_comment_deletion(v.comment_id, v.confirm)?;
        self.collab_call(
            Method::DELETE,
            vec!["issues".into(), "comments".into(), v.comment_id.to_string()],
            empty,
            None,
        )
        .await?;
        Ok(json!({"repository":repository,"comment_id":v.comment_id,"deleted":true}))
    }

    async fn git_hub_list_conversation_comments(
        &self,
        repository: &str,
        v: collaboration::GitHubListConversationComments,
    ) -> Result<Value, HandError> {
        require_page(v.page, v.per_page)?;
        let data = self
            .collab_call(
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
        Ok(conversation_page(repository, &v, items))
    }

    async fn execute_issue(
        &self,
        repository: &str,
        operation: Collaboration,
    ) -> Result<Value, HandError> {
        match operation {
            Collaboration::GitHubListIssues(v) => self.git_hub_list_issues(repository, v).await,
            Collaboration::GetIssue(v) => self.get_issue(repository, v).await,
            Collaboration::CreateIssue(v) => self.create_issue(repository, v).await,
            Collaboration::UpdateIssue(v) => self.update_issue(repository, v).await,
            _ => Err(HandError::Invalid(
                "unknown GitHub collaboration operation".into(),
            )),
        }
    }

    async fn execute_comment(
        &self,
        repository: &str,
        operation: Collaboration,
    ) -> Result<Value, HandError> {
        match operation {
            Collaboration::GitHubAddIssueComment(v) => {
                self.git_hub_add_issue_comment(repository, v).await
            }
            Collaboration::GitHubUpdateIssueComment(v) => {
                self.git_hub_update_issue_comment(repository, v).await
            }
            Collaboration::GitHubDeleteIssueComment(v) => {
                self.git_hub_delete_issue_comment(repository, v).await
            }
            Collaboration::GitHubListConversationComments(v) => {
                self.git_hub_list_conversation_comments(repository, v).await
            }
            _ => Err(HandError::Invalid(
                "unknown GitHub collaboration operation".into(),
            )),
        }
    }

    pub(super) async fn execute_collaboration(
        &self,
        repository: &str,
        operation: Collaboration,
    ) -> Result<Value, HandError> {
        match operation {
            Collaboration::GitHubListIssues(_)
            | Collaboration::GetIssue(_)
            | Collaboration::CreateIssue(_)
            | Collaboration::UpdateIssue(_) => self.execute_issue(repository, operation).await,
            operation => self.execute_comment(repository, operation).await,
        }
    }
}
