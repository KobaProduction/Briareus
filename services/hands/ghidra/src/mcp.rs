//! Native public MCP facade. The Gateway remains the authorization boundary.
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

fn parse_job_capacity(args: &Arguments) -> Result<crate::job_capacity::Limits, EngineError> {
    local_args(
        args,
        &[
            "retained_record_limit",
            "identity_limit",
            "retained_output_budget_limit_bytes",
        ],
    )?;
    Ok(crate::job_capacity::Limits {
        retained: optional_job_retained(args)?,
        identities: capacity_integer(args, "identity_limit")?,
        output_bytes: capacity_integer(args, "retained_output_budget_limit_bytes")?,
    })
}

fn optional_job_retained(args: &Arguments) -> Result<Option<usize>, EngineError> {
    match args.get("retained_record_limit") {
        None | Some(Value::Null) => Ok(None),
        Some(_) => capacity_integer(args, "retained_record_limit").map(Some),
    }
}

fn capacity_integer(args: &Arguments, key: &str) -> Result<usize, EngineError> {
    args.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(EngineError::Invalid("job capacity integer"))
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

fn exact_open_program(entries: &[Value], selector: &str) -> bool {
    entries
        .iter()
        .filter(|item| {
            item["name"].as_str() == Some(selector) || item["path"].as_str() == Some(selector)
        })
        .count()
        == 1
}

fn valid_project_path(path: &str) -> bool {
    path.starts_with('/')
        && path != "/"
        && !path.ends_with('/')
        && !path
            .split('/')
            .skip(1)
            .any(|part| part.is_empty() || part == "." || part == ".." || part.contains('\\'))
}

fn require_function_selector(
    native: &crate::engine::NativeTool,
    args: &Arguments,
) -> Result<(), EngineError> {
    if matches!(
        native.path.as_str(),
        "/get_function_callers"
            | "/get_function_callees"
            | "/get_function_call_graph"
            | "/get_function_xrefs"
    ) && !["name", "address"].iter().any(|key| {
        args.get(*key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    }) {
        return Err(EngineError::Invalid("name or address is required"));
    }
    Ok(())
}

fn selected_program_name<'a>(entries: &'a [Value], selector: &str) -> Result<&'a str, EngineError> {
    if !exact_open_program(entries, selector) {
        return Err(EngineError::Invalid("select exactly one open program"));
    }
    let item = entries
        .iter()
        .find(|item| {
            item["name"].as_str() == Some(selector) || item["path"].as_str() == Some(selector)
        })
        .ok_or(EngineError::InvalidResponse)?;
    item["name"].as_str().ok_or(EngineError::InvalidResponse)
}

fn unique_program_name(entries: &[Value], name: &str) -> bool {
    entries
        .iter()
        .filter(|item| {
            item["name"]
                .as_str()
                .is_some_and(|value| value.eq_ignore_ascii_case(name))
        })
        .count()
        == 1
}

fn native_project_path(request: &crate::dispatch::NativeRequest) -> Result<&str, EngineError> {
    let key = if request.path == "/delete_file" {
        "filePath"
    } else {
        "sourcePath"
    };
    request
        .body
        .as_ref()
        .and_then(|body| body.get(key))
        .and_then(Value::as_str)
        .ok_or(EngineError::Invalid("project path required"))
}

fn normalize_native_switch(
    entries: &[Value],
    request: &mut crate::dispatch::NativeRequest,
) -> Result<(), EngineError> {
    let selector = request
        .query
        .get("program")
        .ok_or(EngineError::Invalid("program is required"))?;
    let name = selected_program_name(entries, selector)?;
    if !unique_program_name(entries, name) {
        return Err(EngineError::Invalid(
            "program name is ambiguous in native worker",
        ));
    }
    request.query.insert("program".into(), name.into());
    Ok(())
}

fn exact_merge_selection(entries: &[Value], body: Option<&serde_json::Map<String, Value>>) -> bool {
    ["source", "target"].iter().all(|key| {
        body.and_then(|value| value.get(*key))
            .and_then(Value::as_str)
            .is_some_and(|value| exact_open_program(entries, value))
    })
}

fn path_affects_open_program(
    request: &crate::dispatch::NativeRequest,
    entries: &[Value],
    path: &str,
) -> bool {
    entries.iter().any(|entry| {
        entry["path"].as_str().is_some_and(|open| {
            open.eq_ignore_ascii_case(path)
                || (request.path == "/move_folder"
                    && open
                        .to_ascii_lowercase()
                        .starts_with(&format!("{}/", path.to_ascii_lowercase())))
        })
    })
}

fn validate_destructive_native_path(
    entries: &[Value],
    request: &crate::dispatch::NativeRequest,
) -> Result<(), EngineError> {
    let path = native_project_path(request)?;
    if !valid_project_path(path) {
        return Err(EngineError::Invalid("canonical project path required"));
    }
    if path_affects_open_program(request, entries, path) {
        return Err(EngineError::CallerRejected(
            "Close affected open programs before deleting or moving their folder".into(),
        ));
    }
    Ok(())
}

fn checked_native_context(
    entries: &[Value],
    request: &mut crate::dispatch::NativeRequest,
) -> Result<(), EngineError> {
    match request.path.as_str() {
        "/switch_program" => normalize_native_switch(entries, request),
        "/merge_program_documentation"
            if !exact_merge_selection(entries, request.body.as_ref()) =>
        {
            Err(EngineError::Invalid("select two exact open programs"))
        }
        "/delete_file" | "/move_folder" => validate_destructive_native_path(entries, request),
        _ => Ok(()),
    }
}

fn context_requires_open_inventory(path: &str) -> bool {
    matches!(
        path,
        "/switch_program" | "/merge_program_documentation" | "/delete_file" | "/move_folder"
    )
}

fn decode_transfer<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, EngineError> {
    serde_json::from_value(args).map_err(|_| EngineError::Invalid("invalid transfer arguments"))
}

struct WorkerCommand {
    action: &'static str,
    heap: Option<u32>,
    timeout: std::time::Duration,
}

fn worker_timeout(args: &Arguments) -> Result<f64, EngineError> {
    match args.get("timeout_seconds") {
        Some(value) => value
            .as_f64()
            .filter(|seconds| seconds.is_finite() && (1.0..=60.0).contains(seconds))
            .ok_or(EngineError::Invalid("timeout_seconds")),
        None => Ok(30.0),
    }
}

fn worker_heap_size(args: &Arguments) -> Result<u32, EngineError> {
    args.get("max_heap_mb")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or(EngineError::Invalid("max_heap_mb"))
}

fn worker_action(kind: LocalTool) -> &'static str {
    match kind {
        LocalTool::RecoverWorker => "recover",
        LocalTool::StopWorker => "stop",
        _ => "start",
    }
}

fn worker_selection(
    kind: LocalTool,
    args: &Arguments,
) -> Result<(&'static str, Option<u32>, f64), EngineError> {
    if kind == LocalTool::SetHeap {
        local_args(args, &["worker_index", "max_heap_mb"])?;
        Ok(("heap", Some(worker_heap_size(args)?), 30.0))
    } else {
        local_args(args, &["worker_index", "timeout_seconds"])?;
        Ok((worker_action(kind), None, worker_timeout(args)?))
    }
}

fn worker_command(kind: LocalTool, args: &Arguments) -> Result<WorkerCommand, EngineError> {
    let (action, heap, seconds) = worker_selection(kind, args)?;
    Ok(WorkerCommand {
        action,
        heap,
        timeout: std::time::Duration::from_secs_f64(seconds),
    })
}

const MANAGED_NATIVE_OPTIONS: &[&str] = &[
    "recover_direct_calls",
    "recover_functions",
    "apply_uefi_types",
    "discover_uefi_guids",
    "propagate_uefi_tables",
    "link_guid_candidates",
    "link_service_evidence",
    "repair_compact_pe_mappings",
];

fn managed_schema_has(catalog: &Catalog, field: &str) -> bool {
    catalog
        .get("start_project_analysis_job")
        .and_then(|entry| entry.tool.input_schema.get("properties"))
        .and_then(Value::as_object)
        .is_some_and(|properties| properties.contains_key(field))
}

// Only the managed, digest-checked firmware scope opts into defaults. Keep
// serde defaults unchanged for ordinary sweeps and historical journal records.
fn firmware_defaults(
    job: &mut ProjectAnalysisJob,
    args: &Arguments,
    saved: Option<&ProjectAnalysisJob>,
    available: impl Fn(&str) -> bool,
) {
    if job.firmware_workspace_path.is_none() || job.firmware_sha256.is_none() {
        return;
    }
    let enabled = |field: &str, prior: fn(&ProjectAnalysisJob) -> bool, prerequisite: bool| {
        args.get(field)
            .and_then(Value::as_bool)
            .unwrap_or_else(|| saved.map_or_else(|| prerequisite && available(field), prior))
    };
    apply_uefi_defaults(job, &enabled);
    apply_link_defaults(job, &enabled);
}

fn apply_uefi_defaults(
    job: &mut ProjectAnalysisJob,
    enabled: &impl Fn(&str, fn(&ProjectAnalysisJob) -> bool, bool) -> bool,
) {
    job.apply_uefi_types = enabled("apply_uefi_types", |s| s.apply_uefi_types, true);
    job.propagate_uefi_tables = enabled(
        "propagate_uefi_tables",
        |s| s.propagate_uefi_tables,
        job.apply_uefi_types,
    );
    job.discover_uefi_guids = enabled(
        "discover_uefi_guids",
        |s| s.discover_uefi_guids,
        job.apply_uefi_types,
    );
}

fn apply_link_defaults(
    job: &mut ProjectAnalysisJob,
    enabled: &impl Fn(&str, fn(&ProjectAnalysisJob) -> bool, bool) -> bool,
) {
    job.link_guid_candidates = enabled("link_guid_candidates", |s| s.link_guid_candidates, true);
    job.link_service_evidence = enabled(
        "link_service_evidence",
        |s| s.link_service_evidence,
        job.link_guid_candidates,
    );
}

fn verify_managed_options(catalog: &Catalog, args: &Arguments) -> Result<(), EngineError> {
    for field in MANAGED_NATIVE_OPTIONS {
        if args.get(*field).and_then(Value::as_bool) == Some(true)
            && !managed_schema_has(catalog, field)
        {
            return Err(EngineError::Invalid(
                "Requested native analysis capability is unavailable",
            ));
        }
    }
    Ok(())
}

fn verify_managed_firmware(catalog: &Catalog, args: &Arguments) -> Result<(), EngineError> {
    if (args.contains_key("firmware_workspace_path") || args.contains_key("firmware_sha256"))
        && catalog.get("import_workspace_firmware_section").is_none()
    {
        return Err(EngineError::Invalid(
            "Managed firmware import is unavailable",
        ));
    }
    if args.contains_key("firmware_existing_folder")
        && !managed_schema_has(catalog, "firmware_existing_folder")
    {
        return Err(EngineError::Invalid(
            "Managed existing firmware binding is unavailable",
        ));
    }
    Ok(())
}

fn decode_managed<T: serde::de::DeserializeOwned>(args: Arguments) -> Result<T, EngineError> {
    serde_json::from_value(Value::Object(args))
        .map_err(|_| EngineError::Invalid("invalid managed job arguments"))
}

fn managed_integer(args: &Arguments, name: &str, default: usize) -> Result<usize, EngineError> {
    match args.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(EngineError::Invalid("invalid job cursor or size")),
    }
}

fn existing_managed_result(
    jobs: &crate::jobs::Jobs,
    kind: LocalTool,
    args: &Arguments,
) -> Result<Value, EngineError> {
    if matches!(kind, LocalTool::JobStatus | LocalTool::JobCancel) {
        local_args(args, &["job_id"])?;
        let id = string_arg(args, "job_id", true)?;
        return if kind == LocalTool::JobStatus {
            jobs.status(id)
        } else {
            jobs.cancel(id)
        };
    }
    local_args(args, &["job_id", "cursor", "max_bytes"])?;
    jobs.read(
        string_arg(args, "job_id", true)?,
        managed_integer(args, "cursor", 0)?,
        managed_integer(args, "max_bytes", 65536)?,
    )
}

fn job_list_number(args: &Arguments, name: &str, default: usize) -> Result<usize, EngineError> {
    match args.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or(EngineError::Invalid("invalid job list pagination")),
    }
}

fn job_list(jobs: &crate::jobs::Jobs, args: &Arguments) -> Result<Value, EngineError> {
    local_args(args, &["project_id", "offset", "limit", "compact"])?;
    jobs.list_view(
        string_arg(args, "project_id", true)?,
        job_list_number(args, "offset", 0)?,
        job_list_number(args, "limit", 50)?,
        bool_arg(args, "compact", Some(false))?,
    )
}

fn job_discard(jobs: &crate::jobs::Jobs, args: &Arguments) -> Result<Value, EngineError> {
    local_args(args, &["job_id", "output_sha256"])?;
    jobs.discard_output(
        string_arg(args, "job_id", true)?,
        args.get("output_sha256")
            .and_then(Value::as_str)
            .ok_or(EngineError::Invalid("output_sha256"))?,
    )
}

fn search_limit(args: &Arguments) -> Result<usize, EngineError> {
    match args.get("limit") {
        None => Ok(15),
        Some(value) => Ok(value
            .as_u64()
            .ok_or(EngineError::Invalid("limit"))?
            .clamp(1, 100) as usize),
    }
}

fn cleared_worker_queue(mut worker: Value, count: usize) -> Value {
    worker["cancelled_total"] = serde_json::json!(count);
    worker["cancelled_queued"] = serde_json::json!(count);
    worker["cancelled_running"] = serde_json::json!(0);
    worker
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
    async fn firmware_transfer(
        &self,
        transfers: &Transfers,
        kind: LocalTool,
        args: Value,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::InventoryWorkspaceFirmware => {
                transfers
                    .inventory_firmware(&self.projects, decode_transfer::<InventoryFirmware>(args)?)
                    .await
            }
            _ => {
                transfers
                    .import_firmware_section(
                        &self.projects,
                        decode_transfer::<ImportFirmwareSection>(args)?,
                    )
                    .await
            }
        }
    }

    async fn source_transfer(
        &self,
        transfers: &Transfers,
        kind: LocalTool,
        args: Value,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::ImportWorkspaceFile => {
                transfers
                    .import_file(&self.projects, decode_transfer::<ImportFile>(args)?)
                    .await
            }
            LocalTool::ImportWorkspaceProgram => {
                transfers
                    .import_program(&self.projects, decode_transfer::<ImportProgram>(args)?)
                    .await
            }
            _ => {
                transfers
                    .restore_project(&self.projects, decode_transfer::<RestoreProject>(args)?)
                    .await
            }
        }
    }

    async fn export_transfer(
        &self,
        transfers: &Transfers,
        kind: LocalTool,
        args: Value,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::ExportProgramToWorkspace => {
                transfers
                    .export_program(&self.projects, decode_transfer::<ExportProgram>(args)?)
                    .await
            }
            _ => {
                transfers
                    .archive_project(&self.projects, decode_transfer::<ArchiveProject>(args)?)
                    .await
            }
        }
    }

    async fn transfer_tool(&self, kind: LocalTool, args: Arguments) -> Result<Value, EngineError> {
        let transfers = self
            .transfers
            .as_ref()
            .ok_or(EngineError::Invalid("workspace transfer is not configured"))?;
        let args = Value::Object(args);
        match kind {
            LocalTool::InventoryWorkspaceFirmware | LocalTool::ImportWorkspaceFirmwareSection => {
                self.firmware_transfer(transfers, kind, args).await
            }
            LocalTool::ImportWorkspaceFile
            | LocalTool::ImportWorkspaceProgram
            | LocalTool::RestoreWorkspaceProject => {
                self.source_transfer(transfers, kind, args).await
            }
            _ => self.export_transfer(transfers, kind, args).await,
        }
    }

    async fn perform_worker_command(
        &self,
        supervisor: &crate::supervisor::Supervisor,
        index: usize,
        command: WorkerCommand,
    ) -> Result<Value, EngineError> {
        let value = self
            .projects
            .control_worker(crate::projects::WorkerControl {
                supervisor,
                index,
                action: command.action,
                heap: command.heap,
                timeout: command.timeout,
            })
            .await?;
        if let Some(jobs) = &self.jobs {
            jobs.reconcile_worker(index)?;
        }
        Ok(value)
    }

    async fn worker_tool(&self, kind: LocalTool, args: Arguments) -> Result<Value, EngineError> {
        let supervisor = self
            .supervisor
            .as_ref()
            .ok_or(EngineError::Invalid("native supervisor not configured"))?;
        let index = worker_index(&args)?;
        if kind == LocalTool::HeapSettings {
            local_args(&args, &["worker_index"])?;
            return self.projects.worker_heap_settings(supervisor, index).await;
        }
        let command = worker_command(kind, &args)?;
        self.perform_worker_command(supervisor, index, command)
            .await
    }

    async fn start_managed_analysis(
        &self,
        jobs: &crate::jobs::Jobs,
        args: Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        verify_managed_options(catalog, &args)?;
        verify_managed_firmware(catalog, &args)?;
        let mut job: ProjectAnalysisJob = decode_managed(args.clone())?;
        if job.firmware_workspace_path.is_some() && job.firmware_sha256.is_some() {
            let saved = jobs.saved_firmware_plan(&job)?;
            firmware_defaults(&mut job, &args, saved.as_ref(), |field| {
                managed_schema_has(catalog, field)
            });
        }
        jobs.start_project_analysis_with_export(&self.projects, job, self.transfers.clone())
            .await
    }

    fn require_managed_jobs(&self) -> Result<&crate::jobs::Jobs, EngineError> {
        self.jobs
            .as_ref()
            .ok_or(EngineError::Invalid("managed jobs not configured"))
    }

    async fn start_managed_copy(
        &self,
        jobs: &crate::jobs::Jobs,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        let transfers = self
            .transfers
            .clone()
            .ok_or(EngineError::Invalid("workspace transfer not configured"))?;
        jobs.start_cross_project_copy(&self.projects, decode_managed(args)?, transfers)
            .await
    }

    async fn managed_status(
        &self,
        jobs: &crate::jobs::Jobs,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        let mut status = existing_managed_result(jobs, LocalTool::JobStatus, args)?;
        self.projects.attach_native_status(&mut status).await;
        Ok(status)
    }
    async fn managed_job_tool(
        &self,
        kind: LocalTool,
        args: Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        let jobs = self.require_managed_jobs()?;
        match kind {
            LocalTool::StartScriptJob => {
                jobs.start_script(&self.projects, decode_managed(args)?)
                    .await
            }
            LocalTool::StartBehaviorJob => {
                jobs.start_behavior(&self.projects, decode_managed(args)?)
                    .await
            }
            LocalTool::StartProjectAnalysisJob => {
                self.start_managed_analysis(jobs, args, catalog).await
            }
            LocalTool::StartCrossProjectCopyJob => self.start_managed_copy(jobs, args).await,
            LocalTool::JobStatus => self.managed_status(jobs, &args).await,
            _ => existing_managed_result(jobs, kind, &args),
        }
    }

    fn read_script_tool(
        transfers: &Transfers,
        id: &str,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "script_name"])?;
        let source = transfers.read_script(id, string_arg(args, "script_name", true)?)?;
        Ok(serde_json::json!({"project_id":id,
            "script_name":source.identity.script_name,
            "source_sha256":source.identity.source_sha256,"code":source.code}))
    }

    fn install_script_tool(
        transfers: &Transfers,
        id: &str,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "script_name", "source_sha256"])?;
        transfers.install_script(
            id,
            string_arg(args, "script_name", true)?,
            string_arg(args, "source_sha256", true)?,
        )
    }

    async fn stored_script_tool(
        &self,
        transfers: &Transfers,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        let jobs = self
            .jobs
            .as_ref()
            .ok_or(EngineError::Invalid("managed jobs not configured"))?;
        let decoded = serde_json::from_value(Value::Object(args))
            .map_err(|_| EngineError::Invalid("invalid stored script job arguments"))?;
        jobs.start_stored_script(&self.projects, decoded, transfers)
            .await
    }

    async fn script_tool(&self, kind: LocalTool, args: Arguments) -> Result<Value, EngineError> {
        let transfers = self
            .transfers
            .as_ref()
            .ok_or(EngineError::Invalid("workspace not configured"))?;
        let id = string_arg(&args, "project_id", true)?;
        self.projects.session_info(id).await?;
        match kind {
            LocalTool::ListScripts => {
                local_args(&args, &["project_id", "filter"])?;
                transfers.list_scripts(id, string_arg(&args, "filter", false)?)
            }
            LocalTool::ReadScript => Self::read_script_tool(transfers, id, &args),
            LocalTool::InstallScript => Self::install_script_tool(transfers, id, &args),
            _ => self.stored_script_tool(transfers, args).await,
        }
    }

    fn catalog_misc(
        kind: LocalTool,
        args: &Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::ListToolGroups => {
                local_args(args, &[])?;
                Ok(catalog.groups())
            }
            LocalTool::LoadToolGroup => {
                local_args(args, &["group"])?;
                catalog.load_group(string_arg(args, "group", true)?)
            }
            LocalTool::SearchTools => {
                local_args(args, &["query", "limit"])?;
                Ok(catalog.search(string_arg(args, "query", false)?, search_limit(args)?))
            }
            _ => {
                local_args(args, &["tools"])?;
                Ok(catalog.check(string_arg(args, "tools", true)?))
            }
        }
    }

    fn settings_misc(&self, kind: LocalTool, args: &Arguments) -> Result<Value, EngineError> {
        let settings = self
            .session_settings
            .as_ref()
            .ok_or(EngineError::Invalid("session settings not configured"))?;
        if kind == LocalTool::SessionSettings {
            local_args(args, &[])?;
            settings.get()
        } else {
            local_args(args, &["idle_timeout_seconds"])?;
            settings.set(
                args.get("idle_timeout_seconds")
                    .and_then(Value::as_f64)
                    .ok_or(EngineError::Invalid("idle_timeout_seconds"))?,
            )
        }
    }

    async fn release_owned_project(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "close_project"])?;
        if !bool_arg(args, "close_project", Some(true))? {
            return Err(EngineError::Invalid(
                "cannot release ownership while the native project remains open",
            ));
        }
        self.projects
            .close_project(string_arg(args, "project_id", true)?)
            .await
    }

    async fn project_mutation_misc(
        &self,
        kind: LocalTool,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::CreateProject => self.create_project_misc(args).await,
            LocalTool::RenameProject => self.rename_project_misc(args).await,
            LocalTool::DeleteProject => {
                local_args(args, &["project_id"])?;
                self.projects
                    .delete_project(string_arg(args, "project_id", true)?)
                    .await
            }
            _ => self.release_owned_project(args).await,
        }
    }

    async fn create_project_misc(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["name", "parent_dir"])?;
        self.projects
            .create_project(
                string_arg(args, "name", true)?,
                string_arg(args, "parent_dir", false)?,
            )
            .await
    }

    async fn rename_project_misc(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "new_name"])?;
        self.projects
            .rename_project(
                string_arg(args, "project_id", true)?,
                string_arg(args, "new_name", true)?,
            )
            .await
    }

    async fn list_project_queues(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["query", "search_dir"])?;
        let mut result = self
            .projects
            .list_projects(
                string_arg(args, "query", false)?,
                string_arg(args, "search_dir", false)?,
            )
            .await?;
        if let Some(j) = &self.jobs {
            result["queue_revision"] = j.queue_revision();
            j.add_waiters(&mut result)?;
        }

        Ok(result)
    }
    async fn project_query_misc(
        &self,
        kind: LocalTool,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        if kind == LocalTool::ListProjects {
            return self.list_project_queues(args).await;
        }
        local_args(args, &["project_id"])?;
        let id = string_arg(args, "project_id", true)?;
        match kind {
            LocalTool::OpenProject => self.projects.open_project(id).await,
            LocalTool::CloseProject => self.projects.close_project(id).await,
            _ => self.projects.session_info(id).await,
        }
    }

    fn admit_enabled_worker(&self, index: usize, enabled: bool) -> Result<(), EngineError> {
        if enabled
            && let Some(supervisor) = &self.supervisor
            && supervisor.stopped(index)?
        {
            return Err(EngineError::Invalid(
                "worker is physically stopped; call start_worker",
            ));
        }
        Ok(())
    }

    async fn set_worker_policy(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["worker_index", "enabled", "close_project"])?;
        let index = worker_index(args)?;
        let enabled = bool_arg(args, "enabled", None)?;
        self.admit_enabled_worker(index, enabled)?;
        self.projects
            .set_worker_enabled(
                index,
                crate::projects::WorkerPolicy {
                    enabled,
                    close: bool_arg(args, "close_project", Some(true))?,
                },
            )
            .await
    }

    async fn clear_worker_policy(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["worker_index"])?;
        let status = self.projects.workers().await;
        let worker = status["workers"]
            .get(worker_index(args)?)
            .cloned()
            .ok_or(EngineError::Invalid("worker_index"))?;
        let direct = self.projects.clear_waiters(worker_index(args)?)?;
        let managed = match (&self.jobs, worker["project_id"].as_str()) {
            (Some(j), Some(id)) => j.cancel_waiting(id)?,
            _ => 0,
        };
        let native = self
            .projects
            .cancel_pending_native(worker_index(args)?)
            .await?;
        Ok(cleared_worker_queue(worker, direct + managed + native))
    }

    async fn worker_policy_misc(
        &self,
        kind: LocalTool,
        args: &Arguments,
    ) -> Result<Value, EngineError> {
        if kind == LocalTool::SetWorkerEnabled {
            self.set_worker_policy(args).await
        } else {
            self.clear_worker_policy(args).await
        }
    }

    async fn action_misc(&self, kind: LocalTool, args: &Arguments) -> Result<Value, EngineError> {
        match kind {
            LocalTool::CreateProject
            | LocalTool::DeleteProject
            | LocalTool::RenameProject
            | LocalTool::ReleaseSession => self.project_mutation_misc(kind, args).await,
            LocalTool::ListProjects
            | LocalTool::OpenProject
            | LocalTool::CloseProject
            | LocalTool::SessionInfo => self.project_query_misc(kind, args).await,
            LocalTool::SetWorkerEnabled | LocalTool::ClearWorkerQueue => {
                self.worker_policy_misc(kind, args).await
            }
            _ => Err(EngineError::Invalid("unknown local tool")),
        }
    }

    async fn misc_tool(
        &self,
        kind: LocalTool,
        args: Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::ListToolGroups
            | LocalTool::LoadToolGroup
            | LocalTool::SearchTools
            | LocalTool::CheckTools => Self::catalog_misc(kind, &args, catalog),
            LocalTool::SessionSettings | LocalTool::SetIdleTimeout => {
                self.settings_misc(kind, &args)
            }
            _ => self.action_misc(kind, &args).await,
        }
    }

    fn firmware_closure_tool(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "job_id", "roots"])?;
        let project = string_arg(args, "project_id", true)?;
        let job = string_arg(args, "job_id", true)?;
        let roots: Vec<String> = serde_json::from_value(
            args.get("roots")
                .cloned()
                .ok_or(EngineError::Invalid("roots required"))?,
        )
        .map_err(|_| EngineError::Invalid("roots must be an array of exact program paths"))?;
        self.jobs
            .as_ref()
            .ok_or(EngineError::Invalid("managed jobs not configured"))?
            .firmware_dependency_closure(project, job, &roots)
    }

    async fn verify_analysis_tool(&self, args: &Arguments) -> Result<Value, EngineError> {
        local_args(args, &["project_id", "job_id"])?;
        let project = string_arg(args, "project_id", true)?;
        let job = string_arg(args, "job_id", true)?;
        let transfers = self
            .transfers
            .as_ref()
            .ok_or(EngineError::Invalid("workspace not configured"))?;
        let jobs = self
            .jobs
            .as_ref()
            .ok_or(EngineError::Invalid("managed jobs not configured"))?;
        jobs.verify_project_analysis(project, job, transfers).await
    }

    fn set_job_capacity(&self, args: &Arguments) -> Result<Value, EngineError> {
        self.require_managed_jobs()?
            .set_capacity_settings(parse_job_capacity(args)?)
    }

    fn job_records(&self, kind: LocalTool, args: &Arguments) -> Result<Value, EngineError> {
        let jobs = self.require_managed_jobs()?;
        match kind {
            LocalTool::JobList => job_list(jobs, args),
            LocalTool::JobDiscardOutput => job_discard(jobs, args),
            _ => Err(EngineError::Invalid("unknown job record operation")),
        }
    }

    async fn job_management_tool(
        &self,
        kind: LocalTool,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::FirmwareDependencyClosure => self.firmware_closure_tool(&args),
            LocalTool::VerifyProjectAnalysisJob => self.verify_analysis_tool(&args).await,
            LocalTool::JobCapacitySettings => {
                local_args(&args, &[])?;
                self.require_managed_jobs()?.capacity_settings()
            }
            LocalTool::SetJobCapacity => self.set_job_capacity(&args),
            LocalTool::JobList | LocalTool::JobDiscardOutput => self.job_records(kind, &args),
            _ => Err(EngineError::Invalid("unknown managed job tool")),
        }
    }

    async fn local(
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

    fn require_project_available(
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

    async fn native_call(
        &self,
        native: &crate::engine::NativeTool,
        args: Arguments,
    ) -> Result<Value, EngineError> {
        let id = string_arg(&args, "project_id", true)?.to_owned();
        require_function_selector(native, &args)?;
        let mut request = crate::dispatch::NativeRequest::from_descriptor(native, args, true)?;
        let mut lease = self.projects.lease(&id).await?;
        Self::native_context(&mut lease, &mut request).await?;
        lease
            .request(crate::projects::ProjectCall {
                method: request.method,
                path: &request.path,
                query: &request.query,
                body: request.body.as_ref(),
                timeout: request.timeout,
            })
            .await
    }

    fn notify_project_change(&self, target: &Target) {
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
    async fn invoke(&self, name: &str, args: Arguments) -> Result<Value, EngineError> {
        let catalog = self.invocation_catalog(name).await?;
        let entry = catalog
            .get(name)
            .ok_or(EngineError::Invalid("unknown tool"))?;
        self.require_project_available(&entry.target, &args)?;
        let result = match &entry.target {
            Target::Local(kind) => self.local(*kind, args, &catalog).await,
            Target::Native(native) => self.native_call(native, args).await,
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
        EngineError::Queue(_) | EngineError::Invalid(_) => {
            HandError::Invalid("invalid request".into())
        }
        EngineError::CallerRejected(_) => HandError::Invalid("operation rejected".into()),
        EngineError::Rejected(_) => HandError::Runtime("native operation failed"),
        EngineError::Configuration => HandError::Configuration,
        EngineError::InvalidResponse => HandError::InvalidResponse,
        EngineError::OutcomeUnknown | EngineError::TransferIncomplete(_) => HandError::Transport,
    }
}

fn analysis_g_proxy(context: &RequestContext<RoleServer>) -> bool {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.headers.get("x-koba-proxy-origin"))
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| origin == "analysis-g")
}

fn tool_response(result: Result<Value, EngineError>) -> CallToolResult {
    match result {
        Ok(value) if value.is_object() => CallToolResult::structured(value),
        Ok(value) => CallToolResult::success(vec![ContentBlock::text(match value {
            Value::String(text) => text,
            other => other.to_string(),
        })]),
        Err(error) => {
            let mut response = CallToolResult::error(vec![ContentBlock::text(error.to_string())]);
            response.structured_content = Some(
                serde_json::json!({"error_code":error.code(),"retryable":error.retryable(),"message":error.to_string()}),
            );
            response
        }
    }
}

fn proxy_outcome_marker(error: &HandError) -> &'static str {
    if error.is_caller_rejection() {
        "caller_rejected"
    } else {
        "runtime_error"
    }
}

fn annotate_proxy_outcome(
    response: &mut CallToolResult,
    classification: &Result<(), HandError>,
    forwarded: bool,
    telemetry: &Telemetry,
) {
    if !forwarded {
        return;
    }
    let Err(error) = classification else {
        return;
    };
    let mut meta = response.meta.take().unwrap_or_default();
    meta.0.insert(
        "briareus.outcome".into(),
        serde_json::json!(proxy_outcome_marker(error)),
    );
    meta.0.insert(
        "briareus.diagnostic_owner".into(),
        serde_json::json!(telemetry.enabled()),
    );
    response.meta = Some(meta);
}

impl Ghidra {
    async fn recorded_tool(
        &self,
        name: &str,
        args: Arguments,
        started: Instant,
    ) -> (CallToolResult, Result<(), HandError>) {
        let metric = if self.catalog.snapshot().await.get(name).is_some() {
            name
        } else {
            "unknown_tool"
        };
        let result = self.invoke(name, args).await;
        let classification = result.as_ref().map(|_| ()).map_err(outcome);
        self.telemetry.record_outcome(
            "ghidra",
            metric,
            started,
            classification.as_ref().map(|_| ()),
        );
        (tool_response(result), classification)
    }
}
async fn help_tools(hand: &Ghidra, empty: bool) -> Result<Vec<rmcp::model::Tool>, ErrorData> {
    let tools = if empty {
        Vec::new()
    } else {
        hand.catalog
            .refresh(&hand.projects)
            .await
            .map_err(|_| ErrorData::internal_error("Native catalog unavailable", None))?
            .tools()
    };
    Ok(tools)
}

async fn get_help(
    hand: &Ghidra,
    args: serde_json::Map<String, serde_json::Value>,
    context: &RequestContext<RoleServer>,
) -> Result<serde_json::Value, ErrorData> {
    let tools = help_tools(hand, args.is_empty()).await?;
    unified_help::resolve_with_user(
        unified_help::Guide {
            uri: "skill://ghidra/SKILL.md",
            markdown: include_str!("SKILL.md"),
        },
        args,
        context,
        hand.user_guidance
            .as_ref()
            .map(|(repo, authority)| (repo, authority)),
        &tools,
    )
    .await
}

fn annotate_ghidra(
    hand: &Ghidra,
    response: &mut CallToolResult,
    classification: &Result<(), HandError>,
    context: &RequestContext<RoleServer>,
) {
    annotate_proxy_outcome(
        response,
        classification,
        analysis_g_proxy(context),
        &hand.telemetry,
    );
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
            .recorded_tool(&tool, arguments.clone(), Instant::now())
            .await;
        annotate_ghidra(self, &mut response, &classification, &context);
        let mut result = CallToolResponse::Complete(response);
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut result);
        Ok(result)
    }
}

#[cfg(test)]
mod firmware_defaults_tests {
    use super::*;
    use serde_json::json;

    fn plan(
        mut fields: Value,
        prior: Option<&ProjectAnalysisJob>,
        unavailable: &[&str],
    ) -> ProjectAnalysisJob {
        fields["job_id"] = json!(uuid::Uuid::new_v4().to_string());
        fields["project_id"] = json!("test-firmware");
        let mut job: ProjectAnalysisJob = serde_json::from_value(fields.clone()).unwrap();
        firmware_defaults(&mut job, fields.as_object().unwrap(), prior, |key| {
            !unavailable.contains(&key)
        });
        job
    }

    fn firmware() -> Value {
        json!({"firmware_workspace_path":"image.fv","firmware_sha256":"a".repeat(64)})
    }

    fn assert_managed_defaults(job: &ProjectAnalysisJob) {
        assert!(job.apply_uefi_types && job.propagate_uefi_tables && job.discover_uefi_guids);
        assert!(job.link_guid_candidates && job.link_service_evidence);
        assert!(!job.export_c && !job.reanalyze && !job.repair_compact_pe_mappings);
    }

    fn assert_unmanaged_defaults(job: &ProjectAnalysisJob) {
        assert!(!job.apply_uefi_types && !job.propagate_uefi_tables && !job.discover_uefi_guids);
        assert!(!job.link_guid_candidates && !job.link_service_evidence);
    }

    #[test]
    fn only_a_managed_firmware_source_enables_the_supported_pipeline() {
        let mut existing = firmware();
        existing["firmware_existing_folder"] = json!("/existing");
        for fields in [firmware(), existing] {
            let job = plan(fields, None, &[]);
            job.validate().unwrap();
            assert_managed_defaults(&job);
        }
        verify_non_firmware_defaults();
    }

    fn verify_non_firmware_defaults() {
        for fields in [
            json!({}),
            json!({"folder":"/firmware"}),
            json!({"program_paths":["/PEI.efi"]}),
            json!({"firmware_workspace_path":"x.fv"}),
        ] {
            let job = plan(fields, None, &[]);
            assert_unmanaged_defaults(&job);
        }
    }

    #[test]
    fn explicit_choices_and_missing_capabilities_control_dependent_stages() {
        let mut fields = firmware();
        fields["apply_uefi_types"] = json!(false);
        fields["link_guid_candidates"] = json!(false);
        let job = plan(fields.clone(), None, &[]);
        assert!(!job.apply_uefi_types && !job.propagate_uefi_tables && !job.discover_uefi_guids);
        assert!(!job.link_guid_candidates && !job.link_service_evidence);
        fields["link_service_evidence"] = json!(true);
        assert!(plan(fields, None, &[]).validate().is_err());
        let limited = plan(
            firmware(),
            None,
            &["propagate_uefi_tables", "link_service_evidence"],
        );
        assert!(limited.discover_uefi_guids && limited.link_guid_candidates);
        assert!(!limited.propagate_uefi_tables && !limited.link_service_evidence);
        let retry = plan(firmware(), Some(&limited), &[]);
        assert!(!retry.propagate_uefi_tables && !retry.link_service_evidence);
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
