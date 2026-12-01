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
impl CiOperation {
    pub fn parse(provider: Provider, name: &str, args: Value) -> Result<Self, HandError> {
        fn parse<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, HandError> {
            serde_json::from_value(args)
                .map_err(|_| HandError::Invalid("invalid CI arguments".into()))
        }
        Ok(match (provider, name) {
            (Provider::GitHub, "check_runs") => Self::CheckRuns(parse(args)?),
            (Provider::GitHub, "workflow_runs") => Self::WorkflowRuns(parse(args)?),
            (Provider::GitHub, "workflow_jobs") => Self::WorkflowJobs(parse(args)?),
            (Provider::GitHub, "workflow_files") => Self::WorkflowFiles(parse(args)?),
            (Provider::GitHub, "workflow_job_log") => Self::WorkflowJobLog(parse(args)?),
            (Provider::GitHub, "download_workflow_file") => {
                Self::DownloadWorkflowFile(parse(args)?)
            }
            (Provider::GitHub, "enable_workflow") => Self::EnableWorkflow(parse(args)?),
            (Provider::GitHub, "dispatch_workflow") => Self::DispatchWorkflow(parse(args)?),
            (Provider::GitHub, "rerun_workflow_job") => Self::RerunWorkflowJob(parse(args)?),
            (Provider::GitHub, "rerun_failed_workflow_jobs") => {
                Self::RerunFailedWorkflowJobs(parse(args)?)
            }
            (Provider::GitHub, "rerun_workflow_run") => Self::RerunWorkflowRun(parse(args)?),
            (Provider::GitHub, "cancel_workflow_run") => Self::CancelWorkflowRun(parse(args)?),
            (Provider::GitLab, "list_pipelines") => Self::ListPipelines(parse(args)?),
            (Provider::GitLab, "list_pipeline_jobs") => Self::ListPipelineJobs(parse(args)?),
            (Provider::GitLab, "get_pipeline") => Self::GetPipeline(parse(args)?),
            (Provider::GitLab, "get_job") => Self::GetJob(parse(args)?),
            (Provider::GitLab, "control_job") => Self::ControlJob(parse(args)?),
            (Provider::GitLab, "job_trace") => Self::JobTrace(parse(args)?),
            (Provider::GitLab, "retry_pipeline") => Self::RetryPipeline(parse(args)?),
            (Provider::GitLab, "cancel_pipeline") => Self::CancelPipeline(parse(args)?),
            (Provider::GitLab, "create_pipeline") => Self::CreatePipeline(parse(args)?),
            (Provider::GitLab, "download_job_artifacts") => {
                Self::DownloadJobArtifacts(parse(args)?)
            }
            (Provider::GitLab, "list_commit_statuses") => Self::ListCommitStatuses(parse(args)?),
            _ => return Err(HandError::Invalid("unknown CI operation".into())),
        })
    }
    pub fn tools(provider: Provider) -> &'static [&'static str] {
        match provider {
            Provider::GitHub => &[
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
            ],
            Provider::GitLab => &[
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
            ],
        }
    }
    pub fn account_id(&self) -> &str {
        match self {
            Self::CheckRuns(x) => &x.account_id,
            Self::WorkflowRuns(x) => &x.account_id,
            Self::WorkflowJobs(x) => &x.account_id,
            Self::WorkflowFiles(x) => &x.account_id,
            Self::WorkflowJobLog(x) => &x.account_id,
            Self::DownloadWorkflowFile(x) => &x.account_id,
            Self::EnableWorkflow(x) => &x.account_id,
            Self::DispatchWorkflow(x) => &x.account_id,
            Self::RerunWorkflowJob(x) => &x.account_id,
            Self::RerunFailedWorkflowJobs(x) => &x.account_id,
            Self::RerunWorkflowRun(x) => &x.account_id,
            Self::CancelWorkflowRun(x) => &x.account_id,
            Self::ListPipelines(x) => &x.account_id,
            Self::ListPipelineJobs(x) => &x.account_id,
            Self::GetPipeline(x) => &x.account_id,
            Self::GetJob(x) => &x.account_id,
            Self::ControlJob(x) => &x.account_id,
            Self::JobTrace(x) => &x.account_id,
            Self::RetryPipeline(x) => &x.account_id,
            Self::CancelPipeline(x) => &x.account_id,
            Self::CreatePipeline(x) => &x.account_id,
            Self::DownloadJobArtifacts(x) => &x.account_id,
            Self::ListCommitStatuses(x) => &x.account_id,
        }
    }
    pub fn repository(&self) -> &str {
        match self {
            Self::CheckRuns(x) => &x.repository,
            Self::WorkflowRuns(x) => &x.repository,
            Self::WorkflowJobs(x) => &x.repository,
            Self::WorkflowFiles(x) => &x.repository,
            Self::WorkflowJobLog(x) => &x.repository,
            Self::DownloadWorkflowFile(x) => &x.repository,
            Self::EnableWorkflow(x) => &x.repository,
            Self::DispatchWorkflow(x) => &x.repository,
            Self::RerunWorkflowJob(x) => &x.repository,
            Self::RerunFailedWorkflowJobs(x) => &x.repository,
            Self::RerunWorkflowRun(x) => &x.repository,
            Self::CancelWorkflowRun(x) => &x.repository,
            Self::ListPipelines(x) => &x.project,
            Self::ListPipelineJobs(x) => &x.project,
            Self::GetPipeline(x) => &x.project,
            Self::GetJob(x) => &x.project,
            Self::ControlJob(x) => &x.project,
            Self::JobTrace(x) => &x.repository,
            Self::RetryPipeline(x) => &x.repository,
            Self::CancelPipeline(x) => &x.repository,
            Self::CreatePipeline(x) => &x.project,
            Self::DownloadJobArtifacts(x) => &x.project,
            Self::ListCommitStatuses(x) => &x.project,
        }
    }
    pub fn is_read(&self) -> bool {
        matches!(
            self,
            Self::CheckRuns(_)
                | Self::WorkflowRuns(_)
                | Self::WorkflowJobs(_)
                | Self::WorkflowFiles(_)
                | Self::WorkflowJobLog(_)
                | Self::DownloadWorkflowFile(_)
                | Self::ListPipelines(_)
                | Self::ListPipelineJobs(_)
                | Self::GetPipeline(_)
                | Self::GetJob(_)
                | Self::JobTrace(_)
                | Self::DownloadJobArtifacts(_)
                | Self::ListCommitStatuses(_)
        )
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
