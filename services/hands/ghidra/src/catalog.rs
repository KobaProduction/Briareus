//! The public contract is projected from native descriptors, not a second engine.
//! Worker-global operations require a separate orchestration contract.
use std::{collections::BTreeMap, sync::Arc};

use rmcp::model::{MetaObject, Tool};
use serde_json::{Value, json};

use crate::{
    dispatch::supports_synthetic_dry_run,
    engine::{Arguments, EngineError, NativeParam, NativeSchema, NativeTool},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalTool {
    ListProjects,
    OpenProject,
    CloseProject,
    SessionInfo,
    ReleaseSession,
    CreateProject,
    DeleteProject,
    SetWorkerEnabled,
    ClearWorkerQueue,
    SessionSettings,
    SetIdleTimeout,
    StartScriptJob,
    StartBehaviorJob,
    StartProjectAnalysisJob,
    JobStatus,
    VerifyProjectAnalysisJob,
    FirmwareDependencyClosure,
    JobRead,
    JobCancel,
    JobList,
    JobDiscardOutput,
    ListScripts,
    ReadScript,
    InstallScript,
    StartStoredScriptJob,
    ListToolGroups,
    LoadToolGroup,
    RecoverWorker,
    StopWorker,
    StartWorker,
    HeapSettings,
    SetHeap,
    SearchTools,
    CheckTools,
    ImportWorkspaceFile,
    InventoryWorkspaceFirmware,
    ImportWorkspaceFirmwareSection,
    ImportWorkspaceProgram,
    RestoreWorkspaceProject,
    ExportProgramToWorkspace,
    ArchiveProjectToWorkspace,
}

#[derive(Clone, PartialEq)]
pub enum Target {
    Local(LocalTool),
    Native(NativeTool),
}

#[derive(Clone)]
pub struct Entry {
    pub tool: Tool,
    pub target: Target,
    pub group: String,
}

#[derive(Clone)]
pub struct Catalog(
    Arc<BTreeMap<String, Entry>>,
    Arc<BTreeMap<String, NativeTool>>,
);

/// Runtime-owned capability gates are fixed by the Hand's configuration,
/// not by newly discovered Java descriptors.
#[derive(Clone, Copy, Default)]
pub struct CatalogRuntime {
    pub transfers: bool,
    pub storage: bool,
    pub management: bool,
    pub supervisor: bool,
    pub session_settings: bool,
    pub jobs: bool,
    pub scripts: bool,
}

impl CatalogRuntime {
    pub fn build(self, schema: NativeSchema) -> Result<Catalog, EngineError> {
        Catalog::with_supervisor(
            schema.clone(),
            self.transfers,
            self.storage,
            self.management,
            self.supervisor,
        )?
        .with_session_settings(self.session_settings)
        .with_jobs(&schema, self.jobs, self.scripts)?
        .with_stored_scripts(self.jobs && self.transfers && self.scripts)
    }
}

/// Atomic agreed snapshots shared by all MCP sessions. Explicit discovery
/// refreshes; ordinary native calls retain one immutable dispatch contract.
#[derive(Clone)]
pub struct LiveCatalog {
    snapshot: Arc<tokio::sync::RwLock<Catalog>>,
    refresh: Arc<tokio::sync::Mutex<()>>,
    runtime: CatalogRuntime,
}

impl LiveCatalog {
    pub fn new(catalog: Catalog, runtime: CatalogRuntime) -> Self {
        Self {
            snapshot: Arc::new(tokio::sync::RwLock::new(catalog)),
            refresh: Arc::new(tokio::sync::Mutex::new(())),
            runtime,
        }
    }

    pub async fn snapshot(&self) -> Catalog {
        self.snapshot.read().await.clone()
    }

    pub async fn refresh(
        &self,
        projects: &crate::projects::ProjectPool,
    ) -> Result<Catalog, EngineError> {
        let _guard = self.refresh.lock().await;
        let mut schemas = projects.probe_schemas().await?.into_iter();
        let next = self
            .runtime
            .build(schemas.next().ok_or(EngineError::InvalidResponse)?)?;
        for schema in schemas {
            if !next.same_contract(&self.runtime.build(schema)?) {
                return Err(EngineError::Rejected(
                    "Native worker catalogs differ during refresh".into(),
                ));
            }
        }
        *self.snapshot.write().await = next.clone();
        Ok(next)
    }
}

// Program-scoped native operations use the existing descriptor contract.
// Operations that affect the worker/project identity or another service need
// explicit orchestration and must never fall through this route.
fn project_scoped(native: &NativeTool) -> bool {
    let path = native.path.as_str();
    if matches!(
        path,
        "/run_ghidra_script"
            | "/run_script_inline"
            | "/match_firmware_existing"
            | "/bind_firmware_existing_section"
            | "/apply_firmware_uefi_types"
            | "/discover_firmware_guids"
            | "/propagate_firmware_table_types"
            | "/archive_ingest_function"
            | "/archive_ingest_program"
    ) {
        return false;
    }
    if matches!(
        path,
        "/list_open_programs"
            | "/list_project_files"
            | "/open_program"
            | "/load_program_from_project"
            | "/close_program"
            | "/get_project_info"
            | "/get_storage_info"
            | "/save_all_programs"
            | "/create_folder"
            | "/delete_file"
            | "/move_file"
            | "/move_folder"
            | "/merge_program_documentation"
            | "/check_connection"
            | "/health"
            | "/get_version"
            | "/convert_number"
            | "/mcp/schema"
    ) {
        return true;
    }
    matches!(
        native.category.as_str(),
        "analysis"
            | "comment"
            | "datatype"
            | "documentation"
            | "function"
            | "listing"
            | "program"
            | "symbol"
            | "xref"
            | "emulation"
            | "malware"
    ) && native
        .params
        .iter()
        .any(|param| program_selector(&param.name))
}

fn native_name(native: &NativeTool) -> &str {
    if native.path == "/mcp/schema" {
        "mcp_schema"
    } else {
        native.path.trim_start_matches('/')
    }
}

fn program_selector(name: &str) -> bool {
    name == "program" || name.ends_with("_program") || name.starts_with("program_")
}

fn parameter_schema(param: &NativeParam) -> Result<Value, EngineError> {
    Ok(match param.kind.as_str() {
        "string" | "address" => json!({"type":"string"}),
        "json" => json!({"anyOf":[{"type":"string"},{"type":"object"},{"type":"array"}]}),
        "any" => json!({}),
        "integer" | "number" | "boolean" | "array" | "object" => json!({"type":param.kind}),
        _ => return Err(EngineError::InvalidResponse),
    })
}

fn typed_default(param: &NativeParam) -> Option<Value> {
    let value = param.default.clone()?;
    if let Some(text) = value.as_str() {
        return match param.kind.as_str() {
            "integer" => text.parse::<i64>().ok().map(Value::from),
            "number" => text.parse::<f64>().ok().map(Value::from),
            "boolean" => match text.to_ascii_lowercase().as_str() {
                "true" => Some(Value::Bool(true)),
                "false" => Some(Value::Bool(false)),
                _ => None,
            },
            "array" => serde_json::from_str::<Value>(text)
                .ok()
                .filter(Value::is_array),
            "object" => serde_json::from_str::<Value>(text)
                .ok()
                .filter(Value::is_object),
            _ => Some(value),
        };
    }
    Some(value)
}

fn make_schema(properties: Arguments, required: Vec<String>) -> Arguments {
    Arguments::from_iter([
        ("type".into(), json!("object")),
        ("properties".into(), Value::Object(properties)),
        ("required".into(), json!(required)),
        ("additionalProperties".into(), Value::Bool(false)),
    ])
}

fn native_entry(native: NativeTool, public: &str, description: &str) -> Result<Entry, EngineError> {
    let mut properties = Arguments::from_iter([(
        "project_id".into(),
        json!({"type":"string","description":"Stable project identifier from list_projects"}),
    )]);
    let mut required = vec!["project_id".into()];
    for param in &native.params {
        if param.name.is_empty()
            || param.name.len() > 128
            || !param
                .name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            || !(param.source == "query" || (native.method == "POST" && param.source == "body"))
        {
            return Err(EngineError::InvalidResponse);
        }
        let name = param.name.clone();
        if properties.contains_key(&name) {
            return Err(EngineError::InvalidResponse);
        }
        let mut property = parameter_schema(param)?;
        if !param.description.trim().is_empty() {
            property["description"] = json!(param.description);
        }
        if !program_selector(&param.name)
            && let Some(default) = typed_default(param)
        {
            property["default"] = default;
        }
        // Keep real native selector semantics; no implicit selection of a program.
        if param.required || program_selector(&param.name) {
            required.push(name.clone());
        }
        properties.insert(name, property);
    }
    if supports_synthetic_dry_run(&native) && !properties.contains_key("dry_run") {
        properties.insert(
            "dry_run".into(),
            json!({"type":"boolean","default":false,
            "description":"Request a native dry run without persisting program changes."}),
        );
    }
    let schema = make_schema(properties, required);
    let mut tool = Tool::new(public.to_owned(), description.to_owned(), schema);
    // Presentation metadata, not execution authority.
    let mut meta = MetaObject::new();
    meta.0
        .insert("briareus".into(), json!({"native_group": native.category}));
    tool.meta = Some(meta);
    Ok(Entry {
        tool,
        group: native.category.clone(),
        target: Target::Native(native),
    })
}

fn local_entry(
    kind: LocalTool,
    name: &str,
    description: &str,
    fields: &[(&str, &str, bool)],
) -> Entry {
    let properties = fields
        .iter()
        .map(|(name, kind, _)| {
            (
                (*name).into(),
                if *kind == "array" {
                    json!({"type":"array","items":{"type":"string"}})
                } else {
                    json!({"type":kind})
                },
            )
        })
        .collect();
    let required = fields
        .iter()
        .filter(|(_, _, required)| *required)
        .map(|(name, _, _)| (*name).into())
        .collect();
    Entry {
        tool: Tool::new(
            name.to_owned(),
            description.to_owned(),
            make_schema(properties, required),
        ),
        group: "project".into(),
        target: Target::Local(kind),
    }
}

fn compact_pe_repair_parameter(tool: &NativeTool) -> bool {
    tool.path == "/bind_firmware_existing_section"
        && tool.params.iter().any(|p| {
            p.name == "repair_compact_pe_mappings"
                && p.kind == "boolean"
                && p.source == "body"
                && !p.required
                && typed_default(p) == Some(Value::Bool(false))
        })
}

// A local transfer is published only when its required native contract exists.
// These endpoints are not exposed as direct public tools.
fn transfer_contract(schema: &NativeSchema) -> BTreeMap<String, NativeTool> {
    let endpoints: &[(&str, &[(&str, &str)])] = &[
        (
            "/artifact_stage_begin",
            &[
                ("name", "string"),
                ("size_bytes", "integer"),
                ("sha256", "string"),
            ],
        ),
        (
            "/artifact_stage_write",
            &[
                ("stage_id", "string"),
                ("offset", "integer"),
                ("data_base64", "string"),
            ],
        ),
        ("/artifact_stage_finish", &[("stage_id", "string")]),
        ("/artifact_stage_cancel", &[("stage_id", "string")]),
        (
            "/inventory_firmware_container",
            &[("file_path", "string"), ("sha256", "string")],
        ),
        (
            "/match_firmware_existing",
            &[
                ("file_path", "string"),
                ("sha256", "string"),
                ("folder", "string"),
            ],
        ),
        (
            "/bind_firmware_existing_section",
            &[
                ("file_path", "string"),
                ("sha256", "string"),
                ("section_path", "string"),
                ("section_sha256", "string"),
                ("program_path", "string"),
                ("domain_file_id", "string"),
            ],
        ),
        (
            "/import_firmware_section",
            &[
                ("file_path", "string"),
                ("sha256", "string"),
                ("section_path", "string"),
                ("section_sha256", "string"),
            ],
        ),
        (
            "/import_file",
            &[
                ("file_path", "string"),
                ("project_folder", "string"),
                ("language", "string"),
                ("compiler_spec", "string"),
                ("auto_analyze", "boolean"),
            ],
        ),
        (
            "/import_program",
            &[
                ("gzf_path", "string"),
                ("target_folder", "string"),
                ("target_name", "string"),
                ("overwrite", "boolean"),
            ],
        ),
        (
            "/restore_project",
            &[
                ("gar_path", "string"),
                ("parent_dir", "string"),
                ("project_name", "string"),
            ],
        ),
        (
            "/export_program",
            &[
                ("program_name", "string"),
                ("output_dir", "string"),
                ("output_name", "string"),
            ],
        ),
        (
            "/archive_project",
            &[("output_dir", "string"), ("output_name", "string")],
        ),
        (
            "/artifact_file_read",
            &[
                ("path", "string"),
                ("offset", "integer"),
                ("length", "integer"),
            ],
        ),
        ("/artifact_file_delete", &[("path", "string")]),
    ];
    let mut result = BTreeMap::new();
    for &(path, params) in endpoints {
        let matching: Vec<_> = schema
            .tools
            .iter()
            .filter(|tool| tool.path == path)
            .collect();
        if let [tool] = matching.as_slice()
            && tool.method == "POST"
            && tool.params.len() == params.len() + usize::from(compact_pe_repair_parameter(tool))
            && params.iter().all(|(name, kind)| {
                tool.params.iter().any(|param| {
                    param.name == *name && param.kind == *kind && param.source == "body"
                })
            })
        {
            result.insert(path.to_owned(), (*tool).clone());
        }
    }
    let storage: Vec<_> = schema
        .tools
        .iter()
        .filter(|t| t.path == "/get_storage_info")
        .collect();
    if let [tool] = storage.as_slice()
        && tool.method == "GET"
        && tool.params.is_empty()
    {
        result.insert(tool.path.clone(), (*tool).clone());
    }
    result
}

fn transfer_entries(contract: &BTreeMap<String, NativeTool>) -> Vec<Entry> {
    let has = |paths: &[&str]| paths.iter().all(|path| contract.contains_key(*path));
    let stage = has(&[
        "/artifact_stage_begin",
        "/artifact_stage_write",
        "/artifact_stage_finish",
        "/artifact_stage_cancel",
    ]);
    let download = has(&[
        "/get_storage_info",
        "/artifact_file_read",
        "/artifact_file_delete",
    ]);
    let mut entries = Vec::new();
    if stage && has(&["/inventory_firmware_container"]) {
        entries.push(local_entry(
            LocalTool::InventoryWorkspaceFirmware,
            "inventory_workspace_firmware",
            "Enumerate native FV executable-section provenance and DEPEX in a staged workspace artifact. Read only; corpus completeness is not established.",
            &[("project_id", "string", true), ("workspace_path", "string", true)],
        ));
    }
    if stage && has(&["/inventory_firmware_container", "/import_firmware_section"]) {
        entries.push(local_entry(
            LocalTool::ImportWorkspaceFirmwareSection,
            "import_workspace_firmware_section",
            "Import one exact section from a verified workspace firmware inventory using the native loader. No overwrite or raw fallback.",
            &[("project_id", "string", true), ("workspace_path", "string", true), ("container_sha256", "string", true), ("section_path", "string", true), ("section_sha256", "string", true)],
        ));
    }
    if stage && has(&["/import_file"]) {
        entries.push(local_entry(
            LocalTool::ImportWorkspaceFile,
            "import_workspace_file",
            "Import a workspace file via native artifact staging.",
            &[
                ("project_id", "string", true),
                ("workspace_path", "string", true),
                ("project_folder", "string", false),
                ("language", "string", false),
                ("compiler_spec", "string", false),
                ("auto_analyze", "boolean", false),
            ],
        ));
    }
    if stage && has(&["/import_program"]) {
        entries.push(local_entry(
            LocalTool::ImportWorkspaceProgram,
            "import_workspace_program",
            "Import a packed program from the workspace.",
            &[
                ("project_id", "string", true),
                ("workspace_path", "string", true),
                ("target_folder", "string", false),
                ("target_name", "string", false),
                ("overwrite", "boolean", false),
            ],
        ));
    }
    if stage && has(&["/restore_project"]) {
        entries.push(local_entry(LocalTool::RestoreWorkspaceProject,"restore_workspace_project",
            "Restore a project archive into a new saved project; closes the current project session.",
            &[("project_id","string",true),("workspace_path","string",true),("project_name","string",true),("parent_dir","string",false)]));
    }
    if download && has(&["/export_program"]) {
        entries.push(local_entry(
            LocalTool::ExportProgramToWorkspace,
            "export_program_to_workspace",
            "Export a packed program to the workspace.",
            &[
                ("project_id", "string", true),
                ("program_name", "string", true),
                ("workspace_path", "string", true),
                ("overwrite", "boolean", false),
            ],
        ));
    }
    if download && has(&["/archive_project"]) {
        entries.push(local_entry(
            LocalTool::ArchiveProjectToWorkspace,
            "archive_project_to_workspace",
            "Archive the selected project to the workspace.",
            &[
                ("project_id", "string", true),
                ("workspace_path", "string", true),
                ("overwrite", "boolean", false),
            ],
        ));
    }
    entries
}

impl Catalog {
    pub fn from_schema(schema: NativeSchema) -> Result<Self, EngineError> {
        Self::with_transfers(schema, false)
    }

    pub fn with_transfers(schema: NativeSchema, enabled: bool) -> Result<Self, EngineError> {
        Self::with_runtime(schema, enabled, false, false)
    }

    pub fn with_runtime(
        schema: NativeSchema,
        enabled: bool,
        storage: bool,
        management: bool,
    ) -> Result<Self, EngineError> {
        Self::with_supervisor(schema, enabled, storage, management, false)
    }

    pub fn with_supervisor(
        schema: NativeSchema,
        enabled: bool,
        storage: bool,
        management: bool,
        supervisor: bool,
    ) -> Result<Self, EngineError> {
        if schema.tools.len() > 1024 {
            return Err(EngineError::InvalidResponse);
        }
        let mut contract = if enabled {
            transfer_contract(&schema)
        } else {
            BTreeMap::new()
        };
        if storage {
            for (path, params) in [
                (
                    "/create_project",
                    &[("name", "string"), ("parentDir", "string")][..],
                ),
                ("/delete_project", &[("projectPath", "string")][..]),
            ] {
                let found: Vec<_> = schema
                    .tools
                    .iter()
                    .filter(|tool| tool.path == path)
                    .collect();
                let [tool] = found.as_slice() else {
                    return Err(EngineError::InvalidResponse);
                };
                if tool.method != "POST"
                    || tool.params.len() != params.len()
                    || !params.iter().all(|(name, kind)| {
                        tool.params
                            .iter()
                            .any(|p| p.name == *name && p.kind == *kind && p.source == "body")
                    })
                {
                    return Err(EngineError::InvalidResponse);
                }
                contract.insert(path.to_owned(), (*tool).clone());
            }
        }
        let mut entries = BTreeMap::new();
        for entry in transfer_entries(&contract) {
            entries.insert(entry.tool.name.to_string(), entry);
        }
        let local = [
            local_entry(
                LocalTool::ListProjects,
                "list_projects",
                "List saved analysis projects.",
                &[("query", "string", false), ("search_dir", "string", false)],
            ),
            local_entry(
                LocalTool::OpenProject,
                "open_project",
                "Attach a project to an available worker.",
                &[("project_id", "string", true)],
            ),
            local_entry(
                LocalTool::CloseProject,
                "close_project",
                "Close the selected project session.",
                &[("project_id", "string", true)],
            ),
            local_entry(
                LocalTool::SessionInfo,
                "project_session_info",
                "Inspect the selected project session.",
                &[("project_id", "string", true)],
            ),
            local_entry(
                LocalTool::SearchTools,
                "search_tools",
                "Search implemented public tool names and descriptions.",
                &[("query", "string", true), ("limit", "integer", false)],
            ),
            local_entry(
                LocalTool::CheckTools,
                "check_tools",
                "Check public tool availability.",
                &[("tools", "string", true)],
            ),
        ];
        for entry in local {
            entries.insert(entry.tool.name.to_string(), entry);
        }
        if management {
            for entry in [
                local_entry(
                    LocalTool::ListToolGroups,
                    "list_tool_groups",
                    "List the native tool groups currently available.",
                    &[],
                ),
                local_entry(
                    LocalTool::LoadToolGroup,
                    "load_tool_group",
                    "Inspect an already loaded native tool group; this catalog is eager.",
                    &[("group", "string", true)],
                ),
                local_entry(
                    LocalTool::ReleaseSession,
                    "release_project_session",
                    "Release a saved project session by closing its native handle.",
                    &[
                        ("project_id", "string", true),
                        ("close_project", "boolean", false),
                    ],
                ),
                local_entry(
                    LocalTool::SetWorkerEnabled,
                    "set_worker_enabled",
                    "Enable or disable routing to an idle worker; optionally close its saved session.",
                    &[
                        ("worker_index", "integer", true),
                        ("enabled", "boolean", true),
                        ("close_project", "boolean", false),
                    ],
                ),
                local_entry(
                    LocalTool::ClearWorkerQueue,
                    "clear_worker_queue",
                    "Report queued cancellation. This runtime rejects concurrent requests rather than maintaining an unbounded queue.",
                    &[("worker_index", "integer", true)],
                ),
            ] {
                entries.insert(entry.tool.name.to_string(), entry);
            }
        }
        if storage {
            for entry in [
                local_entry(
                    LocalTool::CreateProject,
                    "create_project",
                    "Create a new native project; refuses existing markers or project storage.",
                    &[("name", "string", true), ("parent_dir", "string", false)],
                ),
                local_entry(
                    LocalTool::DeleteProject,
                    "delete_project",
                    "Permanently delete the selected saved native project; requires an idle worker and verified project storage.",
                    &[("project_id", "string", true)],
                ),
            ] {
                entries.insert(entry.tool.name.to_string(), entry);
            }
        }
        if supervisor {
            for entry in [
                local_entry(
                    LocalTool::RecoverWorker,
                    "recover_worker",
                    "Explicitly restart one inactive or quarantined native worker and verify its new process generation.",
                    &[
                        ("worker_index", "integer", true),
                        ("timeout_seconds", "number", false),
                    ],
                ),
                local_entry(
                    LocalTool::StopWorker,
                    "hard_stop_worker",
                    "Explicitly stop one non-busy worker through its native supervisor.",
                    &[
                        ("worker_index", "integer", true),
                        ("timeout_seconds", "number", false),
                    ],
                ),
                local_entry(
                    LocalTool::StartWorker,
                    "start_worker",
                    "Start a stopped native worker and verify its idle session.",
                    &[
                        ("worker_index", "integer", true),
                        ("timeout_seconds", "number", false),
                    ],
                ),
                local_entry(
                    LocalTool::HeapSettings,
                    "worker_heap_settings",
                    "Read a worker's persisted JVM heap override.",
                    &[("worker_index", "integer", true)],
                ),
                local_entry(
                    LocalTool::SetHeap,
                    "set_worker_max_heap_mb",
                    "Persist the JVM heap ceiling and verify the restarted worker.",
                    &[
                        ("worker_index", "integer", true),
                        ("max_heap_mb", "integer", true),
                    ],
                ),
            ] {
                entries.insert(entry.tool.name.to_string(), entry);
            }
        }
        for native in schema.tools {
            if !project_scoped(&native) {
                continue;
            }
            if !matches!(native.method.as_str(), "GET" | "POST")
                || native.path.len() > 128
                || !native_name(&native)
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                return Err(EngineError::InvalidResponse);
            }
            let public = native_name(&native).to_owned();
            if entries.contains_key(&public) {
                return Err(EngineError::InvalidResponse);
            }
            let description = if native.description.trim().is_empty() {
                format!(
                    "Run the {} operation on the selected project.",
                    public.replace('_', " ")
                )
            } else {
                native.description.clone()
            };
            entries.insert(public.clone(), native_entry(native, &public, &description)?);
        }
        if !entries
            .values()
            .any(|entry| matches!(entry.target, Target::Native(_)))
        {
            return Err(EngineError::InvalidResponse);
        }
        Ok(Self(Arc::new(entries), Arc::new(contract)))
    }

    pub fn with_jobs(
        mut self,
        schema: &NativeSchema,
        enabled: bool,
        scripts: bool,
    ) -> Result<Self, EngineError> {
        if !enabled {
            return Ok(self);
        }
        let mut routes = vec![
            (
                "/decompile_function",
                "GET",
                &[
                    ("address", "string", "query"),
                    ("functions", "string", "query"),
                    ("program", "string", "query"),
                    ("timeout", "integer", "query"),
                ][..],
            ),
            ("/list_open_programs", "GET", &[][..]),
        ];
        if scripts {
            routes.push((
                "/run_script_inline",
                "POST",
                &[
                    ("code", "string", "body"),
                    ("args", "string", "body"),
                    ("program", "string", "query"),
                ][..],
            ));
        }
        if crate::project_analysis::uefi_typing_available(schema) {
            routes.push((
                "/apply_firmware_uefi_types",
                "POST",
                &[
                    ("program", "string", "query"),
                    ("verify_only", "boolean", "body"),
                ][..],
            ));
        }
        if crate::project_analysis::guid_discovery_available(schema) {
            routes.push((
                "/discover_firmware_guids",
                "POST",
                &[
                    ("program", "string", "query"),
                    ("verify_only", "boolean", "body"),
                ][..],
            ));
        }
        if crate::project_analysis::table_propagation_available(schema) {
            routes.push((
                "/propagate_firmware_table_types",
                "POST",
                &[
                    ("program", "string", "query"),
                    ("verify_only", "boolean", "body"),
                ][..],
            ));
        }
        let contract = Arc::make_mut(&mut self.1);
        for (path, method, params) in routes {
            let found: Vec<_> = schema
                .tools
                .iter()
                .filter(|tool| tool.path == path)
                .collect();
            let [tool] = found.as_slice() else {
                return Err(EngineError::InvalidResponse);
            };
            if tool.method != method
                || tool.params.len() != params.len()
                || !params.iter().all(|(name, kind, source)| {
                    tool.params
                        .iter()
                        .any(|p| p.name == *name && p.kind == *kind && p.source == *source)
                })
            {
                return Err(EngineError::InvalidResponse);
            }
            contract.insert(path.to_owned(), (*tool).clone());
        }
        let entries = Arc::make_mut(&mut self.0);
        let mut additions = vec![
            local_entry(
                LocalTool::StartBehaviorJob,
                "start_behavior_job",
                "Submit one tracked high-level behavior batch. Use a caller-generated UUID job_id; identical retries return the existing job.",
                &[
                    ("job_id", "string", true),
                    ("project_id", "string", true),
                    ("program", "string", true),
                    ("actions", "string", true),
                    ("timeout_seconds", "integer", false),
                ],
            ),
            local_entry(
                LocalTool::JobStatus,
                "job_status",
                "Read persisted managed job status without replay.",
                &[("job_id", "string", true)],
            ),
            local_entry(
                LocalTool::JobRead,
                "job_read",
                "Read retained output from a byte cursor. One-shot jobs return native JSON after execution; project analysis jobs append NDJSON checkpoints.",
                &[
                    ("job_id", "string", true),
                    ("cursor", "integer", false),
                    ("max_bytes", "integer", false),
                ],
            ),
            local_entry(
                LocalTool::JobCancel,
                "job_cancel",
                "Request cancellation. One-shot jobs may stop waiting after dispatch; project analysis jobs stop cooperatively at safe boundaries. An uncertain native outcome requires explicit worker recovery.",
                &[("job_id", "string", true)],
            ),
        ];
        if crate::project_analysis::available(schema) {
            let mut fields = vec![
                ("job_id", "string", true),
                ("project_id", "string", true),
                ("folder", "string", false),
                ("max_programs", "integer", false),
                ("timeout_seconds", "integer", false),
                ("export_c", "boolean", false),
                ("resume_from", "string", false),
                ("reanalyze", "boolean", false),
                ("program_paths", "array", false),
            ];
            if entries.contains_key("import_workspace_firmware_section") {
                fields.push(("firmware_workspace_path", "string", false));
                fields.push(("firmware_sha256", "string", false));
                if contract.contains_key("/match_firmware_existing")
                    && contract.contains_key("/bind_firmware_existing_section")
                {
                    fields.push(("firmware_existing_folder", "string", false));
                    if contract
                        .get("/bind_firmware_existing_section")
                        .is_some_and(compact_pe_repair_parameter)
                    {
                        fields.push(("repair_compact_pe_mappings", "boolean", false));
                    }
                }
            }
            if crate::project_analysis::uefi_typing_available(schema) {
                fields.push(("apply_uefi_types", "boolean", false));
                if crate::project_analysis::table_propagation_available(schema) {
                    fields.push(("propagate_uefi_tables", "boolean", false));
                }
                if crate::project_analysis::guid_discovery_available(schema) {
                    fields.push(("discover_uefi_guids", "boolean", false));
                }
            }
            if crate::project_relations::available(schema) {
                fields.push(("dependency_job_id", "string", false));
                fields.push(("dependency_roots", "array", false));
                fields.push(("include_conditional_dependencies", "boolean", false));
                fields.push(("link_guid_candidates", "boolean", false));
                if crate::project_relations::services_available(schema) {
                    fields.push(("link_service_evidence", "boolean", false));
                }
            }
            if crate::project_analysis::recovery_available(schema) {
                fields.push(("recover_direct_calls", "boolean", false));
            }
            if crate::project_analysis::evidenced_recovery_available(schema) {
                fields.push(("recover_functions", "boolean", false));
            }
            additions.push(local_entry(
                LocalTool::StartProjectAnalysisJob,
                "start_project_analysis_job",
                "Submit a tracked native analysis sweep of saved programs in a project folder. Requires an open project with no open program handles. Analyzes programs whose native analyzed flag is false, saves and reopens for verification; Optional export_c writes native C artifacts to the Server workspace; resume_from reuses confirmed matching exports from a prior job. Optional apply_uefi_types applies and verifies phase-specific entry signatures from native firmware provenance, without replacing protected signatures; unresolved modules are reported. Optional propagate_uefi_tables uses bounded native SSA from verified entry types. Optional discover_uefi_guids requires apply_uefi_types and identifies referenced known GUID bytes without replacing existing data or inferring calls. Optional recover_direct_calls uses decoded direct calls; recover_functions additionally uses typed pointers, native computed-call references and registered entries when supported. Optional link_guid_candidates persists matching defined EFI_GUID evidence and explicit native import bindings before export, never inferred calls. Optional link_service_evidence also persists verified typed static producer-consumer dependencies; no runtime or ABI proof. program_paths selects exact paths; alternatively dependency_job_id and dependency_roots select a verified historical native dependency closure in the SAME call (imports by default; include_conditional_dependencies adds typed conditional service edges). The exact resolved paths and source digest are journaled for retries/resume; stale graphs are not claimed current. reanalyze explicitly reruns native analysis. When advertised, firmware_workspace_path and firmware_sha256 together stage and import verified native executable sections before the scoped sweep; optional firmware_existing_folder instead binds an exact existing folder without new imports, after a complete original-byte preflight. Optional repair_compact_pe_mappings explicitly requests native recovery of eligible missing compact PE32 mappings in existing programs; no replacement imports. No complete corpus claim. This is not complete firmware recovery. Identical UUID retries return the existing job. Cancellation is cooperative between programs.",
                &fields,
            ));
        }
        if crate::project_analysis::available(schema) && crate::project_relations::available(schema)
        {
            additions.push(local_entry(LocalTool::FirmwareDependencyClosure,
                "get_firmware_dependency_closure",
                "Read directed dependency closure from a confirmed successful native relation job. Traverse explicit native imports and, when requested by the job, conditional typed producer-consumer dependencies. Excludes GUID-only and dispatch candidates. Historical scope only; no runtime or current-state claim.",
                &[("project_id","string",true),("job_id","string",true),("roots","array",true)]));
        }
        if entries.contains_key("import_workspace_file")
            || entries.contains_key("export_program_to_workspace")
        {
            additions.push(local_entry(LocalTool::VerifyProjectAnalysisJob,
                "verify_project_analysis_job",
                "Read-only verification of a confirmed terminal C-export project job: validate journal, exact scope, every published C artifact and function inventory, and distinguish incomplete stages. Historical evidence, not current native state or complete firmware semantics.",
                &[("project_id", "string", true), ("job_id", "string", true)]));
        }
        additions.push(local_entry(
            LocalTool::JobList,
            "job_list",
            "List durable job records for the selected project.",
            &[
                ("project_id", "string", true),
                ("offset", "integer", false),
                ("limit", "integer", false),
            ],
        ));
        additions.push(local_entry(LocalTool::JobDiscardOutput,"job_discard_output","Explicitly discard retained output from a confirmed terminal job, preserving its UUID and digest. Supply the original output_sha256 from job_status.",
            &[("job_id","string",true),("output_sha256","string",true)]));
        if scripts {
            additions.push(local_entry(LocalTool::StartScriptJob,"start_script_job",
                "Run explicitly authorized inline Java analysis code as a durable managed job. timeout_seconds is an outer request deadline, not a native interrupt. No dry-run guarantee.",
                &[("job_id","string",true),("project_id","string",true),("program","string",true),("code","string",true),("args","string",false),("timeout_seconds","integer",false)]));
        }
        for entry in additions {
            if entries.insert(entry.tool.name.to_string(), entry).is_some() {
                return Err(EngineError::InvalidResponse);
            }
        }
        Ok(self)
    }

    pub fn with_stored_scripts(mut self, enabled: bool) -> Result<Self, EngineError> {
        if enabled {
            let entries = Arc::make_mut(&mut self.0);
            for entry in [
                local_entry(
                    LocalTool::ListScripts,
                    "list_scripts",
                    "List reviewed Java source candidates in the project's Server workspace script directory.",
                    &[("project_id", "string", true), ("filter", "string", false)],
                ),
                local_entry(
                    LocalTool::ReadScript,
                    "read_analysis_script",
                    "Read a project-scoped Java source snapshot and its SHA-256 for review.",
                    &[
                        ("project_id", "string", true),
                        ("script_name", "string", true),
                    ],
                ),
                local_entry(
                    LocalTool::InstallScript,
                    "install_analysis_script",
                    "Copy an exact reviewed Java source from analysis-script-imports/<project_id>/ into the same project's script directory. SHA-256 checked, no overwrite or execution.",
                    &[
                        ("project_id", "string", true),
                        ("script_name", "string", true),
                        ("source_sha256", "string", true),
                    ],
                ),
                local_entry(
                    LocalTool::StartStoredScriptJob,
                    "start_stored_script_job",
                    "Execute the reviewed source snapshot via a managed job. Requires an exact source_sha256; no native path lookup or dry-run guarantee.",
                    &[
                        ("job_id", "string", true),
                        ("project_id", "string", true),
                        ("program", "string", true),
                        ("script_name", "string", true),
                        ("source_sha256", "string", true),
                        ("args", "string", false),
                        ("timeout_seconds", "integer", false),
                    ],
                ),
            ] {
                if entries.insert(entry.tool.name.to_string(), entry).is_some() {
                    return Err(EngineError::InvalidResponse);
                }
            }
        }
        Ok(self)
    }

    pub fn with_session_settings(mut self, enabled: bool) -> Self {
        if enabled {
            let entries = Arc::make_mut(&mut self.0);
            for entry in [
                local_entry(
                    LocalTool::SessionSettings,
                    "project_session_settings",
                    "Read persistent project idle-release settings.",
                    &[],
                ),
                local_entry(
                    LocalTool::SetIdleTimeout,
                    "set_project_idle_timeout",
                    "Persist the idle release timeout in seconds (0 disables).",
                    &[("idle_timeout_seconds", "number", true)],
                ),
            ] {
                entries.insert(entry.tool.name.to_string(), entry);
            }
        }
        self
    }

    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.0.get(name)
    }

    /// Matching public schemas alone do not prove identical query/body routing.
    pub fn same_contract(&self, other: &Self) -> bool {
        self.1 == other.1
            && self.0.len() == other.0.len()
            && self.0.iter().all(|(name, entry)| {
                other.0.get(name).is_some_and(|candidate| {
                    entry.target == candidate.target && entry.group == candidate.group
                })
            })
    }

    pub fn groups(&self) -> Value {
        let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for entry in self.0.values() {
            if matches!(entry.target, Target::Native(_)) {
                groups
                    .entry(&entry.group)
                    .or_default()
                    .push(entry.tool.name.as_ref());
            }
        }
        let total: usize = groups.values().map(Vec::len).sum();
        json!({"total_tools":total,"groups":groups.into_iter().map(|(group,tools)|
            json!({"group":group,"loaded":true,"default":true,"tool_count":tools.len(),"tools":tools})).collect::<Vec<_>>()})
    }

    pub fn load_group(&self, name: &str) -> Result<Value, EngineError> {
        let groups = self.groups();
        let all = groups["groups"].as_array().expect("internal groups");
        if name == "all" {
            return Ok(
                json!({"loaded":"all","new_tools":0,"new_tool_names":[],"total_loaded":groups["total_tools"]}),
            );
        }
        let group = all
            .iter()
            .find(|group| group["group"].as_str() == Some(name))
            .ok_or(EngineError::Invalid("unknown native tool group"))?;
        Ok(
            json!({"message":"Group is already loaded","tools":group["tools"],
            "loaded_groups":all.iter().filter_map(|g|g["group"].as_str()).collect::<Vec<_>>() }),
        )
    }

    pub fn tools(&self) -> Vec<Tool> {
        self.0.values().map(|entry| entry.tool.clone()).collect()
    }

    pub fn search(&self, query: &str, limit: usize) -> Value {
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        let matches: Vec<_> = self.0.values().filter(|entry| {
            let text = format!("{} {}",entry.tool.name,entry.tool.description.as_deref().unwrap_or_default()).to_lowercase();
            words.iter().all(|word| text.contains(word))
        }).map(|entry| json!({"name":entry.tool.name,"status":"callable","description":entry.tool.description})).collect();
        let count = matches.len();
        let returned: Vec<_> = matches.into_iter().take(limit.clamp(1, 100)).collect();
        json!({"query":query,"match_count":count,"returned":returned.len(),"matches":returned})
    }

    pub fn check(&self, tools: &str) -> Value {
        let names: Vec<_> = tools
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        let count = names
            .iter()
            .filter(|name| self.0.contains_key(**name))
            .count();
        let results: Arguments = names
            .iter()
            .map(|name| {
                (
                    (*name).into(),
                    json!({"status":if self.0.contains_key(*name) {"callable"} else {"not_found"}}),
                )
            })
            .collect();
        json!({"results":results,"summary":format!("{count}/{} callable",names.len())})
    }
}

#[cfg(test)]
mod compact_mapping_contract_tests {
    use super::*;

    #[test]
    fn binding_remains_compatible_but_repair_requires_exact_optional_descriptor() {
        let params: Vec<_> = [
            "file_path",
            "sha256",
            "section_path",
            "section_sha256",
            "program_path",
            "domain_file_id",
        ]
        .iter()
        .map(|name| json!({"name":name,"type":"string","source":"body","required":true}))
        .collect();
        let tool: NativeTool = serde_json::from_value(
            json!({"path":"/bind_firmware_existing_section","method":"POST","params":params}),
        )
        .unwrap();
        let schema = NativeSchema {
            tools: vec![tool.clone()],
        };
        let old = transfer_contract(&schema);
        assert!(old.contains_key(&tool.path));
        assert!(!compact_pe_repair_parameter(&old[&tool.path]));
        let mut new = tool;
        new.params.push(serde_json::from_value(json!({"name":"repair_compact_pe_mappings","type":"boolean","source":"body","required":false,"default":"false"})).unwrap());
        let exact = transfer_contract(&NativeSchema {
            tools: vec![new.clone()],
        });
        assert!(compact_pe_repair_parameter(&exact[&new.path]));
        new.params.last_mut().unwrap().required = true;
        assert!(transfer_contract(&NativeSchema { tools: vec![new] }).is_empty());
    }
}
