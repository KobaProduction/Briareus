use super::*;

impl Api<'_> {
    async fn write_contents(
        &self,
        method: Method,
        path: &str,
        payload: &Value,
    ) -> Result<briareus_hand_core::http::JsonResponse, HandError> {
        let mut segments = vec![Literal("contents")];
        segments.extend(path.split('/').map(Literal));
        self.call(method, &segments, &[], Some(payload)).await
    }
}

impl MutationContext<'_, '_> {
    async fn signed_payload(&self, payload: &mut Value) -> Result<(), HandError> {
        let signature = self
            .provider
            .git_signature(self.account, &self.api.http)
            .await?;
        payload["author"] = signature.clone();
        payload["committer"] = signature;
        Ok(())
    }

    async fn put_payload(
        &self,
        v: &GitHubPutFile,
        branch: &str,
        path: &str,
    ) -> Result<(Value, &'static str), HandError> {
        let encoded = encode_content(&v.content, v.encoding)?;
        let mut payload = json!({"message":v.message,"content":encoded,"branch":branch});
        let operation = match self.api.contents(path, branch).await {
            Ok(data) => {
                if data["type"] != "file" {
                    return Err(invalid("existing path is not a regular file"));
                }
                payload["sha"] = json!(required_sha(&data["sha"])?);
                "update"
            }
            Err(HandError::UpstreamStatus(404)) => "create",
            Err(error) => return Err(error),
        };
        Ok((payload, operation))
    }

    pub(super) async fn put_file(&self, v: GitHubPutFile) -> Result<Value, HandError> {
        let branch = self.branch(&v.branch)?;
        let path = file_path(&v.path)?;
        let (mut payload, operation) = self.put_payload(&v, &branch, &path).await?;
        self.signed_payload(&mut payload).await?;
        let response = self
            .api
            .write_contents(Method::PUT, &path, &payload)
            .await?;
        if !response.body.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(
            json!({"status":response.status,"operation":operation,"repository":self.repository,
            "branch":branch,"path":v.path,
            "commit_sha":text(&response.body["commit"]["sha"]),
            "content_sha":text(&response.body["content"]["sha"])}),
        )
    }

    pub(super) async fn delete_file(&self, v: GitHubDeleteFile) -> Result<Value, HandError> {
        let branch = self.branch(&v.branch)?;
        let path = file_path(&v.path)?;
        let current = self.api.contents(&path, &branch).await?;
        if current["type"] != "file" {
            return Err(invalid("path is not a regular file"));
        }
        let sha = required_sha(&current["sha"])?;
        let mut payload = json!({"message":v.message,"sha":sha,"branch":branch});
        self.signed_payload(&mut payload).await?;
        let response = self
            .api
            .write_contents(Method::DELETE, &path, &payload)
            .await?;
        Ok(
            json!({"repository":self.repository,"branch":branch,"path":v.path,
            "commit_sha":text(&response.body["commit"]["sha"])}),
        )
    }
}
