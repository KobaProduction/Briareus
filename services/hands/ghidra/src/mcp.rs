//! Native public MCP facade. The Gateway remains the authorization boundary.
use axum::http::request::Parts;
use std::time::Instant;

use briareus_hand_core::{AuditReporter, HandError, Telemetry};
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
    pub audit: AuditReporter,
    pub telemetry: Telemetry,
    pub transfers: Option<Transfers>,
    pub supervisor: Option<crate::supervisor::Supervisor>,
    pub session_settings: Option<crate::session_settings::SessionSettings>,
    pub jobs: Option<crate::jobs::Jobs>,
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

impl Ghidra {
    async fn local(
        &self,
        kind: LocalTool,
        args: Arguments,
        catalog: &Catalog,
    ) -> Result<Value, EngineError> {
        match kind {
            LocalTool::ListScripts
            | LocalTool::ReadScript
            | LocalTool::InstallScript
            | LocalTool::StartStoredScriptJob => {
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
                    LocalTool::ReadScript => {
                        local_args(&args, &["project_id", "script_name"])?;
                        let source =
                            transfers.read_script(id, string_arg(&args, "script_name", true)?)?;
                        Ok(
                            serde_json::json!({"project_id":id,"script_name":source.identity.script_name,"source_sha256":source.identity.source_sha256,"code":source.code}),
                        )
                    }
                    LocalTool::InstallScript => {
                        local_args(&args, &["project_id", "script_name", "source_sha256"])?;
                        transfers.install_script(
                            id,
                            string_arg(&args, "script_name", true)?,
                            string_arg(&args, "source_sha256", true)?,
                        )
                    }
                    _ => {
                        let jobs = self
                            .jobs
                            .as_ref()
                            .ok_or(EngineError::Invalid("managed jobs not configured"))?;
                        let decoded =
                            serde_json::from_value(Value::Object(args)).map_err(|_| {
                                EngineError::Invalid("invalid stored script job arguments")
                            })?;
                        jobs.start_stored_script(&self.projects, decoded, transfers)
                            .await
                    }
                }
            }
            LocalTool::FirmwareDependencyClosure => {
                local_args(&args, &["project_id", "job_id", "roots"])?;
                let project = string_arg(&args, "project_id", true)?;
                let job = string_arg(&args, "job_id", true)?;
                let roots: Vec<String> = serde_json::from_value(
                    args.get("roots")
                        .cloned()
                        .ok_or(EngineError::Invalid("roots required"))?,
                )
                .map_err(|_| {
                    EngineError::Invalid("roots must be an array of exact program paths")
                })?;
                self.jobs
                    .as_ref()
                    .ok_or(EngineError::Invalid("managed jobs not configured"))?
                    .firmware_dependency_closure(project, job, &roots)
            }
            LocalTool::VerifyProjectAnalysisJob => {
                local_args(&args, &["project_id", "job_id"])?;
                let project = string_arg(&args, "project_id", true)?;
                let job = string_arg(&args, "job_id", true)?;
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
            LocalTool::JobList | LocalTool::JobDiscardOutput => {
                let jobs = self
                    .jobs
                    .as_ref()
                    .ok_or(EngineError::Invalid("managed jobs not configured"))?;
                if kind == LocalTool::JobDiscardOutput {
                    local_args(&args, &["job_id", "output_sha256"])?;
                    jobs.discard_output(
                        string_arg(&args, "job_id", true)?,
                        args.get("output_sha256")
                            .and_then(Value::as_str)
                            .ok_or(EngineError::Invalid("output_sha256"))?,
                    )
                } else {
                    local_args(&args, &["project_id", "offset", "limit"])?;
                    let integer = |name: &str, default: usize| match args.get(name) {
                        None => Ok(default),
                        Some(v) => v
                            .as_u64()
                            .and_then(|v| usize::try_from(v).ok())
                            .ok_or(EngineError::Invalid("invalid job list pagination")),
                    };
                    jobs.list(
                        string_arg(&args, "project_id", true)?,
                        integer("offset", 0)?,
                        integer("limit", 50)?,
                    )
                }
            }
            LocalTool::StartScriptJob
            | LocalTool::StartBehaviorJob
            | LocalTool::StartProjectAnalysisJob
            | LocalTool::JobStatus
            | LocalTool::JobRead
            | LocalTool::JobCancel => {
                let jobs = self
                    .jobs
                    .as_ref()
                    .ok_or(EngineError::Invalid("managed jobs not configured"))?;
                let decode =
                    |_: serde_json::Error| EngineError::Invalid("invalid managed job arguments");
                match kind {
                    LocalTool::StartScriptJob => {
                        jobs.start_script(
                            &self.projects,
                            serde_json::from_value(Value::Object(args)).map_err(decode)?,
                        )
                        .await
                    }
                    LocalTool::StartBehaviorJob => {
                        jobs.start_behavior(
                            &self.projects,
                            serde_json::from_value(Value::Object(args)).map_err(decode)?,
                        )
                        .await
                    }
                    LocalTool::StartProjectAnalysisJob => {
                        for field in [
                            "recover_direct_calls",
                            "recover_functions",
                            "apply_uefi_types",
                            "discover_uefi_guids",
                            "propagate_uefi_tables",
                            "link_guid_candidates",
                            "link_service_evidence",
                            "repair_compact_pe_mappings",
                        ] {
                            if args.get(field).and_then(Value::as_bool) == Some(true)
                                && !catalog
                                    .get("start_project_analysis_job")
                                    .is_some_and(|entry| {
                                        entry
                                            .tool
                                            .input_schema
                                            .get("properties")
                                            .and_then(Value::as_object)
                                            .is_some_and(|p| p.contains_key(field))
                                    })
                            {
                                return Err(EngineError::Invalid(
                                    "Requested native analysis capability is unavailable",
                                ));
                            }
                        }
                        if (args.contains_key("firmware_workspace_path")
                            || args.contains_key("firmware_sha256"))
                            && catalog.get("import_workspace_firmware_section").is_none()
                        {
                            return Err(EngineError::Invalid(
                                "Managed firmware import is unavailable",
                            ));
                        }
                        if args.contains_key("firmware_existing_folder")
                            && !catalog
                                .get("start_project_analysis_job")
                                .is_some_and(|entry| {
                                    entry
                                        .tool
                                        .input_schema
                                        .get("properties")
                                        .and_then(Value::as_object)
                                        .is_some_and(|p| p.contains_key("firmware_existing_folder"))
                                })
                        {
                            return Err(EngineError::Invalid(
                                "Managed existing firmware binding is unavailable",
                            ));
                        }
                        jobs.start_project_analysis_with_export(
                            &self.projects,
                            serde_json::from_value(Value::Object(args)).map_err(decode)?,
                            self.transfers.clone(),
                        )
                        .await
                    }
                    LocalTool::JobStatus | LocalTool::JobCancel => {
                        local_args(&args, &["job_id"])?;
                        let id = string_arg(&args, "job_id", true)?;
                        if kind == LocalTool::JobStatus {
                            jobs.status(id)
                        } else {
                            jobs.cancel(id)
                        }
                    }
                    _ => {
                        local_args(&args, &["job_id", "cursor", "max_bytes"])?;
                        let integer = |name: &str, default: usize| match args.get(name) {
                            None => Ok(default),
                            Some(value) => value
                                .as_u64()
                                .and_then(|v| usize::try_from(v).ok())
                                .ok_or(EngineError::Invalid("invalid job cursor or size")),
                        };
                        jobs.read(
                            string_arg(&args, "job_id", true)?,
                            integer("cursor", 0)?,
                            integer("max_bytes", 65536)?,
                        )
                    }
                }
            }
            LocalTool::ImportWorkspaceFile
            | LocalTool::InventoryWorkspaceFirmware
            | LocalTool::ImportWorkspaceFirmwareSection
            | LocalTool::ImportWorkspaceProgram
            | LocalTool::RestoreWorkspaceProject
            | LocalTool::ExportProgramToWorkspace
            | LocalTool::ArchiveProjectToWorkspace => {
                let transfers = self
                    .transfers
                    .as_ref()
                    .ok_or(EngineError::Invalid("workspace transfer is not configured"))?;
                let decode =
                    |_: serde_json::Error| EngineError::Invalid("invalid transfer arguments");
                let args = Value::Object(args);
                match kind {
                    LocalTool::InventoryWorkspaceFirmware => {
                        transfers
                            .inventory_firmware(
                                &self.projects,
                                serde_json::from_value::<InventoryFirmware>(args)
                                    .map_err(decode)?,
                            )
                            .await
                    }
                    LocalTool::ImportWorkspaceFirmwareSection => {
                        transfers
                            .import_firmware_section(
                                &self.projects,
                                serde_json::from_value::<ImportFirmwareSection>(args)
                                    .map_err(decode)?,
                            )
                            .await
                    }
                    LocalTool::ImportWorkspaceFile => {
                        transfers
                            .import_file(
                                &self.projects,
                                serde_json::from_value::<ImportFile>(args).map_err(decode)?,
                            )
                            .await
                    }
                    LocalTool::ImportWorkspaceProgram => {
                        transfers
                            .import_program(
                                &self.projects,
                                serde_json::from_value::<ImportProgram>(args).map_err(decode)?,
                            )
                            .await
                    }
                    LocalTool::RestoreWorkspaceProject => {
                        transfers
                            .restore_project(
                                &self.projects,
                                serde_json::from_value::<RestoreProject>(args).map_err(decode)?,
                            )
                            .await
                    }
                    LocalTool::ExportProgramToWorkspace => {
                        transfers
                            .export_program(
                                &self.projects,
                                serde_json::from_value::<ExportProgram>(args).map_err(decode)?,
                            )
                            .await
                    }
                    _ => {
                        transfers
                            .archive_project(
                                &self.projects,
                                serde_json::from_value::<ArchiveProject>(args).map_err(decode)?,
                            )
                            .await
                    }
                }
            }
            LocalTool::RecoverWorker
            | LocalTool::StopWorker
            | LocalTool::StartWorker
            | LocalTool::HeapSettings
            | LocalTool::SetHeap => {
                let supervisor = self
                    .supervisor
                    .as_ref()
                    .ok_or(EngineError::Invalid("native supervisor not configured"))?;
                let index = worker_index(&args)?;
                if kind == LocalTool::HeapSettings {
                    local_args(&args, &["worker_index"])?;
                    return self.projects.worker_heap_settings(supervisor, index).await;
                }
                let (action, heap, timeout) = if kind == LocalTool::SetHeap {
                    local_args(&args, &["worker_index", "max_heap_mb"])?;
                    (
                        "heap",
                        Some(
                            args.get("max_heap_mb")
                                .and_then(Value::as_u64)
                                .and_then(|v| u32::try_from(v).ok())
                                .ok_or(EngineError::Invalid("max_heap_mb"))?,
                        ),
                        30.0,
                    )
                } else {
                    local_args(&args, &["worker_index", "timeout_seconds"])?;
                    let seconds = match args.get("timeout_seconds") {
                        Some(v) => v
                            .as_f64()
                            .filter(|v| v.is_finite() && (1.0..=60.0).contains(v))
                            .ok_or(EngineError::Invalid("timeout_seconds"))?,
                        None => 30.0,
                    };
                    (
                        match kind {
                            LocalTool::RecoverWorker => "recover",
                            LocalTool::StopWorker => "stop",
                            _ => "start",
                        },
                        None,
                        seconds,
                    )
                };
                let value = self
                    .projects
                    .control_worker(
                        supervisor,
                        index,
                        action,
                        heap,
                        std::time::Duration::from_secs_f64(timeout),
                    )
                    .await?;
                if let Some(jobs) = &self.jobs {
                    jobs.reconcile_worker(index)?;
                }
                Ok(value)
            }
            LocalTool::ListToolGroups => {
                local_args(&args, &[])?;
                Ok(catalog.groups())
            }
            LocalTool::LoadToolGroup => {
                local_args(&args, &["group"])?;
                catalog.load_group(string_arg(&args, "group", true)?)
            }
            LocalTool::SessionSettings | LocalTool::SetIdleTimeout => {
                let settings = self
                    .session_settings
                    .as_ref()
                    .ok_or(EngineError::Invalid("session settings not configured"))?;
                if kind == LocalTool::SessionSettings {
                    local_args(&args, &[])?;
                    settings.get()
                } else {
                    local_args(&args, &["idle_timeout_seconds"])?;
                    settings.set(
                        args.get("idle_timeout_seconds")
                            .and_then(Value::as_f64)
                            .ok_or(EngineError::Invalid("idle_timeout_seconds"))?,
                    )
                }
            }
            LocalTool::CreateProject => {
                local_args(&args, &["name", "parent_dir"])?;
                self.projects
                    .create_project(
                        string_arg(&args, "name", true)?,
                        string_arg(&args, "parent_dir", false)?,
                    )
                    .await
            }
            LocalTool::DeleteProject => {
                local_args(&args, &["project_id"])?;
                self.projects
                    .delete_project(string_arg(&args, "project_id", true)?)
                    .await
            }
            LocalTool::ReleaseSession => {
                local_args(&args, &["project_id", "close_project"])?;
                if !bool_arg(&args, "close_project", Some(true))? {
                    return Err(EngineError::Invalid(
                        "cannot release ownership while the native project remains open",
                    ));
                }
                self.projects
                    .close_project(string_arg(&args, "project_id", true)?)
                    .await
            }
            LocalTool::SetWorkerEnabled => {
                local_args(&args, &["worker_index", "enabled", "close_project"])?;
                if bool_arg(&args, "enabled", None)?
                    && let Some(supervisor) = &self.supervisor
                    && supervisor.stopped(worker_index(&args)?)?
                {
                    return Err(EngineError::Invalid(
                        "worker is physically stopped; call start_worker",
                    ));
                }
                self.projects
                    .set_worker_enabled(
                        worker_index(&args)?,
                        bool_arg(&args, "enabled", None)?,
                        bool_arg(&args, "close_project", Some(true))?,
                    )
                    .await
            }
            LocalTool::ClearWorkerQueue => {
                local_args(&args, &["worker_index"])?;
                let status = self.projects.workers().await;
                let mut worker = status["workers"]
                    .get(worker_index(&args)?)
                    .cloned()
                    .ok_or(EngineError::Invalid("worker_index"))?;
                worker["cancelled_total"] = serde_json::json!(0);
                worker["cancelled_queued"] = serde_json::json!(0);
                worker["cancelled_running"] = serde_json::json!(0);
                Ok(worker)
            }
            LocalTool::ListProjects => {
                local_args(&args, &["query", "search_dir"])?;
                self.projects
                    .list_projects(
                        string_arg(&args, "query", false)?,
                        string_arg(&args, "search_dir", false)?,
                    )
                    .await
            }
            LocalTool::OpenProject | LocalTool::CloseProject | LocalTool::SessionInfo => {
                local_args(&args, &["project_id"])?;
                let id = string_arg(&args, "project_id", true)?;
                match kind {
                    LocalTool::OpenProject => self.projects.open_project(id).await,
                    LocalTool::CloseProject => self.projects.close_project(id).await,
                    _ => self.projects.session_info(id).await,
                }
            }
            LocalTool::SearchTools => {
                local_args(&args, &["query", "limit"])?;
                let limit = match args.get("limit") {
                    None => 15,
                    Some(value) => value
                        .as_u64()
                        .ok_or(EngineError::Invalid("limit"))?
                        .clamp(1, 100) as usize,
                };
                Ok(catalog.search(string_arg(&args, "query", false)?, limit))
            }
            LocalTool::CheckTools => {
                local_args(&args, &["tools"])?;
                Ok(catalog.check(string_arg(&args, "tools", true)?))
            }
        }
    }

    async fn invoke(&self, name: &str, args: Arguments) -> Result<Value, EngineError> {
        let catalog = if matches!(
            name,
            "search_tools" | "check_tools" | "list_tool_groups" | "load_tool_group"
        ) {
            self.catalog.refresh(&self.projects).await?
        } else {
            self.catalog.snapshot().await
        };
        let entry = catalog
            .get(name)
            .ok_or(EngineError::Invalid("unknown tool"))?;
        if let Some(jobs) = &self.jobs
            && let Some(id) = args.get("project_id").and_then(Value::as_str)
            && !matches!(
                &entry.target,
                Target::Local(
                    LocalTool::JobStatus
                        | LocalTool::JobRead
                        | LocalTool::JobCancel
                        | LocalTool::StartScriptJob
                        | LocalTool::StartBehaviorJob
                        | LocalTool::StartProjectAnalysisJob
                        | LocalTool::StartStoredScriptJob
                        | LocalTool::JobList
                        | LocalTool::ListScripts
                        | LocalTool::ReadScript
                        | LocalTool::SessionInfo
                )
            )
        {
            jobs.ensure_project_available(id)?;
        }
        match &entry.target {
            Target::Local(kind) => self.local(*kind, args, &catalog).await,
            Target::Native(native) => {
                let id = string_arg(&args, "project_id", true)?.to_owned();
                if matches!(
                    native.path.as_str(),
                    "/get_function_callers"
                        | "/get_function_callees"
                        | "/get_function_call_graph"
                        | "/get_function_xrefs"
                ) && !["name", "address"].iter().any(|key| {
                    args.get(*key)
                        .and_then(Value::as_str)
                        .is_some_and(|v| !v.trim().is_empty())
                }) {
                    return Err(EngineError::Invalid("name or address is required"));
                }
                let mut request =
                    crate::dispatch::NativeRequest::from_descriptor(native, args, true)?;
                let mut lease = self.projects.lease(&id).await?;
                // Context switching must not use Java's partial path matching.
                // Documentation merges must select two exact open programs.
                // Deletion and folder relocation must not implicitly close
                // unsaved programs or strand an open program handle.
                if matches!(
                    request.path.as_str(),
                    "/switch_program"
                        | "/merge_program_documentation"
                        | "/delete_file"
                        | "/move_folder"
                ) {
                    let programs = lease
                        .request(
                            reqwest::Method::GET,
                            "/list_open_programs",
                            &std::collections::BTreeMap::new(),
                            None,
                            std::time::Duration::from_secs(30),
                        )
                        .await?;
                    let entries = programs["programs"]
                        .as_array()
                        .ok_or(EngineError::InvalidResponse)?;
                    let body = request.body.as_ref();
                    let exact = |selector: &str| {
                        entries
                            .iter()
                            .filter(|p| {
                                p["name"].as_str() == Some(selector)
                                    || p["path"].as_str() == Some(selector)
                            })
                            .count()
                            == 1
                    };
                    match request.path.as_str() {
                        "/switch_program" => {
                            let selector = request
                                .query
                                .get("program")
                                .ok_or(EngineError::Invalid("program is required"))?;
                            if !exact(selector) {
                                return Err(EngineError::Invalid(
                                    "select exactly one open program",
                                ));
                            }
                            let selected = entries
                                .iter()
                                .find(|p| {
                                    p["name"].as_str() == Some(selector)
                                        || p["path"].as_str() == Some(selector)
                                })
                                .ok_or(EngineError::InvalidResponse)?;
                            let name = selected["name"]
                                .as_str()
                                .ok_or(EngineError::InvalidResponse)?;
                            if entries
                                .iter()
                                .filter(|p| {
                                    p["name"]
                                        .as_str()
                                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
                                })
                                .count()
                                != 1
                            {
                                return Err(EngineError::Invalid(
                                    "program name is ambiguous in native worker",
                                ));
                            }
                            request.query.insert("program".into(), name.into());
                        }
                        "/merge_program_documentation"
                            if !["source", "target"].iter().all(|key| {
                                body.and_then(|b| b.get(*key))
                                    .and_then(Value::as_str)
                                    .is_some_and(exact)
                            }) =>
                        {
                            return Err(EngineError::Invalid("select two exact open programs"));
                        }
                        "/delete_file" | "/move_folder" => {
                            let key = if request.path == "/delete_file" {
                                "filePath"
                            } else {
                                "sourcePath"
                            };
                            let path = body
                                .and_then(|b| b.get(key))
                                .and_then(Value::as_str)
                                .ok_or(EngineError::Invalid("project path required"))?;
                            if !path.starts_with('/')
                                || path == "/"
                                || path.ends_with('/')
                                || path.split('/').skip(1).any(|p| {
                                    p.is_empty() || p == "." || p == ".." || p.contains('\\')
                                })
                            {
                                return Err(EngineError::Invalid(
                                    "canonical project path required",
                                ));
                            }
                            if entries.iter().any(|entry| {
                                entry["path"].as_str().is_some_and(|p| {
                                    p.eq_ignore_ascii_case(path)
                                        || (request.path == "/move_folder"
                                            && p.to_ascii_lowercase().starts_with(&format!(
                                                "{}/",
                                                path.to_ascii_lowercase()
                                            )))
                                })
                            }) {
                                return Err(EngineError::CallerRejected("Close affected open programs before deleting or moving their folder".into()));
                            }
                        }
                        _ => {}
                    }
                }
                let value = lease
                    .request(
                        request.method,
                        &request.path,
                        &request.query,
                        request.body.as_ref(),
                        request.timeout,
                    )
                    .await?;
                Ok(value)
            }
        }
    }
}

fn outcome(error: &EngineError) -> HandError {
    match error {
        EngineError::Invalid(_) => HandError::Invalid("invalid request".into()),
        EngineError::CallerRejected(_) => HandError::Invalid("operation rejected".into()),
        EngineError::Rejected(_) => HandError::Runtime("native operation failed"),
        EngineError::Configuration => HandError::Configuration,
        EngineError::InvalidResponse => HandError::InvalidResponse,
        EngineError::OutcomeUnknown | EngineError::TransferIncomplete(_) => HandError::Transport,
    }
}

impl ServerHandler for Ghidra {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("ghidra", env!("CARGO_PKG_VERSION")))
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
        Ok(ListToolsResult::with_all_items(catalog.tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let name = request.name.as_ref();
        let metric = if self.catalog.snapshot().await.get(name).is_some() {
            name
        } else {
            "unknown_tool"
        };
        let result = self
            .invoke(name, request.arguments.unwrap_or_default())
            .await;
        let classification = result.as_ref().map(|_| ()).map_err(outcome);
        let forwarded = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.headers.get("x-koba-proxy-origin"))
            .and_then(|value| value.to_str().ok())
            .is_some_and(|origin| origin == "analysis-g");
        if !forwarded {
            self.audit
                .record_outcome("ghidra", metric, "", started, &classification);
        }
        self.telemetry.record_outcome(
            "ghidra",
            metric,
            started,
            classification.as_ref().map(|_| ()),
        );
        let mut response = match result {
            Ok(value) if value.is_object() => CallToolResult::structured(value),
            Ok(value) => CallToolResult::success(vec![ContentBlock::text(match value {
                Value::String(text) => text,
                other => other.to_string(),
            })]),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        };
        if forwarded && let Err(error) = &classification {
            let mut meta = response.meta.take().unwrap_or_default();
            meta.0.insert(
                "briareus.outcome".into(),
                serde_json::json!(if error.is_caller_rejection() {
                    "caller_rejected"
                } else {
                    "runtime_error"
                }),
            );
            meta.0.insert(
                "briareus.diagnostic_owner".into(),
                serde_json::json!(self.telemetry.enabled()),
            );
            response.meta = Some(meta);
        }
        Ok(CallToolResponse::Complete(response))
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
