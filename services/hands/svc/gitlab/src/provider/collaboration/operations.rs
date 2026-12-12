use super::*;

fn issue_query(v: &collaboration::GitLabListIssues) -> Vec<(String, String)> {
    let mut query = vec![
        ("page".into(), v.page.to_string()),
        ("per_page".into(), v.per_page.to_string()),
    ];
    if !v.state.is_empty() {
        query.push(("state".into(), v.state.clone()));
    }
    if !v.search.is_empty() {
        query.push(("search".into(), v.search.clone()));
    }
    query
}
impl Api<'_> {
    async fn collab_call(
        &self,
        method: Method,
        segments: Vec<String>,
        query: Vec<(String, String)>,
        payload: Option<Value>,
    ) -> Result<JsonResponse, HandError> {
        let mut path = vec![Literal("projects"), Opaque(self.project.trim())];
        path.extend(segments.iter().map(|segment| Literal(segment)));
        let query = query
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect::<Vec<_>>();
        if method == Method::GET {
            self.client.get(&path, &query).await
        } else {
            self.client
                .authenticated
                .as_ref()
                .ok_or(HandError::Forbidden)?
                .json_response(method, &path, &query, payload.as_ref())
                .await
        }
    }

    fn issue_result(&self, response: JsonResponse) -> Value {
        json!({"profile_id":self.client.account_id,"project":self.project,
            "issue":response.body})
    }

    fn note_result(&self, iid: i64, key: &str, response: JsonResponse) -> Value {
        let mut result = json!({"project":self.project,"iid":iid});
        result[key] = response.body;
        result
    }
    async fn git_lab_list_issues(
        &self,
        v: collaboration::GitLabListIssues,
    ) -> Result<Value, HandError> {
        let response = self
            .collab_call(Method::GET, vec!["issues".into()], issue_query(&v), None)
            .await?;
        if !response.body.is_array() {
            return Err(HandError::InvalidResponse);
        }
        Ok(
            json!({"profile_id":self.client.account_id,"project":self.project,
        "issues":response.body,"next_page":response.next_page}),
        )
    }

    async fn get_issue(&self, v: collaboration::GetIssue) -> Result<Value, HandError> {
        let empty = Vec::new();
        Ok(self.issue_result(
            self.collab_call(
                Method::GET,
                vec!["issues".into(), v.number.to_string()],
                empty,
                None,
            )
            .await?,
        ))
    }

    async fn create_issue(&self, v: collaboration::CreateIssue) -> Result<Value, HandError> {
        let empty = Vec::new();
        let payload = issue_payload(
            Provider::GitLab,
            Some(v.title),
            Some(v.body),
            None,
            v.labels.filter(|v| !v.is_empty()),
        )?;
        Ok(self.issue_result(
            self.collab_call(Method::POST, vec!["issues".into()], empty, Some(payload))
                .await?,
        ))
    }

    async fn update_issue(&self, v: collaboration::UpdateIssue) -> Result<Value, HandError> {
        let empty = Vec::new();
        let payload = issue_payload(Provider::GitLab, v.title, v.body, v.state, v.labels)?;
        Ok(self.issue_result(
            self.collab_call(
                Method::PUT,
                vec!["issues".into(), v.number.to_string()],
                empty,
                Some(payload),
            )
            .await?,
        ))
    }

    async fn git_lab_add_note(&self, v: collaboration::GitLabAddNote) -> Result<Value, HandError> {
        let empty = Vec::new();
        Ok(self.note_result(
            v.iid,
            "note",
            self.collab_call(
                Method::POST,
                notes(v.target, v.iid, None)?,
                empty,
                Some(comment_payload(v.body)?),
            )
            .await?,
        ))
    }

    async fn git_lab_list_notes(
        &self,
        v: collaboration::GitLabListNotes,
    ) -> Result<Value, HandError> {
        let r = self
            .collab_call(
                Method::GET,
                notes(v.target, v.iid, None)?,
                vec![
                    ("page".into(), v.page.to_string()),
                    ("per_page".into(), v.per_page.to_string()),
                ],
                None,
            )
            .await?;
        if !r.body.is_array() {
            return Err(HandError::InvalidResponse);
        }
        let next = r.next_page.clone();
        let mut result = self.note_result(v.iid, "notes", r);
        result["next_page"] = json!(next);
        Ok(result)
    }

    async fn git_lab_update_note(
        &self,
        v: collaboration::GitLabUpdateNote,
    ) -> Result<Value, HandError> {
        let empty = Vec::new();
        Ok(self.note_result(
            v.iid,
            "note",
            self.collab_call(
                Method::PUT,
                notes(v.target, v.iid, Some(v.note_id))?,
                empty,
                Some(comment_payload(v.body)?),
            )
            .await?,
        ))
    }

    async fn git_lab_delete_note(
        &self,
        v: collaboration::GitLabDeleteNote,
    ) -> Result<Value, HandError> {
        let empty = Vec::new();
        require_comment_deletion(v.note_id, v.confirm)?;
        let r = self
            .collab_call(
                Method::DELETE,
                notes(v.target, v.iid, Some(v.note_id))?,
                empty,
                None,
            )
            .await?;
        Ok(
            json!({"project":self.project,"iid":v.iid,"note_id":v.note_id,"deleted":true,"status":r.status}),
        )
    }
    pub(super) async fn execute_collaboration(
        &self,
        op: Collaboration,
    ) -> Result<Value, HandError> {
        match op {
            Collaboration::GitLabListIssues(v) => self.git_lab_list_issues(v).await,
            Collaboration::GetIssue(v) => self.get_issue(v).await,
            Collaboration::CreateIssue(v) => self.create_issue(v).await,
            Collaboration::UpdateIssue(v) => self.update_issue(v).await,
            Collaboration::GitLabAddNote(v) => self.git_lab_add_note(v).await,
            Collaboration::GitLabListNotes(v) => self.git_lab_list_notes(v).await,
            Collaboration::GitLabUpdateNote(v) => self.git_lab_update_note(v).await,
            Collaboration::GitLabDeleteNote(v) => self.git_lab_delete_note(v).await,
            _ => Err(HandError::Invalid(
                "unknown GitLab collaboration operation".into(),
            )),
        }
    }
}
