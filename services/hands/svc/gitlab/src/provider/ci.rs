use super::{GitLab, read::ReadClient};
use briareus_git::{
    ci::{CiOperation, log_tail},
    files::binary_result,
    read::selected_account,
};
use briareus_hand_core::{
    AccountDirectory, HandError,
    http::{
        ApiSegment::{self, Literal, Opaque},
        JsonResponse,
    },
};
use reqwest::Method;
use serde_json::{Value, json};
pub(super) struct Api<'a> {
    pub(super) client: ReadClient,
    pub(super) project: &'a str,
}
impl Api<'_> {
    pub(super) async fn call(
        &self,
        method: Method,
        path: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        payload: Option<&Value>,
    ) -> Result<JsonResponse, HandError> {
        let mut segments = vec![Literal("projects"), Opaque(self.project.trim())];
        segments.extend_from_slice(path);
        if method == Method::GET {
            self.client.get(&segments, query).await
        } else {
            self.client
                .authenticated
                .as_ref()
                .ok_or(HandError::Forbidden)?
                .json_response(method, &segments, query, payload)
                .await
        }
    }
    async fn bytes(&self, path: &[ApiSegment<'_>], max: usize) -> Result<Vec<u8>, HandError> {
        let mut segments = vec![Literal("projects"), Opaque(self.project.trim())];
        segments.extend_from_slice(path);
        self.client
            .raw_client()
            .read_bytes(&segments, &[], max)
            .await
    }
    async fn run_action(&self, id: i64, action: &str) -> Result<Value, HandError> {
        let r = self
            .call(
                Method::POST,
                &[
                    Literal("pipelines"),
                    Literal(&id.to_string()),
                    Literal(action),
                ],
                &[],
                None,
            )
            .await?;
        Ok(json!({"profile_id":self.client.account_id,"project":self.project,"pipeline":r.body}))
    }
}
fn array(v: &Value) -> Result<&Vec<Value>, HandError> {
    v.as_array().ok_or(HandError::InvalidResponse)
}
impl GitLab {
    pub(super) async fn ci_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: CiOperation,
    ) -> Result<Value, HandError> {
        let project = operation.repository().to_owned();
        let account = selected_account(directory, operation.account_id()).await?;
        super::require_job_operation(
            account.as_ref(),
            matches!(&operation, CiOperation::DownloadJobArtifacts(_)),
        )?;
        let api = Api {
            client: ReadClient::new(self, account)?,
            project: &project,
        };
        if !operation.is_read() && api.client.authenticated.is_none() {
            return Err(HandError::Forbidden);
        }
        let profile = &api.client.account_id;
        let result = match operation {
            CiOperation::ListPipelines(v) => {
                let page = v.page.to_string();
                let per = v.per_page.to_string();
                let mut q = vec![
                    ("page", page.as_str()),
                    ("per_page", per.as_str()),
                    ("order_by", "id"),
                    ("sort", "desc"),
                ];
                if !v.ref_name.is_empty() {
                    q.push(("ref", &v.ref_name));
                }
                if !v.status.is_empty() {
                    q.push(("status", &v.status));
                }
                let r = api
                    .call(Method::GET, &[Literal("pipelines")], &q, None)
                    .await?;
                Ok(
                    json!({"profile_id":profile,"project":project,"pipelines":array(&r.body)?,"next_page":r.next_page}),
                )
            }
            CiOperation::ListPipelineJobs(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("pipelines"),
                            Literal(&v.pipeline_id.to_string()),
                            Literal("jobs"),
                        ],
                        &[
                            ("page", &v.page.to_string()),
                            ("per_page", &v.per_page.to_string()),
                        ],
                        None,
                    )
                    .await?;
                Ok(
                    json!({"profile_id":profile,"project":project,"pipeline_id":v.pipeline_id,"jobs":array(&r.body)?,"next_page":r.next_page}),
                )
            }
            CiOperation::GetPipeline(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[Literal("pipelines"), Literal(&v.pipeline_id.to_string())],
                        &[],
                        None,
                    )
                    .await?;
                Ok(json!({"project":project,"pipeline":r.body}))
            }
            CiOperation::GetJob(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[Literal("jobs"), Literal(&v.job_id.to_string())],
                        &[],
                        None,
                    )
                    .await?;
                Ok(json!({"project":project,"job":r.body}))
            }
            CiOperation::ControlJob(v) => {
                let r = api
                    .call(
                        Method::POST,
                        &[
                            Literal("jobs"),
                            Literal(&v.job_id.to_string()),
                            Literal(v.action.action()),
                        ],
                        &[],
                        None,
                    )
                    .await?;
                Ok(json!({"project":project,"job":r.body}))
            }
            CiOperation::RetryPipeline(v) => api.run_action(v.run_id, "retry").await,
            CiOperation::CancelPipeline(v) => api.run_action(v.run_id, "cancel").await,
            CiOperation::CreatePipeline(v) => {
                let mut payload = json!({"ref":v.ref_name});
                if let Some(variables) = v.variables {
                    payload["variables"] = json!(
                        variables
                            .into_iter()
                            .map(|(key, value)| json!({"key":key,"value":value}))
                            .collect::<Vec<_>>()
                    );
                }
                if let Some(inputs) = v.inputs {
                    payload["inputs"] = json!(inputs);
                }
                let r = api
                    .call(Method::POST, &[Literal("pipeline")], &[], Some(&payload))
                    .await?;
                Ok(json!({"project":project,"pipeline":r.body}))
            }
            CiOperation::JobTrace(v) => {
                if !(1..=2_000_000).contains(&v.max_chars) {
                    return Err(HandError::Invalid(
                        "max_chars must be between 1 and 2000000".into(),
                    ));
                }
                let id = v.job_id.to_string();
                let path = [
                    Literal("projects"),
                    Opaque(project.trim()),
                    Literal("jobs"),
                    Literal(&id),
                    Literal("trace"),
                ];
                let data = api
                    .client
                    .raw_client()
                    .read_text(&path, &[], 16 * 1024 * 1024)
                    .await?;
                let (tail, truncated) = log_tail(&data, v.max_chars as usize);
                Ok(
                    json!({"profile_id":profile,"project":project,"job_id":v.job_id,"truncated":truncated,"trace_tail":tail}),
                )
            }
            CiOperation::DownloadJobArtifacts(v) => {
                if !(1..=16 * 1024 * 1024).contains(&v.max_bytes) {
                    return Err(HandError::Invalid("invalid download size limit".into()));
                }
                let id = v.job_id.to_string();
                let mut path = vec![Literal("jobs"), Literal(&id), Literal("artifacts")];
                if !v.path.is_empty() {
                    if v.path.split('/').any(|p| matches!(p, "" | "." | "..")) {
                        return Err(HandError::Invalid(
                            "artifact path must be a relative file path".into(),
                        ));
                    }
                    path.extend(v.path.split('/').map(Literal));
                }
                let data = api.bytes(&path, v.max_bytes as usize).await?;
                let mut result = binary_result(&data);
                result["project"] = json!(project);
                result["job_id"] = json!(v.job_id);
                result["path"] = json!(v.path);
                Ok(result)
            }
            CiOperation::ListCommitStatuses(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("repository"),
                            Literal("commits"),
                            Opaque(&v.sha),
                            Literal("statuses"),
                        ],
                        &[
                            ("page", &v.page.to_string()),
                            ("per_page", &v.per_page.to_string()),
                        ],
                        None,
                    )
                    .await?;
                Ok(
                    json!({"project":project,"sha":v.sha,"statuses":array(&r.body)?,"next_page":r.next_page}),
                )
            }
            _ => Err(HandError::Invalid("unknown GitLab CI operation".into())),
        }?;
        Ok(api.client.annotate(result))
    }
}
