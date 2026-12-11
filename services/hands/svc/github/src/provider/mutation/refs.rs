use super::*;

impl MutationContext<'_, '_> {
    pub(super) fn branch(&self, name: &str) -> Result<String, HandError> {
        Ok(require_branch(name, &self.provider.protected_branches)?.to_owned())
    }

    pub(super) async fn create_branch(&self, v: CreateBranch) -> Result<Value, HandError> {
        let sha = self.api.head(&v.from_branch).await?;
        let payload = json!({"ref":format!("refs/heads/{}",v.branch),"sha":sha});
        let response = self
            .api
            .call(
                Method::POST,
                &[Literal("git"), Literal("refs")],
                &[],
                Some(&payload),
            )
            .await?;
        Ok(json!({"repository":self.repository,"branch":v.branch,"sha":sha,"result":response.body}))
    }

    pub(super) async fn delete_branch(&self, v: DeleteBranch) -> Result<Value, HandError> {
        let branch = self.branch(&v.branch)?;
        self.api.branch_delete_preflight(&branch).await?;
        self.api.delete_ref("heads", &branch).await?;
        Ok(json!({"repository":self.repository,"branch":branch,"deleted":true}))
    }

    pub(super) async fn rename_branch(&self, v: GitHubRenameBranch) -> Result<Value, HandError> {
        let branch = self.branch(&v.branch)?;
        let name = self.branch(&v.new_name)?;
        let response = self
            .api
            .call(
                Method::POST,
                &[Literal("branches"), Opaque(&branch), Literal("rename")],
                &[],
                Some(&json!({"new_name":name})),
            )
            .await?;
        Ok(json!({"repository":self.repository,"old_branch":branch,
            "new_branch":name,"result":response.body}))
    }

    pub(super) async fn fast_forward(&self, v: GitHubFastForward) -> Result<Value, HandError> {
        let branch = self.branch(&v.branch)?;
        let sha = self.api.commit_sha(&v.to_ref).await?;
        let result = self.api.update_head(&branch, &sha, false).await?;
        Ok(json!({"repository":self.repository,"branch":branch,"sha":sha,"result":result}))
    }

    fn protected_reset_allowed(&self, branch: &str, allow_override: bool) -> Result<(), HandError> {
        if self
            .provider
            .protected_branches
            .contains(&branch.to_lowercase())
            && !allow_override
        {
            return Err(invalid(
                "reset of protected branch requires allow_protected_branch=true",
            ));
        }
        Ok(())
    }

    fn reset_fields<'a>(
        &self,
        v: &'a GitHubResetBranch,
    ) -> Result<(&'a str, &'a str, &'a str), HandError> {
        let branch = v.branch.trim();
        let reference = v.target_ref.trim();
        let expected = v.expected_head_sha.trim();
        if branch.is_empty() || reference.is_empty() || expected.is_empty() {
            return Err(invalid(
                "branch, target_ref and expected_head_sha are required",
            ));
        }
        self.protected_reset_allowed(branch, v.allow_protected_branch)?;
        Ok((branch, reference, expected))
    }

    async fn require_ancestor(&self, head: &str, target: &str) -> Result<(), HandError> {
        if head == target {
            return Ok(());
        }
        let range = format!("{target}...{head}");
        let response = self
            .api
            .call(
                Method::GET,
                &[Literal("compare"), Opaque(&range)],
                &[],
                None,
            )
            .await?;
        ancestor_comparison(&response.body)
    }

    pub(super) async fn reset_branch(&self, v: GitHubResetBranch) -> Result<Value, HandError> {
        let (branch, reference, expected) = self.reset_fields(&v)?;
        let head = self.api.head(branch).await?;
        if head != expected {
            return Err(invalid("branch head changed"));
        }
        let target = self.api.commit_sha(reference).await?;
        self.require_ancestor(&head, &target).await?;
        let mut result = json!({"repository":self.repository,"branch":branch,
            "previous_head_sha":head,"target_ref":reference,"target_sha":target,
            "protected_branch_override":v.allow_protected_branch,"dry_run":v.dry_run});
        if !v.dry_run && target != head {
            result["result"] = self.commit_reset(branch, &head, &target).await?;
        }
        Ok(result)
    }

    async fn commit_reset(
        &self,
        branch: &str,
        head: &str,
        target: &str,
    ) -> Result<Value, HandError> {
        if self.api.head(branch).await? != head {
            return Err(invalid("branch head changed before reset"));
        }
        self.api.update_head(branch, target, true).await
    }
}

impl MutationContext<'_, '_> {
    async fn annotated_tag(&self, v: &CreateTag, target: &str) -> Result<String, HandError> {
        let signature = self
            .provider
            .git_signature(self.account, &self.api.http)
            .await?;
        let payload = json!({"tag":v.tag,"message":v.message,"object":target,
            "type":"commit","tagger":signature});
        let response = self
            .api
            .call(
                Method::POST,
                &[Literal("git"), Literal("tags")],
                &[],
                Some(&payload),
            )
            .await?;
        Ok(required_sha(&response.body["sha"])?.to_owned())
    }

    pub(super) async fn create_tag(&self, v: CreateTag) -> Result<Value, HandError> {
        let target = self.api.commit_sha(&v.target_ref).await?;
        let annotated = v.message.as_ref().is_some_and(|s| !s.is_empty());
        let sha = if annotated {
            self.annotated_tag(&v, &target).await?
        } else {
            target.clone()
        };
        self.api
            .call(
                Method::POST,
                &[Literal("git"), Literal("refs")],
                &[],
                Some(&json!({"ref":format!("refs/tags/{}",v.tag),"sha":sha})),
            )
            .await?;
        Ok(json!({"repository":self.repository,"tag":v.tag,
            "target_sha":target,"annotated":annotated}))
    }

    pub(super) async fn delete_tag(&self, v: DeleteTag) -> Result<Value, HandError> {
        self.api.delete_ref("tags", &v.tag).await?;
        Ok(json!({"repository":self.repository,"tag":v.tag,"deleted":true}))
    }

    pub(super) async fn merge_branch(&self, v: GitHubMergeBranch) -> Result<Value, HandError> {
        let base = self.branch(&v.base)?;
        let mut payload = json!({"base":base,"head":v.head});
        if let Some(message) = v.commit_message.filter(|s| !s.is_empty()) {
            payload["commit_message"] = json!(message);
        }
        let response = match self
            .api
            .call(Method::POST, &[Literal("merges")], &[], Some(&payload))
            .await
        {
            Err(HandError::UpstreamStatus(409)) => return Err(invalid("branch merge conflict")),
            response => response?,
        };
        self.merge_response(&v.head, &base, response)
    }

    fn merge_response(
        &self,
        head: &str,
        base: &str,
        response: briareus_hand_core::http::JsonResponse,
    ) -> Result<Value, HandError> {
        if response.status == 204 {
            return Ok(json!({"repository":self.repository,"base":base,"head":head,
                "status":204,"merged":false,"message":"base already contains head"}));
        }
        if !response.body.is_object() {
            return Err(HandError::InvalidResponse);
        }
        Ok(json!({"repository":self.repository,"base":base,"head":head,
            "status":response.status,"merged":true,
            "commit_sha":text(&response.body["sha"])}))
    }
}

fn ancestor_comparison(body: &Value) -> Result<(), HandError> {
    if body["status"] != "ahead" || body["behind_by"] != 0 {
        return Err(invalid(
            "target_ref must resolve to an ancestor of current branch head",
        ));
    }
    Ok(())
}

impl Api<'_> {
    async fn branch_delete_preflight(&self, branch: &str) -> Result<(), HandError> {
        match self
            .call(
                Method::GET,
                &[Literal("branches"), Opaque(branch)],
                &[],
                None,
            )
            .await
        {
            Ok(response) if response.body.is_object() => Ok(()),
            Err(HandError::UpstreamStatus(404)) => Ok(()),
            Ok(_) => Err(HandError::InvalidResponse),
            Err(error) => Err(error),
        }
    }

    async fn delete_ref(&self, kind: &str, name: &str) -> Result<(), HandError> {
        self.call(
            Method::DELETE,
            &[Literal("git"), Literal("refs"), Literal(kind), Opaque(name)],
            &[],
            None,
        )
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_rejects_non_ancestor_and_diverged_history() {
        assert!(ancestor_comparison(&json!({"status":"ahead","behind_by":0})).is_ok());
        assert!(ancestor_comparison(&json!({"status":"ahead","behind_by":1})).is_err());
        assert!(ancestor_comparison(&json!({"status":"diverged","behind_by":0})).is_err());
        assert!(ancestor_comparison(&json!({})).is_err());
    }
}
