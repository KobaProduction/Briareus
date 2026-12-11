use super::*;

fn pull_listing(repository: &str, body: &Value, page: i64) -> Result<Value, HandError> {
    let pulls = arr(body)?
        .iter()
        .filter(|item| item.is_object())
        .map(compact)
        .collect::<Vec<_>>();
    Ok(json!({"repository":repository,"pull_requests":pulls,"page":page}))
}

fn pull_file(item: &Value) -> Value {
    json!({"filename":text(&item["filename"]),"status":text(&item["status"]),
        "additions":num(&item["additions"]),"deletions":num(&item["deletions"]),"patch":item["patch"]})
}
impl Api<'_> {
    pub(super) async fn list_pulls(
        &self,
        v: review::GitHubListPullRequests,
    ) -> Result<Value, HandError> {
        if !matches!(v.state.as_str(), "open" | "closed" | "all") {
            return Err(invalid("state must be open, closed, or all"));
        }
        let per_page = v.per_page.clamp(1, 100).to_string();
        let page = v.page.max(1).to_string();
        let response = self
            .call(
                Method::GET,
                &[Literal("pulls")],
                &[
                    ("state", &v.state),
                    ("per_page", &per_page),
                    ("page", &page),
                ],
                None,
            )
            .await?;
        pull_listing(&self.repository(), &response.body, v.page)
    }

    pub(super) async fn get_pull(
        &self,
        v: review::GitHubGetPullRequest,
    ) -> Result<Value, HandError> {
        let data = self.pull(v.number).await?;
        let mut projection = compact(&data);
        projection["body"] = json!(text(&data["body"]));
        projection["mergeable"] = data["mergeable"].clone();
        projection["mergeable_state"] = json!(text(&data["mergeable_state"]));
        let mut result = json!({"repository":self.repository(),"pull_request":projection});
        if flag(&data["merged"]) {
            result["branch_cleanup_reminder"] = json!(branch_cleanup_reminder(
                text(&data["head"]["ref"]),
                text(&data["base"]["ref"]),
                true,
            ));
        }
        Ok(result)
    }

    pub(super) async fn create_pull(
        &self,
        v: review::GitHubCreatePullRequest,
    ) -> Result<Value, HandError> {
        if v.head.contains(':') || v.base.contains(':') || v.head == v.base {
            return Err(invalid(
                "cross-repository or identical pull request branches are not allowed",
            ));
        }
        let payload = json!({"title":v.title,"head":v.head,"base":v.base,
            "body":v.body,"draft":v.draft});
        let body = object(
            self.call(Method::POST, &[Literal("pulls")], &[], Some(&payload))
                .await?
                .body,
        )?;
        Ok(
            json!({"repository":self.repository(),"pull_request":compact(&body),
            "branch_cleanup_reminder":branch_cleanup_reminder(&v.head,&v.base,false)}),
        )
    }

    pub(super) async fn update_pull(
        &self,
        v: review::GitHubUpdatePullRequest,
    ) -> Result<Value, HandError> {
        if v.base.as_deref().is_some_and(|base| base.contains(':'))
            || v.state
                .as_deref()
                .is_some_and(|state| !matches!(state, "open" | "closed"))
        {
            return Err(invalid(
                "invalid pull request state or cross-repository base",
            ));
        }
        let payload = optional_fields(json!({
            "title":v.title,"body":v.body,"state":v.state,"base":v.base
        }))?;
        let body = self
            .pull_object(Method::PATCH, v.number, &[], &payload)
            .await?;
        Ok(json!({"repository":self.repository(),"pull_request":compact(&body)}))
    }

    pub(super) async fn pull_files(&self, v: review::GitHubPullFiles) -> Result<Value, HandError> {
        let response = self
            .pull_get(v.number, &[Literal("files")], &[("per_page", "100")])
            .await?;
        let files = arr(&response.body)?
            .iter()
            .filter(|item| item.is_object())
            .map(pull_file)
            .collect::<Vec<_>>();
        Ok(json!({"repository":self.repository(),"number":v.number,"files":files}))
    }
}
