use super::*;

impl GitHub {
    async fn checked_merge_head(
        &self,
        api: &Api<'_>,
        v: &review::GitHubMergePullRequest,
    ) -> Result<(Value, String), HandError> {
        let repository = api.repository();
        let reviewed = self
            .required_reviews_for(api, &repository, v.number)
            .await?;
        let reviewed_sha = reviewed_head(&reviewed, v.expected_head_sha.as_deref())?;
        let pull = api.pull(v.number).await?;
        let sha = confirmed_head(
            &pull,
            &repository,
            reviewed_sha,
            v.expected_head_sha.as_deref(),
        )?
        .to_owned();
        self.required_checks_for(api, &repository, &sha).await?;
        Ok((pull, sha))
    }

    pub(super) async fn merge_pull(
        &self,
        api: &Api<'_>,
        v: review::GitHubMergePullRequest,
    ) -> Result<Value, HandError> {
        merge_method(&v.merge_method)?;
        let (pull, sha) = self.checked_merge_head(api, &v).await?;
        let payload = merge_payload(&v, &sha);
        let response = api
            .pull_object(Method::PUT, v.number, &[Literal("merge")], &payload)
            .await?;
        Ok(merge_result(&api.repository(), &v, &pull, &response, &sha))
    }
}

impl GitHub {
    async fn delegated_checks(
        &self,
        api: &Api<'_>,
        checks: &BTreeMap<String, Value>,
    ) -> Result<bool, HandError> {
        let required = &self.required_checks;
        if required.is_empty() || named_check_exists(required, checks) {
            return Ok(false);
        }
        let metadata = api.call(Method::GET, &[], &[], None).await?.body;
        let default = text(&metadata["default_branch"]);
        let baseline = if default.is_empty() {
            BTreeMap::new()
        } else {
            api.checks(default).await?
        };
        Ok(!named_check_exists(required, &baseline))
    }

    pub(super) async fn required_checks_for(
        &self,
        api: &Api<'_>,
        repository: &str,
        reference: &str,
    ) -> Result<Value, HandError> {
        let checks = api.checks(reference).await?;
        let required = &self.required_checks;
        if self.delegated_checks(api, &checks).await? {
            return Ok(json!({"repository":repository,"ref":reference,
                "required":required,"status":"delegated_to_github"}));
        }
        require_successful_checks(required, &checks)?;
        Ok(json!({"repository":repository,"ref":reference,"required":required,"status":"ok"}))
    }
    pub(super) async fn required_reviews_for(
        &self,
        api: &Api<'_>,
        repository: &str,
        id: i64,
    ) -> Result<Value, HandError> {
        let required = &self.required_reviewers;
        if required.is_empty() {
            return Ok(json!({"repository":repository,"number":id,
                "required_reviewers":[],"status":"not_configured"}));
        }
        let pull = api.pull(id).await?;
        let sha = text(&pull["head"]["sha"]);
        if sha.is_empty() {
            return Err(HandError::InvalidResponse);
        }
        let reviews = api.reviews(id).await?;
        require_current_approvals(required, &reviews, sha)?;
        Ok(json!({"repository":repository,"number":id,"head_sha":sha,
            "required_reviewers":required,"status":"ok"}))
    }
}
