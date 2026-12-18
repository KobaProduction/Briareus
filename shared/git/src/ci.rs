//! Existing provider CI input contracts.
use crate::domain::Provider;
use briareus_hand_core::HandError;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckRuns {
    pub account_id: String,
    pub repository: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowRuns {
    pub account_id: String,
    pub repository: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default = "default_30")]
    pub per_page: i64,
    #[serde(default = "default_1")]
    pub page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowJobs {
    pub account_id: String,
    pub repository: String,
    pub run_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowFiles {
    pub account_id: String,
    pub repository: String,
    pub run_id: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
    #[serde(default = "default_1")]
    pub page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowJobLog {
    pub account_id: String,
    pub repository: String,
    pub job_id: i64,
    #[serde(default = "default_100000")]
    pub max_chars: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadWorkflowFile {
    pub account_id: String,
    pub repository: String,
    pub workflow_file_id: i64,
    #[serde(default = "default_8388608")]
    pub max_bytes: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnableWorkflow {
    pub account_id: String,
    pub repository: String,
    pub workflow_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchWorkflow {
    pub account_id: String,
    pub repository: String,
    pub workflow_id: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
    #[serde(default)]
    pub inputs: Option<serde_json::Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RerunWorkflowJob {
    pub account_id: String,
    pub repository: String,
    pub job_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RerunFailedWorkflowJobs {
    pub account_id: String,
    pub repository: String,
    pub run_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RerunWorkflowRun {
    pub account_id: String,
    pub repository: String,
    pub run_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelWorkflowRun {
    pub account_id: String,
    pub repository: String,
    pub run_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListPipelines {
    pub account_id: String,
    pub project: String,
    #[serde(default)]
    #[serde(rename = "ref")]
    pub ref_name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default = "default_1")]
    pub page: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListPipelineJobs {
    pub account_id: String,
    pub project: String,
    pub pipeline_id: i64,
    #[serde(default = "default_1")]
    pub page: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetPipeline {
    pub account_id: String,
    pub project: String,
    pub pipeline_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetJob {
    pub account_id: String,
    pub project: String,
    pub job_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlJob {
    pub account_id: String,
    pub project: String,
    pub job_id: i64,
    pub action: JobAction,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobTrace {
    pub account_id: String,
    pub repository: String,
    pub job_id: i64,
    #[serde(default = "default_100000")]
    pub max_chars: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryPipeline {
    pub account_id: String,
    pub repository: String,
    pub run_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelPipeline {
    pub account_id: String,
    pub repository: String,
    pub run_id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePipeline {
    pub account_id: String,
    pub project: String,
    #[serde(rename = "ref")]
    pub ref_name: String,
    #[serde(default)]
    pub variables: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    pub inputs: Option<serde_json::Map<String, Value>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadJobArtifacts {
    pub account_id: String,
    pub project: String,
    pub job_id: i64,
    #[serde(default)]
    pub path: String,
    #[serde(default = "default_8388608")]
    pub max_bytes: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListCommitStatuses {
    pub account_id: String,
    pub project: String,
    pub sha: String,
    #[serde(default = "default_1")]
    pub page: i64,
    #[serde(default = "default_100")]
    pub per_page: i64,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobAction {
    Retry,
    Cancel,
    Play,
}
impl JobAction {
    pub fn action(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::Cancel => "cancel",
            Self::Play => "play",
        }
    }
}
fn default_30() -> i64 {
    30
}
fn default_1() -> i64 {
    1
}
fn default_100() -> i64 {
    100
}
fn default_100000() -> i64 {
    100000
}
fn default_8388608() -> i64 {
    8388608
}
pub enum CiOperation {
    CheckRuns(CheckRuns),
    WorkflowRuns(WorkflowRuns),
    WorkflowJobs(WorkflowJobs),
    WorkflowFiles(WorkflowFiles),
    WorkflowJobLog(WorkflowJobLog),
    DownloadWorkflowFile(DownloadWorkflowFile),
    EnableWorkflow(EnableWorkflow),
    DispatchWorkflow(DispatchWorkflow),
    RerunWorkflowJob(RerunWorkflowJob),
    RerunFailedWorkflowJobs(RerunFailedWorkflowJobs),
    RerunWorkflowRun(RerunWorkflowRun),
    CancelWorkflowRun(CancelWorkflowRun),
    ListPipelines(ListPipelines),
    ListPipelineJobs(ListPipelineJobs),
    GetPipeline(GetPipeline),
    GetJob(GetJob),
    ControlJob(ControlJob),
    JobTrace(JobTrace),
    RetryPipeline(RetryPipeline),
    CancelPipeline(CancelPipeline),
    CreatePipeline(CreatePipeline),
    DownloadJobArtifacts(DownloadJobArtifacts),
    ListCommitStatuses(ListCommitStatuses),
}
fn parse_args<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, HandError> {
    serde_json::from_value(args).map_err(|_| HandError::Invalid("invalid CI arguments".into()))
}

fn unknown_operation() -> HandError {
    HandError::Invalid("unknown CI operation".into())
}

const GITHUB_TOOLS: &[&str] = &[
    "check_runs",
    "workflow_runs",
    "workflow_jobs",
    "workflow_files",
    "workflow_job_log",
    "download_workflow_file",
    "enable_workflow",
    "dispatch_workflow",
    "rerun_workflow_job",
    "rerun_failed_workflow_jobs",
    "rerun_workflow_run",
    "cancel_workflow_run",
];
const GITLAB_TOOLS: &[&str] = &[
    "list_pipelines",
    "list_pipeline_jobs",
    "get_pipeline",
    "get_job",
    "control_job",
    "job_trace",
    "retry_pipeline",
    "cancel_pipeline",
    "create_pipeline",
    "download_job_artifacts",
    "list_commit_statuses",
];

struct Target<'a> {
    account_id: &'a str,
    repository: &'a str,
}

impl<'a> Target<'a> {
    fn new(account_id: &'a str, repository: &'a str) -> Self {
        Self {
            account_id,
            repository,
        }
    }
}

impl CiOperation {
    pub fn parse(provider: Provider, name: &str, args: Value) -> Result<Self, HandError> {
        match provider {
            Provider::GitHub => Self::parse_github(name, args),
            Provider::GitLab => Self::parse_gitlab(name, args),
        }
    }

    fn parse_github(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "check_runs" => parse_args(args).map(Self::CheckRuns),
            "workflow_runs" => parse_args(args).map(Self::WorkflowRuns),
            "workflow_jobs" => parse_args(args).map(Self::WorkflowJobs),
            "workflow_files" => parse_args(args).map(Self::WorkflowFiles),
            "workflow_job_log" => parse_args(args).map(Self::WorkflowJobLog),
            "download_workflow_file" => parse_args(args).map(Self::DownloadWorkflowFile),
            "enable_workflow" => parse_args(args).map(Self::EnableWorkflow),
            "dispatch_workflow" => parse_args(args).map(Self::DispatchWorkflow),
            "rerun_workflow_job" => parse_args(args).map(Self::RerunWorkflowJob),
            "rerun_failed_workflow_jobs" => parse_args(args).map(Self::RerunFailedWorkflowJobs),
            "rerun_workflow_run" => parse_args(args).map(Self::RerunWorkflowRun),
            "cancel_workflow_run" => parse_args(args).map(Self::CancelWorkflowRun),
            _ => Err(unknown_operation()),
        }
    }

    fn parse_gitlab(name: &str, args: Value) -> Result<Self, HandError> {
        match name {
            "list_pipelines" => parse_args(args).map(Self::ListPipelines),
            "list_pipeline_jobs" => parse_args(args).map(Self::ListPipelineJobs),
            "get_pipeline" => parse_args(args).map(Self::GetPipeline),
            "get_job" => parse_args(args).map(Self::GetJob),
            "control_job" => parse_args(args).map(Self::ControlJob),
            "job_trace" => parse_args(args).map(Self::JobTrace),
            "retry_pipeline" => parse_args(args).map(Self::RetryPipeline),
            "cancel_pipeline" => parse_args(args).map(Self::CancelPipeline),
            "create_pipeline" => parse_args(args).map(Self::CreatePipeline),
            "download_job_artifacts" => parse_args(args).map(Self::DownloadJobArtifacts),
            "list_commit_statuses" => parse_args(args).map(Self::ListCommitStatuses),
            _ => Err(unknown_operation()),
        }
    }

    pub fn tools(provider: Provider) -> &'static [&'static str] {
        match provider {
            Provider::GitHub => GITHUB_TOOLS,
            Provider::GitLab => GITLAB_TOOLS,
        }
    }

    pub fn account_id(&self) -> &str {
        self.target().account_id
    }

    pub fn repository(&self) -> &str {
        self.target().repository
    }

    fn target(&self) -> Target<'_> {
        self.read_target()
            .or_else(|| self.write_target())
            .expect("every supported CI operation projects its target")
    }

    fn read_target(&self) -> Option<Target<'_>> {
        Some(match self {
            Self::CheckRuns(x) => Target::new(&x.account_id, &x.repository),
            Self::WorkflowRuns(x) => Target::new(&x.account_id, &x.repository),
            Self::WorkflowJobs(x) => Target::new(&x.account_id, &x.repository),
            Self::WorkflowFiles(x) => Target::new(&x.account_id, &x.repository),
            Self::WorkflowJobLog(x) => Target::new(&x.account_id, &x.repository),
            Self::DownloadWorkflowFile(x) => Target::new(&x.account_id, &x.repository),
            Self::ListPipelines(x) => Target::new(&x.account_id, &x.project),
            Self::ListPipelineJobs(x) => Target::new(&x.account_id, &x.project),
            Self::GetPipeline(x) => Target::new(&x.account_id, &x.project),
            Self::GetJob(x) => Target::new(&x.account_id, &x.project),
            Self::JobTrace(x) => Target::new(&x.account_id, &x.repository),
            Self::DownloadJobArtifacts(x) => Target::new(&x.account_id, &x.project),
            Self::ListCommitStatuses(x) => Target::new(&x.account_id, &x.project),
            _ => return None,
        })
    }

    fn write_target(&self) -> Option<Target<'_>> {
        Some(match self {
            Self::EnableWorkflow(x) => Target::new(&x.account_id, &x.repository),
            Self::DispatchWorkflow(x) => Target::new(&x.account_id, &x.repository),
            Self::RerunWorkflowJob(x) => Target::new(&x.account_id, &x.repository),
            Self::RerunFailedWorkflowJobs(x) => Target::new(&x.account_id, &x.repository),
            Self::RerunWorkflowRun(x) => Target::new(&x.account_id, &x.repository),
            Self::CancelWorkflowRun(x) => Target::new(&x.account_id, &x.repository),
            Self::ControlJob(x) => Target::new(&x.account_id, &x.project),
            Self::RetryPipeline(x) => Target::new(&x.account_id, &x.repository),
            Self::CancelPipeline(x) => Target::new(&x.account_id, &x.repository),
            Self::CreatePipeline(x) => Target::new(&x.account_id, &x.project),
            _ => return None,
        })
    }
    pub fn is_read(&self) -> bool {
        self.read_target().is_some()
    }
}

pub fn log_tail(text: &str, max_chars: usize) -> (&str, bool) {
    if let Some((index, _)) = text.char_indices().rev().nth(max_chars) {
        let start = index + text[index..].chars().next().unwrap().len_utf8();
        (&text[start..], true)
    } else {
        (text, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn gitlab_repositories_and_projects_keep_their_existing_wire_keys() {
        assert_target(
            Provider::GitLab,
            "job_trace",
            json!({"account_id":"selected","repository":"team/repo","job_id":1}),
            true,
        );
        assert_target(
            Provider::GitLab,
            "create_pipeline",
            json!({"account_id":"selected","project":"team/repo","ref":"main"}),
            false,
        );
    }

    #[test]
    fn github_catalog_keeps_provider_and_operation_boundaries() {
        let args = json!({"account_id":"selected","repository":"team/repo","run_id":1});
        assert_target(Provider::GitHub, "cancel_workflow_run", args.clone(), false);
        assert!(CiOperation::parse(Provider::GitLab, "cancel_workflow_run", args).is_err());
        assert!(CiOperation::tools(Provider::GitHub).contains(&"cancel_workflow_run"));
        assert!(!CiOperation::tools(Provider::GitLab).contains(&"cancel_workflow_run"));
    }

    fn assert_target(provider: Provider, name: &str, args: Value, read_only: bool) {
        let operation = CiOperation::parse(provider, name, args).unwrap();
        assert_eq!(operation.account_id(), "selected");
        assert_eq!(operation.repository(), "team/repo");
        assert_eq!(operation.is_read(), read_only);
    }
}
