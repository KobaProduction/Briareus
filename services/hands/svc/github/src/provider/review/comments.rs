use super::*;

fn pull_review(item: &Value) -> Value {
    json!({"id":num(&item["id"]),"user":text(&item["user"]["login"]),
        "state":text(&item["state"]),"body":text(&item["body"]),
        "submitted_at":text(&item["submitted_at"])})
}

fn pull_comment(item: &Value) -> Value {
    json!({"id":num(&item["id"]),"user":text(&item["user"]["login"]),
        "path":text(&item["path"]),"line":item["line"],"side":item["side"],
        "body":text(&item["body"]),"commit_id":text(&item["commit_id"]),
        "html_url":text(&item["html_url"])})
}

fn requested_logins(body: &Value, key: &str, member: &str) -> Vec<String> {
    body[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|value| value.is_object())
        .map(|value| text(&value[member]).to_owned())
        .collect()
}
pub(super) fn review_event(event: &str) -> Result<String, HandError> {
    let event = event.to_uppercase();
    if !matches!(event.as_str(), "APPROVE" | "REQUEST_CHANGES" | "COMMENT") {
        return Err(invalid(
            "event must be APPROVE, REQUEST_CHANGES, or COMMENT",
        ));
    }
    Ok(event)
}

pub(super) fn review_payload(v: &review::GitHubCreateReview) -> Result<Value, HandError> {
    let mut payload = json!({"event":review_event(&v.event)?,"body":v.body});
    if let Some(commit) = v.commit_id.as_deref().filter(|value| !value.is_empty()) {
        payload["commit_id"] = json!(commit);
    }
    if let Some(comments) = v.comments.as_ref().filter(|items| !items.is_empty()) {
        for comment in comments {
            comment.validate()?;
        }
        payload["comments"] =
            serde_json::to_value(comments).map_err(|_| HandError::InvalidResponse)?;
    }
    Ok(payload)
}
impl Api<'_> {
    pub(super) async fn list_reviews(
        &self,
        v: review::GitHubListReviews,
    ) -> Result<Value, HandError> {
        let response = self.reviews(v.number).await?;
        let reviews = arr(&response)?
            .iter()
            .filter(|item| item.is_object())
            .map(pull_review)
            .collect::<Vec<_>>();
        Ok(json!({"repository":self.repository(),"number":v.number,"reviews":reviews}))
    }
}
impl Api<'_> {
    pub(super) async fn create_review(
        &self,
        v: review::GitHubCreateReview,
    ) -> Result<Value, HandError> {
        let payload = review_payload(&v)?;
        let body = self
            .pull_object(Method::POST, v.number, &[Literal("reviews")], &payload)
            .await?;
        Ok(json!({"repository":self.repository(),"number":v.number,
            "review_id":num(&body["id"]),"state":text(&body["state"]),
            "commit_id":text(&body["commit_id"])}))
    }

    pub(super) async fn list_review_comments(
        &self,
        v: review::GitHubListReviewComments,
    ) -> Result<Value, HandError> {
        let response = self
            .pull_get(v.number, &[Literal("comments")], &[("per_page", "100")])
            .await?;
        let comments = arr(&response.body)?
            .iter()
            .filter(|item| item.is_object())
            .map(pull_comment)
            .collect::<Vec<_>>();
        Ok(json!({"repository":self.repository(),"number":v.number,"comments":comments}))
    }

    pub(super) async fn update_review_comment(
        &self,
        v: review::GitHubUpdateReviewComment,
    ) -> Result<Value, HandError> {
        let body = object(
            self.call(
                Method::PATCH,
                &[
                    Literal("pulls"),
                    Literal("comments"),
                    Literal(&v.comment_id.to_string()),
                ],
                &[],
                Some(&comment_payload(v.body)?),
            )
            .await?
            .body,
        )?;
        Ok(json!({"repository":self.repository(),
            "comment_id":body["id"].as_i64().unwrap_or(v.comment_id),
            "body":text(&body["body"]),"html_url":text(&body["html_url"])}))
    }

    pub(super) async fn reply_to_review_comment(
        &self,
        v: review::GitHubReplyToReviewComment,
    ) -> Result<Value, HandError> {
        let payload = comment_payload(v.body)?;
        let body = self
            .pull_object(
                Method::POST,
                v.number,
                &[
                    Literal("comments"),
                    Literal(&v.comment_id.to_string()),
                    Literal("replies"),
                ],
                &payload,
            )
            .await?;
        Ok(json!({"repository":self.repository(),"number":v.number,
            "comment_id":num(&body["id"]),
            "in_reply_to_id":body["in_reply_to_id"].as_i64().unwrap_or(v.comment_id),
            "html_url":text(&body["html_url"])}))
    }

    pub(super) async fn request_reviewers(
        &self,
        v: review::GitHubRequestReviewers,
    ) -> Result<Value, HandError> {
        let payload = reviewers(v.reviewers, v.team_reviewers)?;
        let body = self
            .pull_object(
                Method::POST,
                v.number,
                &[Literal("requested_reviewers")],
                &payload,
            )
            .await?;
        Ok(json!({"repository":self.repository(),"number":v.number,
            "reviewers":requested_logins(&body,"requested_reviewers","login"),
            "teams":requested_logins(&body,"requested_teams","slug")}))
    }

    pub(super) async fn remove_requested_reviewers(
        &self,
        v: review::GitHubRemoveRequestedReviewers,
    ) -> Result<Value, HandError> {
        let payload = reviewers(v.reviewers, v.team_reviewers)?;
        self.pull_write(
            Method::DELETE,
            v.number,
            &[Literal("requested_reviewers")],
            &payload,
        )
        .await?;
        Ok(json!({"repository":self.repository(),"number":v.number,"removed":true}))
    }
}
