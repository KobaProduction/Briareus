use super::*;

fn pipeline_query<'a>(
    v: &'a ci::ListPipelines,
    page: &'a str,
    per_page: &'a str,
) -> Vec<(&'static str, &'a str)> {
    let mut query = vec![
        ("page", page),
        ("per_page", per_page),
        ("order_by", "id"),
        ("sort", "desc"),
    ];
    if !v.ref_name.is_empty() {
        query.push(("ref", &v.ref_name));
    }
    if !v.status.is_empty() {
        query.push(("status", &v.status));
    }
    query
}

fn new_pipeline_payload(v: ci::CreatePipeline) -> Value {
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
    payload
}

fn valid_trace_limit(max: i64) -> Result<usize, HandError> {
    if !(1..=2_000_000).contains(&max) {
        return Err(HandError::Invalid(
            "max_chars must be between 1 and 2000000".into(),
        ));
    }
    Ok(max as usize)
}

fn artifact_path<'a>(id: &'a str, path: &'a str) -> Result<Vec<ApiSegment<'a>>, HandError> {
    let mut segments = vec![Literal("jobs"), Literal(id), Literal("artifacts")];
    if !path.is_empty() {
        if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Err(HandError::Invalid(
                "artifact path must be a relative file path".into(),
            ));
        }
        segments.extend(path.split('/').map(Literal));
    }
    Ok(segments)
}

impl Api<'_> {
    async fn job_log(&self, id: i64) -> Result<String, HandError> {
        let id = id.to_string();
        self.client
            .raw_client()
            .read_text(
                &[
                    Literal("projects"),
                    Opaque(self.project.trim()),
                    Literal("jobs"),
                    Literal(&id),
                    Literal("trace"),
                ],
                &[],
                16 * 1024 * 1024,
            )
            .await
    }

    async fn artifact_bytes(&self, v: &ci::DownloadJobArtifacts) -> Result<Vec<u8>, HandError> {
        if !(1..=16 * 1024 * 1024).contains(&v.max_bytes) {
            return Err(HandError::Invalid("invalid download size limit".into()));
        }
        let id = v.job_id.to_string();
        let path = artifact_path(&id, &v.path)?;
        self.bytes(&path, v.max_bytes as usize).await
    }
}
impl Api<'_> {
    async fn list_pipelines(&self, v: ci::ListPipelines) -> Result<Value, HandError> {
        let page = v.page.to_string();
        let per_page = v.per_page.to_string();
        let query = pipeline_query(&v, &page, &per_page);
        let response = self
            .call(Method::GET, &[Literal("pipelines")], &query, None)
            .await?;
        Ok(
            json!({"profile_id":self.client.account_id,"project":self.project,
        "pipelines":array(&response.body)?,"next_page":response.next_page}),
        )
    }

    fn pipeline_jobs_result(
        &self,
        v: &ci::ListPipelineJobs,
        response: JsonResponse,
    ) -> Result<Value, HandError> {
        Ok(
            json!({"profile_id":self.client.account_id,"project":self.project,
            "pipeline_id":v.pipeline_id,"jobs":array(&response.body)?,
            "next_page":response.next_page}),
        )
    }

    async fn list_pipeline_jobs(&self, v: ci::ListPipelineJobs) -> Result<Value, HandError> {
        let response = self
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
        self.pipeline_jobs_result(&v, response)
    }

    async fn get_pipeline(&self, v: ci::GetPipeline) -> Result<Value, HandError> {
        let r = self
            .call(
                Method::GET,
                &[Literal("pipelines"), Literal(&v.pipeline_id.to_string())],
                &[],
                None,
            )
            .await?;
        Ok(json!({"project":self.project,"pipeline":r.body}))
    }

    async fn get_job(&self, v: ci::GetJob) -> Result<Value, HandError> {
        let r = self
            .call(
                Method::GET,
                &[Literal("jobs"), Literal(&v.job_id.to_string())],
                &[],
                None,
            )
            .await?;
        Ok(json!({"project":self.project,"job":r.body}))
    }

    async fn control_job(&self, v: ci::ControlJob) -> Result<Value, HandError> {
        let r = self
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
        Ok(json!({"project":self.project,"job":r.body}))
    }

    async fn retry_pipeline(&self, v: ci::RetryPipeline) -> Result<Value, HandError> {
        self.run_action(v.run_id, "retry").await
    }

    async fn cancel_pipeline(&self, v: ci::CancelPipeline) -> Result<Value, HandError> {
        self.run_action(v.run_id, "cancel").await
    }

    async fn create_pipeline(&self, v: ci::CreatePipeline) -> Result<Value, HandError> {
        let payload = new_pipeline_payload(v);
        let response = self
            .call(Method::POST, &[Literal("pipeline")], &[], Some(&payload))
            .await?;
        Ok(json!({"project":self.project,"pipeline":response.body}))
    }

    async fn job_trace(&self, v: ci::JobTrace) -> Result<Value, HandError> {
        let max = valid_trace_limit(v.max_chars)?;
        let data = self.job_log(v.job_id).await?;
        let (tail, truncated) = log_tail(&data, max);
        Ok(
            json!({"profile_id":self.client.account_id,"project":self.project,
        "job_id":v.job_id,"truncated":truncated,"trace_tail":tail}),
        )
    }

    async fn download_job_artifacts(
        &self,
        v: ci::DownloadJobArtifacts,
    ) -> Result<Value, HandError> {
        let data = self.artifact_bytes(&v).await?;
        let mut result = binary_result(&data);
        result["project"] = json!(self.project);
        result["job_id"] = json!(v.job_id);
        result["path"] = json!(v.path);
        Ok(result)
    }

    async fn list_commit_statuses(&self, v: ci::ListCommitStatuses) -> Result<Value, HandError> {
        let response = self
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
        Ok(json!({"project":self.project,"sha":v.sha,
        "statuses":array(&response.body)?,"next_page":response.next_page}))
    }
    pub(super) async fn execute_ci(&self, operation: CiOperation) -> Result<Value, HandError> {
        match operation {
            CiOperation::ListPipelines(v) => self.list_pipelines(v).await,
            CiOperation::ListPipelineJobs(v) => self.list_pipeline_jobs(v).await,
            CiOperation::GetPipeline(v) => self.get_pipeline(v).await,
            CiOperation::GetJob(v) => self.get_job(v).await,
            CiOperation::ControlJob(v) => self.control_job(v).await,
            CiOperation::RetryPipeline(v) => self.retry_pipeline(v).await,
            CiOperation::CancelPipeline(v) => self.cancel_pipeline(v).await,
            CiOperation::CreatePipeline(v) => self.create_pipeline(v).await,
            CiOperation::JobTrace(v) => self.job_trace(v).await,
            CiOperation::DownloadJobArtifacts(v) => self.download_job_artifacts(v).await,
            CiOperation::ListCommitStatuses(v) => self.list_commit_statuses(v).await,
            _ => Err(HandError::Invalid("unknown GitLab CI operation".into())),
        }
    }
}

#[cfg(test)]
mod ci_contracts {
    use super::*;

    #[test]
    fn artifact_path_must_be_relative_and_non_traversing() {
        for path in ["/absolute", "a//b", "a/./b", "a/../b", "../secret"] {
            assert!(artifact_path("4", path).is_err(), "{path}");
        }
        assert!(artifact_path("4", "logs/output.txt").is_ok());
        assert!(artifact_path("4", "").is_ok());
    }

    #[test]
    fn job_trace_budget_rejects_unbounded_requests() {
        assert!(valid_trace_limit(0).is_err());
        assert!(valid_trace_limit(2_000_001).is_err());
        assert_eq!(valid_trace_limit(2_000_000).unwrap(), 2_000_000);
    }
}
