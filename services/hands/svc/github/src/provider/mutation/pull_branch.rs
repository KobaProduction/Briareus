use super::*;

const UPDATE_PULL_BRANCH_MUTATION: &str = "mutation UpdatePullRequestBranch($input: UpdatePullRequestBranchInput!) { updatePullRequestBranch(input:$input) { pullRequest { number headRefName headRefOid baseRefName mergeable } } }";

impl MutationContext<'_, '_> {
    async fn graph_pull_branch(
        &self,
        v: GitHubUpdatePullBranch,
        method: UpdateMethod,
    ) -> Result<Value, HandError> {
        let pull = self.api.pull(v.number).await?;
        if !text(&pull["head"]["repo"]["full_name"]).eq_ignore_ascii_case(self.repository) {
            return Err(invalid("cross-repository pull request update is disabled"));
        }
        let id = required_sha(&pull["node_id"])?;
        let expected = v.expected_head_sha.as_deref().filter(|s| !s.is_empty());
        if expected.is_some_and(|sha| sha != text(&pull["head"]["sha"])) {
            return Err(invalid("pull request head changed"));
        }
        self.submit_pull_graphql(v.number, id, method, expected)
            .await
    }

    async fn submit_pull_graphql(
        &self,
        number: i64,
        id: &str,
        method: UpdateMethod,
        expected: Option<&str>,
    ) -> Result<Value, HandError> {
        let mut input = json!({"pullRequestId":id,"updateMethod":method.name()});
        if let Some(sha) = expected {
            input["expectedHeadOid"] = json!(sha);
        }
        let response = self
            .api
            .graph(UPDATE_PULL_BRANCH_MUTATION, json!({"input":input}))
            .await?;
        let result = &response["updatePullRequestBranch"]["pullRequest"];
        if !result.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(json!({"repository":self.repository,
            "number":result["number"].as_i64().unwrap_or(number),
            "head":text(&result["headRefName"]),"head_sha":text(&result["headRefOid"]),
            "base":text(&result["baseRefName"]),"mergeable":text(&result["mergeable"]),
            "method":method.name()}))
    }

    async fn rest_pull_branch(&self, v: GitHubUpdatePullBranch) -> Result<Value, HandError> {
        let payload = rest_update_payload(&v);
        let response = self
            .api
            .call(
                Method::PUT,
                &[
                    Literal("pulls"),
                    Literal(&v.number.to_string()),
                    Literal("update-branch"),
                ],
                &[],
                Some(&payload),
            )
            .await?;
        Ok(json!({"repository":self.repository,"number":v.number,"result":response.body}))
    }

    pub(super) async fn update_pull_branch(
        &self,
        v: GitHubUpdatePullBranch,
    ) -> Result<Value, HandError> {
        if let Some(method) = v.method {
            self.graph_pull_branch(v, method).await
        } else {
            self.rest_pull_branch(v).await
        }
    }
}

fn rest_update_payload(v: &GitHubUpdatePullBranch) -> Value {
    let mut payload = json!({});
    if let Some(sha) = v.expected_head_sha.as_deref().filter(|s| !s.is_empty()) {
        payload["expected_head_sha"] = json!(sha);
    }
    payload
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rest_pull_update_preserves_optional_expected_head() {
        let v: GitHubUpdatePullBranch = serde_json::from_value(json!({
            "account_id":"a","repository":"o/r","number":12,
            "expected_head_sha":"abc"
        }))
        .unwrap();
        assert_eq!(rest_update_payload(&v), json!({"expected_head_sha":"abc"}));
        let v: GitHubUpdatePullBranch = serde_json::from_value(json!({
            "account_id":"a","repository":"o/r","number":12
        }))
        .unwrap();
        assert_eq!(rest_update_payload(&v), json!({}));
    }
}
