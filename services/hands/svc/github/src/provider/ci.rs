use super::GitHub;
use briareus_git::{
    ci::{CiOperation, log_tail},
    files::binary_result,
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp,
    http::{
        ApiSegment::{self, Literal, Opaque},
        JsonResponse,
    },
};
use reqwest::Method;
use serde_json::{Value, json};

pub(super) struct Api<'a> {
    pub(super) http: JsonHttp,
    pub(super) owner: &'a str,
    pub(super) repo: &'a str,
}
impl Api<'_> {
    pub(super) async fn call(
        &self,
        method: Method,
        path: &[ApiSegment<'_>],
        query: &[(&str, &str)],
        payload: Option<&Value>,
    ) -> Result<JsonResponse, HandError> {
        let mut segments = vec![Literal("repos"), Literal(self.owner), Literal(self.repo)];
        segments.extend_from_slice(path);
        self.http
            .json_response(method, &segments, query, payload)
            .await
    }
    async fn bytes(&self, path: &[ApiSegment<'_>], max: usize) -> Result<Vec<u8>, HandError> {
        let mut segments = vec![Literal("repos"), Literal(self.owner), Literal(self.repo)];
        segments.extend_from_slice(path);
        self.http.read_resource_bytes(&segments, &[], max).await
    }
    async fn run_action(&self, repo: &str, id: i64, action: &str) -> Result<Value, HandError> {
        let r = self
            .call(
                Method::POST,
                &[
                    Literal("actions"),
                    Literal("runs"),
                    Literal(&id.to_string()),
                    Literal(action),
                ],
                &[],
                None,
            )
            .await?;
        Ok(json!({"repository":repo,"run_id":id,"status":r.status}))
    }
}
fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn number(v: &Value) -> i64 {
    v.as_i64().unwrap_or_default()
}
fn objects<'a>(v: &'a Value, key: &str) -> Result<impl Iterator<Item = &'a Value>, HandError> {
    if !v.is_object() {
        return Err(HandError::InvalidResponse);
    }
    Ok(v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v.is_object()))
}
impl GitHub {
    pub(super) async fn ci_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: CiOperation,
    ) -> Result<Value, HandError> {
        let repository = operation.repository().trim().to_owned();
        let (owner, repo) = repository
            .split_once('/')
            .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'))
            .ok_or_else(|| HandError::Invalid("repository must be owner/name".into()))?;
        let selected_public = briareus_git::read::public_selector(operation.account_id());
        let (http, public) = if operation.is_read() {
            self.read_client(directory, operation.account_id(), owner, repo)
                .await?
        } else {
            (
                self.write_client(directory, operation.account_id(), owner, repo)
                    .await?,
                false,
            )
        };
        let api = Api { http, owner, repo };
        let fallback = public && !selected_public;
        let result = match operation {
            CiOperation::CheckRuns(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("commits"),
                            Opaque(&v.ref_name),
                            Literal("check-runs"),
                        ],
                        &[("per_page", "100")],
                        None,
                    )
                    .await?;
                let checks=objects(&r.body,"check_runs")?.map(|x|json!({"name":text(&x["name"]),"status":text(&x["status"]),"conclusion":x["conclusion"],"app":text(&x["app"]["slug"]),"details_url":text(&x["details_url"])})).collect::<Vec<_>>();
                Ok(json!({"repository":repository,"ref":v.ref_name,"check_runs":checks}))
            }
            CiOperation::WorkflowRuns(v) => {
                let page = v.page.max(1).to_string();
                let per = v.per_page.clamp(1, 100).to_string();
                let mut q = vec![("per_page", per.as_str()), ("page", page.as_str())];
                if let Some(x) = v.branch.as_deref().filter(|x| !x.is_empty()) {
                    q.push(("branch", x));
                }
                if let Some(x) = v.status.as_deref().filter(|x| !x.is_empty()) {
                    q.push(("status", x));
                }
                let r = api
                    .call(
                        Method::GET,
                        &[Literal("actions"), Literal("runs")],
                        &q,
                        None,
                    )
                    .await?;
                let runs=objects(&r.body,"workflow_runs")?.map(|x|json!({"id":number(&x["id"]),"name":text(&x["name"]),"head_branch":text(&x["head_branch"]),"head_sha":text(&x["head_sha"]),"status":text(&x["status"]),"conclusion":x["conclusion"],"event":text(&x["event"]),"html_url":text(&x["html_url"])})).collect::<Vec<_>>();
                Ok(json!({"repository":repository,"workflow_runs":runs,"page":v.page}))
            }
            CiOperation::WorkflowJobs(v) => {
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("actions"),
                            Literal("runs"),
                            Literal(&v.run_id.to_string()),
                            Literal("jobs"),
                        ],
                        &[("per_page", "100")],
                        None,
                    )
                    .await?;
                let jobs=objects(&r.body,"jobs")?.map(|x|json!({"id":number(&x["id"]),"name":text(&x["name"]),"status":text(&x["status"]),"conclusion":x["conclusion"],"html_url":text(&x["html_url"])})).collect::<Vec<_>>();
                Ok(json!({"repository":repository,"run_id":v.run_id,"jobs":jobs}))
            }
            CiOperation::WorkflowFiles(v) => {
                let page = v.page.max(1).to_string();
                let per = v.per_page.clamp(1, 100).to_string();
                let r = api
                    .call(
                        Method::GET,
                        &[
                            Literal("actions"),
                            Literal("runs"),
                            Literal(&v.run_id.to_string()),
                            Literal("artifacts"),
                        ],
                        &[("per_page", &per), ("page", &page)],
                        None,
                    )
                    .await?;
                let files=objects(&r.body,"artifacts")?.map(|x|json!({"id":number(&x["id"]),"name":text(&x["name"]),"size_in_bytes":number(&x["size_in_bytes"]),"expired":x["expired"].as_bool().unwrap_or(false),"created_at":text(&x["created_at"]),"expires_at":text(&x["expires_at"])})).collect::<Vec<_>>();
                Ok(
                    json!({"repository":repository,"run_id":v.run_id,"total_count":r.body["total_count"].as_i64().unwrap_or(files.len() as i64),"files":files,"page":v.page}),
                )
            }
            CiOperation::WorkflowJobLog(v) => {
                let max = v.max_chars.clamp(1, 500_000) as usize;
                let data = api
                    .bytes(
                        &[
                            Literal("actions"),
                            Literal("jobs"),
                            Literal(&v.job_id.to_string()),
                            Literal("logs"),
                        ],
                        8 * 1024 * 1024,
                    )
                    .await?;
                let text = String::from_utf8_lossy(&data);
                let (tail, truncated) = log_tail(&text, max);
                Ok(
                    json!({"repository":repository,"job_id":v.job_id,"log":tail,"tail_chars":max,"truncated":truncated,"downloaded_bytes":data.len()}),
                )
            }
            CiOperation::DownloadWorkflowFile(v) => {
                let data = api
                    .bytes(
                        &[
                            Literal("actions"),
                            Literal("artifacts"),
                            Literal(&v.workflow_file_id.to_string()),
                            Literal("zip"),
                        ],
                        v.max_bytes.clamp(1, 16 * 1024 * 1024) as usize,
                    )
                    .await?;
                let mut result = binary_result(&data);
                result["repository"] = json!(repository);
                result["workflow_file_id"] = json!(v.workflow_file_id);
                Ok(result)
            }
            CiOperation::EnableWorkflow(v) => {
                let workflow = v.workflow_id.trim();
                if workflow.is_empty() {
                    return Err(HandError::Invalid("workflow_id must not be empty".into()));
                }
                let r = api
                    .call(
                        Method::PUT,
                        &[
                            Literal("actions"),
                            Literal("workflows"),
                            Opaque(workflow),
                            Literal("enable"),
                        ],
                        &[],
                        None,
                    )
                    .await?;
                Ok(
                    json!({"repository":repository,"workflow_id":workflow,"status":r.status,"enabled":matches!(r.status,200|204)}),
                )
            }
            CiOperation::DispatchWorkflow(v) => {
                let workflow = v.workflow_id.trim();
                let reference = v.ref_name.trim();
                if workflow.is_empty() || reference.is_empty() {
                    return Err(HandError::Invalid(
                        "workflow_id and ref must not be empty".into(),
                    ));
                }
                let inputs = v.inputs.unwrap_or_default();
                let mut payload = json!({"ref":reference});
                if !inputs.is_empty() {
                    payload["inputs"] = json!(inputs);
                }
                let r = api
                    .call(
                        Method::POST,
                        &[
                            Literal("actions"),
                            Literal("workflows"),
                            Opaque(workflow),
                            Literal("dispatches"),
                        ],
                        &[],
                        Some(&payload),
                    )
                    .await?;
                Ok(
                    json!({"repository":repository,"workflow_id":workflow,"ref":reference,"inputs":inputs,"status":r.status,"dispatched":matches!(r.status,201|204)}),
                )
            }
            CiOperation::RerunWorkflowJob(v) => {
                let r = api
                    .call(
                        Method::POST,
                        &[
                            Literal("actions"),
                            Literal("jobs"),
                            Literal(&v.job_id.to_string()),
                            Literal("rerun"),
                        ],
                        &[],
                        None,
                    )
                    .await?;
                Ok(json!({"repository":repository,"job_id":v.job_id,"status":r.status}))
            }
            CiOperation::RerunFailedWorkflowJobs(v) => {
                api.run_action(&repository, v.run_id, "rerun-failed-jobs")
                    .await
            }
            CiOperation::RerunWorkflowRun(v) => {
                api.run_action(&repository, v.run_id, "rerun").await
            }
            CiOperation::CancelWorkflowRun(v) => {
                api.run_action(&repository, v.run_id, "cancel").await
            }
            _ => Err(HandError::Invalid("unknown GitHub CI operation".into())),
        }?;
        let mut result = result;
        if fallback {
            result["access_mode"] = json!("public_read_fallback");
        }
        Ok(result)
    }
}
