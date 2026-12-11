use super::*;

fn workflow_run(item: &Value) -> Value {
    json!({"id":number(&item["id"]),"name":text(&item["name"]),
        "head_branch":text(&item["head_branch"]),"head_sha":text(&item["head_sha"]),
        "status":text(&item["status"]),"conclusion":item["conclusion"],
        "event":text(&item["event"]),"html_url":text(&item["html_url"])})
}

fn workflow_filters<'a>(
    v: &'a ci::WorkflowRuns,
    page: &'a str,
    per_page: &'a str,
) -> Vec<(&'static str, &'a str)> {
    let mut query = vec![("per_page", per_page), ("page", page)];
    if let Some(branch) = v.branch.as_deref().filter(|value| !value.is_empty()) {
        query.push(("branch", branch));
    }
    if let Some(status) = v.status.as_deref().filter(|value| !value.is_empty()) {
        query.push(("status", status));
    }
    query
}

fn valid_workflow(name: &str) -> Result<&str, HandError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(HandError::Invalid("workflow_id must not be empty".into()));
    }
    Ok(name)
}

type DispatchFields<'a> = (&'a str, &'a str, serde_json::Map<String, Value>, Value);

fn dispatch_fields(v: &ci::DispatchWorkflow) -> Result<DispatchFields<'_>, HandError> {
    let workflow = v.workflow_id.trim();
    let reference = v.ref_name.trim();
    if workflow.is_empty() || reference.is_empty() {
        return Err(HandError::Invalid(
            "workflow_id and ref must not be empty".into(),
        ));
    }
    let inputs = v.inputs.clone().unwrap_or_default();
    let mut payload = json!({"ref":reference});
    if !inputs.is_empty() {
        payload["inputs"] = json!(inputs);
    }
    Ok((workflow, reference, inputs, payload))
}

fn artifact_result(
    repository: &str,
    v: &ci::WorkflowFiles,
    response: &JsonResponse,
) -> Result<Value, HandError> {
    let files = objects(&response.body, "artifacts")?
        .map(|item| {
            json!({"id":number(&item["id"]),"name":text(&item["name"]),
            "size_in_bytes":number(&item["size_in_bytes"]),
            "expired":item["expired"].as_bool().unwrap_or(false),
            "created_at":text(&item["created_at"]),"expires_at":text(&item["expires_at"])})
        })
        .collect::<Vec<_>>();
    Ok(json!({"repository":repository,"run_id":v.run_id,
        "total_count":response.body["total_count"].as_i64().unwrap_or(files.len() as i64),
        "files":files,"page":v.page}))
}

impl Api<'_> {
    async fn execute_ci_reads(
        &self,
        repository: &str,
        operation: CiOperation,
    ) -> Result<Value, HandError> {
        match operation {
            CiOperation::CheckRuns(v) => self.check_runs(repository, v).await,
            CiOperation::WorkflowRuns(v) => self.workflow_runs(repository, v).await,
            CiOperation::WorkflowJobs(v) => self.workflow_jobs(repository, v).await,
            CiOperation::WorkflowFiles(v) => self.workflow_files(repository, v).await,
            CiOperation::WorkflowJobLog(v) => self.workflow_job_log(repository, v).await,
            CiOperation::DownloadWorkflowFile(v) => {
                self.download_workflow_file(repository, v).await
            }
            _ => Err(HandError::Invalid("unknown GitHub CI operation".into())),
        }
    }

    async fn execute_ci_writes(
        &self,
        repository: &str,
        operation: CiOperation,
    ) -> Result<Value, HandError> {
        match operation {
            CiOperation::EnableWorkflow(v) => self.enable_workflow(repository, v).await,
            CiOperation::DispatchWorkflow(v) => self.dispatch_workflow(repository, v).await,
            CiOperation::RerunWorkflowJob(v) => self.rerun_workflow_job(repository, v).await,
            CiOperation::RerunFailedWorkflowJobs(v) => {
                self.rerun_failed_workflow_jobs(repository, v).await
            }
            CiOperation::RerunWorkflowRun(v) => self.rerun_workflow_run(repository, v).await,
            CiOperation::CancelWorkflowRun(v) => self.cancel_workflow_run(repository, v).await,
            _ => Err(HandError::Invalid("unknown GitHub CI operation".into())),
        }
    }
}
impl Api<'_> {
    async fn check_runs(&self, repository: &str, v: ci::CheckRuns) -> Result<Value, HandError> {
        let r = self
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

    async fn workflow_runs(
        &self,
        repository: &str,
        v: ci::WorkflowRuns,
    ) -> Result<Value, HandError> {
        let page = v.page.max(1).to_string();
        let per_page = v.per_page.clamp(1, 100).to_string();
        let query = workflow_filters(&v, &page, &per_page);
        let response = self
            .call(
                Method::GET,
                &[Literal("actions"), Literal("runs")],
                &query,
                None,
            )
            .await?;
        let runs = objects(&response.body, "workflow_runs")?
            .map(workflow_run)
            .collect::<Vec<_>>();
        Ok(json!({"repository":repository,"workflow_runs":runs,"page":v.page}))
    }

    async fn workflow_jobs(
        &self,
        repository: &str,
        v: ci::WorkflowJobs,
    ) -> Result<Value, HandError> {
        let r = self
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

    async fn workflow_files(
        &self,
        repository: &str,
        v: ci::WorkflowFiles,
    ) -> Result<Value, HandError> {
        let page = v.page.max(1).to_string();
        let per_page = v.per_page.clamp(1, 100).to_string();
        let response = self
            .call(
                Method::GET,
                &[
                    Literal("actions"),
                    Literal("runs"),
                    Literal(&v.run_id.to_string()),
                    Literal("artifacts"),
                ],
                &[("per_page", &per_page), ("page", &page)],
                None,
            )
            .await?;
        artifact_result(repository, &v, &response)
    }

    async fn workflow_job_log(
        &self,
        repository: &str,
        v: ci::WorkflowJobLog,
    ) -> Result<Value, HandError> {
        let max = v.max_chars.clamp(1, 500_000) as usize;
        let data = self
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

    async fn download_workflow_file(
        &self,
        repository: &str,
        v: ci::DownloadWorkflowFile,
    ) -> Result<Value, HandError> {
        let data = self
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

    async fn enable_workflow(
        &self,
        repository: &str,
        v: ci::EnableWorkflow,
    ) -> Result<Value, HandError> {
        let workflow = valid_workflow(&v.workflow_id)?;
        let response = self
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
        Ok(json!({"repository":repository,"workflow_id":workflow,
            "status":response.status,"enabled":matches!(response.status,200|204)}))
    }

    fn workflow_dispatch_result(
        repository: &str,
        workflow: &str,
        reference: &str,
        inputs: serde_json::Map<String, Value>,
        status: u16,
    ) -> Value {
        json!({"repository":repository,"workflow_id":workflow,"ref":reference,
        "inputs":inputs,"status":status,"dispatched":matches!(status,201|204)})
    }

    async fn dispatch_request(
        &self,
        workflow: &str,
        payload: &Value,
    ) -> Result<JsonResponse, HandError> {
        self.call(
            Method::POST,
            &[
                Literal("actions"),
                Literal("workflows"),
                Opaque(workflow),
                Literal("dispatches"),
            ],
            &[],
            Some(payload),
        )
        .await
    }

    async fn dispatch_workflow(
        &self,
        repository: &str,
        v: ci::DispatchWorkflow,
    ) -> Result<Value, HandError> {
        let (workflow, reference, inputs, payload) = dispatch_fields(&v)?;
        let response = self.dispatch_request(workflow, &payload).await?;
        Ok(Self::workflow_dispatch_result(
            repository,
            workflow,
            reference,
            inputs,
            response.status,
        ))
    }

    async fn rerun_workflow_job(
        &self,
        repository: &str,
        v: ci::RerunWorkflowJob,
    ) -> Result<Value, HandError> {
        let r = self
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

    async fn rerun_failed_workflow_jobs(
        &self,
        repository: &str,
        v: ci::RerunFailedWorkflowJobs,
    ) -> Result<Value, HandError> {
        self.run_action(repository, v.run_id, "rerun-failed-jobs")
            .await
    }

    async fn rerun_workflow_run(
        &self,
        repository: &str,
        v: ci::RerunWorkflowRun,
    ) -> Result<Value, HandError> {
        self.run_action(repository, v.run_id, "rerun").await
    }

    async fn cancel_workflow_run(
        &self,
        repository: &str,
        v: ci::CancelWorkflowRun,
    ) -> Result<Value, HandError> {
        self.run_action(repository, v.run_id, "cancel").await
    }
    pub(super) async fn execute_ci(
        &self,
        repository: &str,
        operation: CiOperation,
    ) -> Result<Value, HandError> {
        if operation.is_read() {
            self.execute_ci_reads(repository, operation).await
        } else {
            self.execute_ci_writes(repository, operation).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workflow_dispatch_keeps_inputs_and_selected_ref() {
        let request: ci::DispatchWorkflow = serde_json::from_value(json!({
            "account_id":"a","repository":"o/r","workflow_id":" ci.yml ",
            "ref":"main","inputs":{"dry_run":"true"}
        }))
        .unwrap();
        let (workflow, reference, inputs, payload) = dispatch_fields(&request).unwrap();
        assert_eq!((workflow, reference), ("ci.yml", "main"));
        assert_eq!(payload["inputs"], json!(inputs));
    }

    #[test]
    fn dispatch_rejects_missing_ref() {
        let request: ci::DispatchWorkflow = serde_json::from_value(json!({
            "account_id":"a","repository":"o/r","workflow_id":"ci.yml","ref":""
        }))
        .unwrap();
        assert!(dispatch_fields(&request).is_err());
    }
}
