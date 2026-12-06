use super::{GitLab, ci::Api, read::ReadClient};
use briareus_git::{
    files::encode_content,
    mutation::{MutationOperation, require_branch},
    read::{FileEncoding, selected_account},
};
use briareus_hand_core::{
    AccountDirectory, HandError,
    http::ApiSegment::{Literal, Opaque},
};
use reqwest::Method;
use serde_json::{Value, json};

impl GitLab {
    pub(super) async fn mutate_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: MutationOperation,
    ) -> Result<Value, HandError> {
        let project = operation.repository().to_owned();
        let account = selected_account(directory, operation.account_id())
            .await?
            .ok_or(HandError::Forbidden)?;
        super::require_job_operation(Some(&account), false)?;
        let api = Api {
            client: ReadClient::new(self, Some(account))?,
            project: &project,
        };
        let profile = &api.client.account_id;
        match operation {
            MutationOperation::CreateBranch(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
                let r = api
                    .call(
                        Method::POST,
                        &[Literal("repository"), Literal("branches")],
                        &[("branch", branch), ("ref", &v.from_branch)],
                        None,
                    )
                    .await?;
                Ok(json!({"profile_id":profile,"project":project,"branch":r.body}))
            }
            MutationOperation::DeleteBranch(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
                let r = api
                    .call(
                        Method::DELETE,
                        &[Literal("repository"), Literal("branches"), Opaque(branch)],
                        &[],
                        None,
                    )
                    .await?;
                Ok(
                    json!({"profile_id":profile,"project":project,"branch":branch,"status":r.status,"deleted":true}),
                )
            }
            MutationOperation::CreateTag(v) => {
                let mut p = json!({"tag_name":v.tag,"ref":v.target_ref});
                let annotated = v.message.as_ref().is_some_and(|s| !s.is_empty());
                if annotated {
                    p["message"] = json!(v.message);
                }
                let r = api
                    .call(
                        Method::POST,
                        &[Literal("repository"), Literal("tags")],
                        &[],
                        Some(&p),
                    )
                    .await?;
                let sha = r.body["commit"]["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or(HandError::InvalidResponse)?;
                if r.body["name"] != v.tag {
                    return Err(HandError::InvalidResponse);
                }
                Ok(json!({"repository":project,"tag":v.tag,"target_sha":sha,"annotated":annotated}))
            }
            MutationOperation::DeleteTag(v) => {
                let r = api
                    .call(
                        Method::DELETE,
                        &[Literal("repository"), Literal("tags"), Opaque(&v.tag)],
                        &[],
                        None,
                    )
                    .await?;
                Ok(json!({"repository":project,"tag":v.tag,"deleted":true,"status":r.status}))
            }
            MutationOperation::GitLabPutFile(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
                let path = v.path.trim_matches('/');
                let mut p =
                    json!({"branch":branch,"content":v.content,"commit_message":v.commit_message});
                if matches!(v.encoding, FileEncoding::Base64) {
                    encode_content(&v.content, v.encoding)?;
                    p["encoding"] = json!("base64");
                }
                if !v.last_commit_id.is_empty() {
                    p["last_commit_id"] = json!(v.last_commit_id);
                }
                // Mutation existence checks must not silently switch to a public identity.
                let http = api
                    .client
                    .authenticated
                    .as_ref()
                    .ok_or(HandError::Forbidden)?;
                let segments = [
                    Literal("projects"),
                    Opaque(project.trim()),
                    Literal("repository"),
                    Literal("files"),
                    Opaque(path),
                ];
                let method = match http
                    .json_response(Method::GET, &segments, &[("ref", branch)], None)
                    .await
                {
                    Ok(_) => Method::PUT,
                    Err(HandError::UpstreamStatus(404)) => Method::POST,
                    Err(e) => return Err(e),
                };
                let operation = if method == Method::POST {
                    "create"
                } else {
                    "update"
                };
                let r = http.json_response(method, &segments, &[], Some(&p)).await?;
                Ok(
                    json!({"profile_id":profile,"project":project,"path":v.path,"branch":branch,"operation":operation,"result":r.body}),
                )
            }
            MutationOperation::GitLabDeleteFile(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
                let mut p = json!({"branch":branch,"commit_message":v.commit_message});
                if !v.last_commit_id.is_empty() {
                    p["last_commit_id"] = json!(v.last_commit_id);
                }
                let r = api
                    .call(
                        Method::DELETE,
                        &[
                            Literal("repository"),
                            Literal("files"),
                            Opaque(v.path.trim_matches('/')),
                        ],
                        &[],
                        Some(&p),
                    )
                    .await?;
                Ok(
                    json!({"profile_id":profile,"project":project,"path":v.path,"branch":branch,"result":r.body}),
                )
            }
            MutationOperation::GitLabCommitActions(v) => {
                let branch = require_branch(&v.branch, &self.protected_branches)?;
                if v.actions.is_empty() {
                    return Err(HandError::Invalid("actions must not be empty".into()));
                }
                for action in &v.actions {
                    action.validate()?;
                }
                let mut p =
                    json!({"branch":branch,"commit_message":v.commit_message,"actions":v.actions});
                if !v.start_branch.is_empty() {
                    p["start_branch"] = json!(v.start_branch);
                }
                let r = api
                    .call(
                        Method::POST,
                        &[Literal("repository"), Literal("commits")],
                        &[],
                        Some(&p),
                    )
                    .await?;
                Ok(json!({"profile_id":profile,"project":project,"branch":branch,"commit":r.body}))
            }
            MutationOperation::GitLabRebaseMergeRequest(v) => {
                let mr = api.mr(v.iid).await?;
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
                require_branch(
                    mr["source_branch"].as_str().unwrap_or_default(),
                    &self.protected_branches,
                )?;
                let r = api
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
                Ok(json!({"project":project,"iid":v.iid,"rebase":r.body}))
            }
            _ => Err(HandError::Invalid("unknown GitLab source mutation".into())),
        }
    }
}
