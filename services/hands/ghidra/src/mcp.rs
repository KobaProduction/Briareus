//! Native public MCP facade. The Gateway remains the authorization boundary.
mod response;
pub(crate) use response::failure_category;
use response::{annotate_ghidra, get_help};
mod context;
pub(crate) mod editor;
use context::{checked_native_context, context_requires_open_inventory, require_function_selector};
mod transfers;
use transfers::cleared_worker_queue;
mod jobs;
mod projects;

use axum::http::request::Parts;
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use std::time::Instant;

use briareus_hand_core::{HandError, Telemetry};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::Value;

use crate::{
    catalog::{Catalog, LiveCatalog, LocalTool, Target},
    engine::{Arguments, EngineError},
    project_analysis::ProjectAnalysisJob,
    projects::ProjectPool,
    transfer::{
        ArchiveProject, ExportProgram, ImportFile, ImportFirmwareSection, ImportProgram,
        InventoryFirmware, RestoreProject, Transfers,
    },
};

#[derive(Clone)]
pub struct Ghidra {
    pub catalog: LiveCatalog,
    pub projects: ProjectPool,
    pub telemetry: Telemetry,
    pub transfers: Option<Transfers>,
    pub supervisor: Option<crate::supervisor::Supervisor>,
    pub session_settings: Option<crate::session_settings::SessionSettings>,
    pub jobs: Option<crate::jobs::Jobs>,
    pub user_guidance: Option<(GuidanceRepository, Authority)>,
}

fn string_arg<'a>(args: &'a Arguments, name: &str, required: bool) -> Result<&'a str, EngineError> {
    match args.get(name) {
        Some(Value::String(value)) if !required || !value.trim().is_empty() => Ok(value),
        None if !required => Ok(""),
        _ => Err(EngineError::Invalid("missing or invalid string argument")),
    }
}

fn local_args(args: &Arguments, allowed: &[&str]) -> Result<(), EngineError> {
    if args.keys().any(|name| !allowed.contains(&name.as_str())) {
        return Err(EngineError::Invalid("unknown parameter"));
    }
    Ok(())
}

fn bool_arg(args: &Arguments, name: &str, default: Option<bool>) -> Result<bool, EngineError> {
    match args.get(name) {
        Some(value) => value
            .as_bool()
            .ok_or(EngineError::Invalid("invalid boolean argument")),
        None => default.ok_or(EngineError::Invalid("missing boolean argument")),
    }
}

fn worker_index(args: &Arguments) -> Result<usize, EngineError> {
    args.get("worker_index")
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .ok_or(EngineError::Invalid("worker_index"))
}

fn bypass_job_availability(kind: LocalTool) -> bool {
    matches!(
        kind,
        LocalTool::JobStatus
            | LocalTool::JobRead
            | LocalTool::JobCancel
            | LocalTool::StartScriptJob
            | LocalTool::StartBehaviorJob
            | LocalTool::StartProjectAnalysisJob
            | LocalTool::StartStoredScriptJob
            | LocalTool::JobList
            | LocalTool::JobCapacitySettings
            | LocalTool::SetJobCapacity
            | LocalTool::ListScripts
            | LocalTool::ReadScript
            | LocalTool::SessionInfo
    )
}

fn is_script_tool(kind: LocalTool) -> bool {
    matches!(
        kind,
        LocalTool::ListScripts
            | LocalTool::ReadScript
            | LocalTool::InstallScript
            | LocalTool::StartStoredScriptJob
    )
}

fn is_job_management_tool(kind: LocalTool) -> bool {
    matches!(
        kind,
        LocalTool::FirmwareDependencyClosure
            | LocalTool::VerifyProjectAnalysisJob
            | LocalTool::JobList
            | LocalTool::JobCapacitySettings
            | LocalTool::SetJobCapacity
            | LocalTool::JobDiscardOutput
    )
}

fn is_managed_job_tool(kind: LocalTool) -> bool {
    matches!(
        kind,
        LocalTool::StartScriptJob
            | LocalTool::StartBehaviorJob
            | LocalTool::StartProjectAnalysisJob
            | LocalTool::StartCrossProjectCopyJob
            | LocalTool::JobStatus
            | LocalTool::JobRead
            | LocalTool::JobCancel
    )
}

fn is_transfer_tool(kind: LocalTool) -> bool {
    matches!(
        kind,
        LocalTool::ImportWorkspaceFile
            | LocalTool::InventoryWorkspaceFirmware
            | LocalTool::ImportWorkspaceFirmwareSection
            | LocalTool::ImportWorkspaceProgram
            | LocalTool::RestoreWorkspaceProject
            | LocalTool::ExportProgramToWorkspace
            | LocalTool::ArchiveProjectToWorkspace
    )
}

fn is_worker_tool(kind: LocalTool) -> bool {
    matches!(
        kind,
        LocalTool::RecoverWorker
            | LocalTool::StopWorker
            | LocalTool::StartWorker
            | LocalTool::HeapSettings
            | LocalTool::SetHeap
    )
}
impl Ghidra {
    pub(crate) async fn local(
        &self,
        kind: LocalTool,
        args: Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        if is_script_tool(kind) {
            return self.script_tool(kind, args).await;
        }
        if is_job_management_tool(kind) {
            return self.job_management_tool(kind, args).await;
        }
        if is_managed_job_tool(kind) {
            return self.managed_job_tool(kind, args, catalog).await;
        }
        if is_transfer_tool(kind) {
            return self.transfer_tool(kind, args).await;
        }
        if is_worker_tool(kind) {
            return self.worker_tool(kind, args).await;
        }
        self.misc_tool(kind, args, catalog).await
    }

    pub(crate) fn require_project_available(
        &self,
        target: &Target,
        args: &Arguments,
    ) -> Result<(), EngineError> {
        if let Some(jobs) = &self.jobs
            && let Some(id) = args.get("project_id").and_then(Value::as_str)
            && !matches!(target,Target::Local(kind) if bypass_job_availability(*kind))
        {
            let context = matches!(target, Target::Local(LocalTool::OpenProject))
                || matches!(target,Target::Native(tool) if matches!(tool.path.as_str(),"/open_program"|"/list_open_programs"));
            if !context || !jobs.waiting_for_context(id)? {
                jobs.ensure_project_available(id)?;
            }
        }
        Ok(())
    }

    async fn native_context(
        lease: &mut crate::projects::ProjectLease<'_>,
        request: &mut crate::dispatch::NativeRequest,
    ) -> Result<(), EngineError> {
        if !context_requires_open_inventory(&request.path) {
            return Ok(());
        }
        let response = lease
            .request(crate::projects::ProjectCall {
                method: reqwest::Method::GET,
                path: "/list_open_programs",
                query: &std::collections::BTreeMap::new(),
                body: None,
                timeout: std::time::Duration::from_secs(30),
            })
            .await?;
        let entries = response["programs"]
            .as_array()
            .ok_or(EngineError::InvalidResponse)?;
        checked_native_context(entries, request)
    }

    async fn native_lease(
        &self,
        id: &str,
        passive: bool,
    ) -> Result<crate::projects::ProjectLease<'_>, EngineError> {
        if passive {
            self.projects.try_index_lease(id).await
        } else {
            self.projects.lease(id).await
        }
    }

    fn check_read_session(
        native: &crate::engine::NativeTool,
        session: Option<&str>,
        generation: Option<&str>,
        passive: bool,
    ) -> Result<(), EngineError> {
        if (passive || native.path == crate::bulk::STATS)
            && session.is_some()
            && generation != session
        {
            return Err(EngineError::CallerRejected(
                "Project session changed".into(),
            ));
        }
        Ok(())
    }

    pub(crate) async fn native_call(
        &self,
        native: &crate::engine::NativeTool,
        mut args: Arguments,
        session: Option<&str>,
        passive: bool,
    ) -> Result<Value, EngineError> {
        let id = string_arg(&args, "project_id", true)?.to_owned();
        require_function_selector(native, &args)?;
        let editor = editor::Guard::take(&native.path, &mut args, session)?;
        let mut request = crate::dispatch::NativeRequest::from_descriptor(native, args, true)?;
        let mut lease = self.native_lease(&id, passive).await?;
        let generation = self.projects.activity.generation(&id);
        Self::check_read_session(native, session, generation.as_deref(), passive)?;
        editor.check(&mut lease, generation.as_deref()).await?;
        Self::native_context(&mut lease, &mut request).await?;
        let result = lease
            .request(crate::projects::native_call(&request))
            .await?;
        editor.receipt(result, &native.path, generation)
    }

    pub(crate) fn notify_project_change(&self, target: &Target) {
        if (matches!(target, Target::Local(LocalTool::OpenProject))
            || matches!(target,Target::Native(t) if t.path=="/open_program"))
            && let Some(j) = &self.jobs
        {
            j.project_changed()
        }
    }
    async fn invocation_catalog(&self, name: &str) -> Result<Catalog, EngineError> {
        if matches!(
            name,
            "search_tools" | "check_tools" | "list_tool_groups" | "load_tool_group"
        ) {
            self.catalog.refresh(&self.projects).await
        } else {
            Ok(self.catalog.snapshot().await)
        }
    }
    pub(crate) async fn invoke(&self, name: &str, args: Arguments) -> Result<Value, EngineError> {
        let catalog = self.invocation_catalog(name).await?;
        let entry = catalog
            .get(name)
            .ok_or(EngineError::Invalid("unknown tool"))?;
        self.require_project_available(&entry.target, &args)?;
        let result = match &entry.target {
            Target::Local(kind) => self.local(*kind, args, &catalog).await,
            Target::Native(native) => {
                context::guard_public_documentation(native, &args)?;
                self.native_call(native, args, None, false).await
            }
            Target::Evidence => crate::bulk::invoke(self, &catalog, name, args).await,
        };
        if result.is_ok() {
            self.notify_project_change(&entry.target);
        }
        result
    }
}

pub(crate) fn outcome(error: &EngineError) -> HandError {
    match error {
        EngineError::Queue("journal_unavailable") => HandError::Runtime("job journal unavailable"),
        EngineError::Queue("queue_full" | "queue_timeout" | "shutting_down") => {
            HandError::Runtime("native queue unavailable")
        }
        EngineError::Queue(_) | EngineError::Invalid(_) => {
            HandError::Invalid("invalid request".into())
        }
        EngineError::CallerRejected(_) => HandError::Invalid("operation rejected".into()),
        EngineError::Rejected(message) if response::request_problem(message).is_some() => {
            HandError::Invalid("native selection rejected".into())
        }
        EngineError::Rejected(_) => HandError::Runtime("native operation failed"),
        EngineError::Configuration => HandError::Configuration,
        EngineError::InvalidResponse => HandError::InvalidResponse,
        EngineError::OutcomeUnknown | EngineError::TransferIncomplete(_) => HandError::Transport,
    }
}

impl ServerHandler for Ghidra {
    async fn list_resources(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://ghidra/SKILL.md",
            markdown: include_str!("SKILL.md"),
        };
        Ok(rmcp::model::ListResourcesResult::with_all_items(vec![
            guide.resource(),
        ]))
    }
    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://ghidra/SKILL.md",
            markdown: include_str!("SKILL.md"),
        };
        Ok(rmcp::model::ReadResourceResult::new(vec![guide.read(&request.uri)?]).into())
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().build())
            .with_server_info(Implementation::new("ghidra", env!("CARGO_PKG_VERSION")))
            .with_instructions("Call get_help without arguments for the bundled Hand guide; use get_help with a published tool name for its schema. Developer guidance is read-only. User guidance is available only to verified callers when supported.")
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let catalog =
            self.catalog.refresh(&self.projects).await.map_err(|_| {
                ErrorData::internal_error("Native catalog refresh unavailable", None)
            })?;
        Ok(ListToolsResult::with_all_items(
            catalog
                .tools()
                .into_iter()
                .chain(std::iter::once(unified_help::tool()))
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name.as_ref() == unified_help::TOOL {
            let response = get_help(self, request.arguments.unwrap_or_default(), &context).await?;
            return Ok(CallToolResponse::Complete(CallToolResult::structured(
                response,
            )));
        }

        let tool = request.name.to_string();
        let arguments = request.arguments.clone().unwrap_or_default();
        let (mut response, classification) = self
            .recorded_tool(&tool, arguments.clone(), Instant::now(), &context)
            .await;
        annotate_ghidra(self, &mut response, &classification, &context);
        let mut result = CallToolResponse::Complete(response);
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut result);
        Ok(result)
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::*;
    #[test]
    fn native_failure_is_not_caller_rejection() {
        assert!(
            !outcome(&EngineError::Rejected("Native operation failed".into()))
                .is_caller_rejection()
        );
        assert!(
            !outcome(&EngineError::Rejected(
                "Workspace file operation failed".into()
            ))
            .is_caller_rejection()
        );
        assert!(
            outcome(&EngineError::CallerRejected("Project is busy".into())).is_caller_rejection()
        );
        assert!(outcome(&EngineError::Invalid("bad request")).is_caller_rejection());
        assert!(!outcome(&EngineError::OutcomeUnknown).is_caller_rejection());
    }
}
