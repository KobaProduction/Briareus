use super::*;

const REVIEW_THREADS_QUERY: &str = "query PullReviewThreads($owner: String!, $name: String!, $number: Int!, $first: Int!, $after: String) { repository(owner:$owner,name:$name) { pullRequest(number:$number) { reviewThreads(first:$first,after:$after) { pageInfo { hasNextPage endCursor } nodes { id isResolved isOutdated path line startLine comments(first:100) { pageInfo { hasNextPage } nodes { id databaseId body author { login } createdAt url } } } } } } }";
const REVIEW_THREAD_OWNER_QUERY: &str = "query ReviewThreadOwner($id: ID!) { node(id:$id) { ... on PullRequestReviewThread { id repository { nameWithOwner } pullRequest { number } } } }";
const MARK_PULL_READY_MUTATION: &str = "mutation MarkReady($input: MarkPullRequestReadyForReviewInput!) { markPullRequestReadyForReview(input: $input) { pullRequest { number isDraft } } }";

fn thread_comment(comment: &Value) -> Value {
    json!({"id":text(&comment["id"]),"database_id":comment["databaseId"],
        "author":text(&comment["author"]["login"]),"body":text(&comment["body"]),
        "created_at":text(&comment["createdAt"]),"url":text(&comment["url"])})
}

fn thread_projection(thread: &Value) -> Value {
    let comments = thread["comments"]["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|comment| comment.is_object())
        .map(thread_comment)
        .collect::<Vec<_>>();
    json!({"id":text(&thread["id"]),"resolved":flag(&thread["isResolved"]),
        "outdated":flag(&thread["isOutdated"]),"path":text(&thread["path"]),
        "line":thread["line"],"start_line":thread["startLine"],
        "comments":comments,
        "comments_truncated":flag(&thread["comments"]["pageInfo"]["hasNextPage"])})
}

fn threads_result(repository: &str, number: i64, threads: &Value) -> Result<Value, HandError> {
    let nodes = arr(&threads["nodes"])?
        .iter()
        .filter(|thread| thread.is_object())
        .map(thread_projection)
        .collect::<Vec<_>>();
    let cursor = thread_cursor(threads)?;
    Ok(json!({"repository":repository,"number":number,"threads":nodes,"next_cursor":cursor}))
}

pub(super) fn thread_cursor(threads: &Value) -> Result<Option<&str>, HandError> {
    if !threads["pageInfo"].is_object() {
        return Err(HandError::InvalidResponse);
    }
    if !flag(&threads["pageInfo"]["hasNextPage"]) {
        return Ok(None);
    }
    threads["pageInfo"]["endCursor"]
        .as_str()
        .filter(|value| !value.is_empty())
        .map(Some)
        .ok_or(HandError::InvalidResponse)
}

impl Api<'_> {
    pub(super) async fn mark_ready(
        &self,
        v: review::GitHubMarkPullReadyForReview,
    ) -> Result<Value, HandError> {
        let pull = self.pull(v.number).await?;
        let id = text(&pull["node_id"]);
        if id.is_empty() {
            return Err(HandError::InvalidResponse);
        }
        let response = self
            .graph(
                MARK_PULL_READY_MUTATION,
                json!({"input":{"pullRequestId":id}}),
            )
            .await?;
        let result = &response["markPullRequestReadyForReview"]["pullRequest"];
        if !result.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(json!({"repository":self.repository(),
            "number":result["number"].as_i64().unwrap_or(v.number),
            "draft":flag(&result["isDraft"])}))
    }

    pub(super) async fn review_threads(
        &self,
        v: review::ListReviewThreads,
    ) -> Result<Value, HandError> {
        if v.number < 1 {
            return Err(invalid("review request number must be positive"));
        }
        require_page(1, v.per_page)?;
        let response = self
            .graph(
                REVIEW_THREADS_QUERY,
                json!({
                    "owner":self.owner,"name":self.repo,"number":v.number,
                    "first":v.per_page,"after":v.cursor
                }),
            )
            .await?;
        let threads = &response["repository"]["pullRequest"]["reviewThreads"];
        threads_result(&self.repository(), v.number, threads)
    }

    async fn assert_thread_owner(&self, number: i64, thread_id: &str) -> Result<(), HandError> {
        let response = self
            .graph(REVIEW_THREAD_OWNER_QUERY, json!({"id":thread_id}))
            .await?;
        let node = &response["node"];
        if node["id"] != thread_id
            || !text(&node["repository"]["nameWithOwner"]).eq_ignore_ascii_case(&self.repository())
            || num(&node["pullRequest"]["number"]) != number
        {
            return Err(invalid(
                "review thread does not belong to selected repository/PR",
            ));
        }
        Ok(())
    }

    async fn transition_thread(&self, thread_id: &str, resolved: bool) -> Result<Value, HandError> {
        let (field, input) = if resolved {
            ("resolveReviewThread", "ResolveReviewThreadInput")
        } else {
            ("unresolveReviewThread", "UnresolveReviewThreadInput")
        };
        let query = format!(
            "mutation ReviewThreadState($input: {input}!) {{ {field}(input:$input) {{ thread {{ id isResolved }} }} }}"
        );
        let response = self
            .graph(&query, json!({"input":{"threadId":thread_id}}))
            .await?;
        object(response[field]["thread"].clone())
    }

    pub(super) async fn set_thread_resolved(
        &self,
        v: review::SetReviewThreadResolved,
    ) -> Result<Value, HandError> {
        validate_thread(v.number, &v.thread_id)?;
        self.assert_thread_owner(v.number, &v.thread_id).await?;
        let thread = self.transition_thread(&v.thread_id, v.resolved).await?;
        Ok(json!({"repository":self.repository(),
            "thread_id":thread["id"].as_str().unwrap_or(&v.thread_id),
            "resolved":flag(&thread["isResolved"])}))
    }
}
