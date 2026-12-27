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
    RenameProject,
    SetWorkerEnabled,
    ClearWorkerQueue,
    SessionSettings,
    SetIdleTimeout,
    StartScriptJob,
    StartBehaviorJob,
    StartProjectAnalysisJob,
    StartCrossProjectCopyJob,
    JobStatus,
    VerifyProjectAnalysisJob,
    FirmwareDependencyClosure,
    JobRead,
    JobCancel,
    JobList,
    JobCapacitySettings,
    SetJobCapacity,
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
        Catalog::with_supervisor(schema.clone(), self)?
            .with_session_settings(self.session_settings)
            .with_jobs(&schema, self)?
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

const NATIVE_ROUTING_EXCLUSIONS: &[&str] = &[
    "/batch_firmware_relations",
    "/run_firmware_relations",
    "/verify_firmware_evidence",
    "/run_ghidra_script",
    "/run_script_inline",
    "/match_firmware_existing",
    "/bind_firmware_existing_section",
    "/apply_firmware_uefi_types",
    "/discover_firmware_guids",
    "/propagate_firmware_table_types",
    "/archive_ingest_function",
    "/archive_ingest_program",
];

const NATIVE_PROJECT_ROUTES: &[&str] = &[
    "/list_open_programs",
    "/list_project_files",
    "/open_program",
    "/load_program_from_project",
    "/close_program",
    "/get_project_info",
    "/get_storage_info",
    "/save_all_programs",
    "/create_folder",
    "/delete_file",
    "/move_file",
    "/move_folder",
    "/merge_program_documentation",
    "/check_connection",
    "/health",
    "/get_version",
    "/convert_number",
    "/mcp/schema",
];

const NATIVE_PROJECT_CATEGORIES: &[&str] = &[
    "analysis",
    "comment",
    "datatype",
    "documentation",
    "function",
    "listing",
    "program",
    "symbol",
    "xref",
    "emulation",
    "malware",
];

fn project_scoped(native: &NativeTool) -> bool {
    let path = native.path.as_str();
    if NATIVE_ROUTING_EXCLUSIONS.contains(&path) {
        return false;
    }
    if NATIVE_PROJECT_ROUTES.contains(&path) {
        return true;
    }
    NATIVE_PROJECT_CATEGORIES.contains(&native.category.as_str())
        && native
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

fn boolean_default(text: &str) -> Option<Value> {
    match text.to_ascii_lowercase().as_str() {
        "true" => Some(Value::Bool(true)),
        "false" => Some(Value::Bool(false)),
        _ => None,
    }
}

fn typed_default(param: &NativeParam) -> Option<Value> {
    let value = param.default.clone()?;
    let Some(text) = value.as_str() else {
        return Some(value);
    };
    match param.kind.as_str() {
        "integer" => text.parse::<i64>().ok().map(Value::from),
        "number" => text.parse::<f64>().ok().map(Value::from),
        "boolean" => boolean_default(text),
        "array" => serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_array),
        "object" => serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object),
        _ => Some(value),
    }
}

fn make_schema(properties: Arguments, required: Vec<String>) -> Arguments {
    Arguments::from_iter([
        ("type".into(), json!("object")),
        ("properties".into(), Value::Object(properties)),
        ("required".into(), json!(required)),
        ("additionalProperties".into(), Value::Bool(false)),
    ])
}

fn supported_native_parameter(native: &NativeTool, param: &NativeParam) -> bool {
    !param.name.is_empty()
        && param.name.len() <= 128
        && param
            .name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        && (param.source == "query" || (native.method == "POST" && param.source == "body"))
}

fn native_default_property(param: &NativeParam, property: &mut Value) {
    if !program_selector(&param.name)
        && let Some(default) = typed_default(param)
    {
        property["default"] = default;
    }
}

fn native_property(
    native: &NativeTool,
    param: &NativeParam,
) -> Result<(String, Value, bool), EngineError> {
    if !supported_native_parameter(native, param) {
        return Err(EngineError::InvalidResponse);
    }
    let mut property = parameter_schema(param)?;
    if !param.description.trim().is_empty() {
        property["description"] = json!(param.description);
    }
    native_default_property(param, &mut property);
    Ok((
        param.name.clone(),
        property,
        param.required || program_selector(&param.name),
    ))
}

fn native_fields(native: &NativeTool) -> Result<(Arguments, Vec<String>), EngineError> {
    let mut properties = Arguments::from_iter([(
        "project_id".into(),
        json!({"type":"string","description":"Stable project identifier from list_projects"}),
    )]);
    let mut required = vec!["project_id".into()];
    for param in &native.params {
        let (name, property, mandatory) = native_property(native, param)?;
        if properties.insert(name.clone(), property).is_some() {
            return Err(EngineError::InvalidResponse);
        }
        if mandatory {
            required.push(name);
        }
    }
    Ok((properties, required))
}

fn native_dry_run(native: &NativeTool, properties: &mut Arguments) {
    if supports_synthetic_dry_run(native) && !properties.contains_key("dry_run") {
        properties.insert(
            "dry_run".into(),
            json!({
                "type":"boolean","default":false,
                "description":"Request a native dry run without persisting program changes."
            }),
        );
    }
}

fn native_entry(native: NativeTool, public: &str, description: &str) -> Result<Entry, EngineError> {
    let (mut properties, required) = native_fields(&native)?;
    native_dry_run(&native, &mut properties);
    let mut tool = Tool::new(
        public.to_owned(),
        description.to_owned(),
        make_schema(properties, required),
    );
    let mut meta = MetaObject::new();
    meta.0
        .insert("briareus".into(), json!({"native_group":native.category}));
    tool.meta = Some(meta);
    Ok(Entry {
        tool,
        group: native.category.clone(),
        target: Target::Native(native),
    })
}

fn local_field(name: &str, kind: &str) -> (String, Value) {
    (
        name.into(),
        if kind == "array" {
            json!({"type":"array","items":{"type":"string"}})
        } else {
            json!({"type":kind})
        },
    )
}

fn local_schema(fields: &[(&str, &str, bool)]) -> Arguments {
    let properties = fields
        .iter()
        .map(|(name, kind, _)| local_field(name, kind))
        .collect();
    let required = fields
        .iter()
        .filter(|(_, _, required)| *required)
        .map(|(name, _, _)| (*name).into())
        .collect();
    make_schema(properties, required)
}

fn local_entry(
    kind: LocalTool,
    name: &str,
    description: &str,
    fields: &[(&str, &str, bool)],
) -> Entry {
    Entry {
        tool: Tool::new(
            name.to_owned(),
            description.to_owned(),
            local_schema(fields),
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
const TRANSFER_ENDPOINTS: &[(&str, &[(&str, &str)])] = &[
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

fn transfer_params_match(tool: &NativeTool, params: &[(&str, &str)]) -> bool {
    tool.params.len() == params.len() + usize::from(compact_pe_repair_parameter(tool))
        && params.iter().all(|(name, kind)| {
            tool.params
                .iter()
                .any(|param| param.name == *name && param.kind == *kind && param.source == "body")
        })
}

fn matched_transfer_tool(
    schema: &NativeSchema,
    path: &str,
    params: &[(&str, &str)],
) -> Option<NativeTool> {
    let found = schema
        .tools
        .iter()
        .filter(|tool| tool.path == path)
        .collect::<Vec<_>>();
    let [tool] = found.as_slice() else {
        return None;
    };
    (tool.method == "POST" && transfer_params_match(tool, params)).then(|| (*tool).clone())
}

fn matched_storage_tool(schema: &NativeSchema) -> Option<NativeTool> {
    let found = schema
        .tools
        .iter()
        .filter(|tool| tool.path == "/get_storage_info")
        .collect::<Vec<_>>();
    let [tool] = found.as_slice() else {
        return None;
    };
    (tool.method == "GET" && tool.params.is_empty()).then(|| (*tool).clone())
}

fn transfer_contract(schema: &NativeSchema) -> BTreeMap<String, NativeTool> {
    let mut result = BTreeMap::new();
    for &(path, params) in TRANSFER_ENDPOINTS {
        if let Some(tool) = matched_transfer_tool(schema, path, params) {
            result.insert(path.to_owned(), tool);
        }
    }
    if let Some(tool) = matched_storage_tool(schema) {
        result.insert(tool.path.clone(), tool);
    }
    result
}

const TRANSFER_ENTRY_SPECS: &[(&[&str], ToolSpec)] = &[
    (
        &[
            "/artifact_stage_begin",
            "/artifact_stage_write",
            "/artifact_stage_finish",
            "/artifact_stage_cancel",
            "/inventory_firmware_container",
        ],
        (
            LocalTool::InventoryWorkspaceFirmware,
            "inventory_workspace_firmware",
            "Enumerate native FV executable-section provenance and DEPEX in a staged workspace artifact. Read only; corpus completeness is not established.",
            &[
                ("project_id", "string", true),
                ("workspace_path", "string", true),
            ],
        ),
    ),
    (
        &[
            "/artifact_stage_begin",
            "/artifact_stage_write",
            "/artifact_stage_finish",
            "/artifact_stage_cancel",
            "/inventory_firmware_container",
            "/import_firmware_section",
        ],
        (
            LocalTool::ImportWorkspaceFirmwareSection,
            "import_workspace_firmware_section",
            "Import one exact section from a verified workspace firmware inventory using the native loader. No overwrite or raw fallback.",
            &[
                ("project_id", "string", true),
                ("workspace_path", "string", true),
                ("container_sha256", "string", true),
                ("section_path", "string", true),
                ("section_sha256", "string", true),
            ],
        ),
    ),
    (
        &[
            "/artifact_stage_begin",
            "/artifact_stage_write",
            "/artifact_stage_finish",
            "/artifact_stage_cancel",
            "/import_file",
        ],
        (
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
        ),
    ),
    (
        &[
            "/artifact_stage_begin",
            "/artifact_stage_write",
            "/artifact_stage_finish",
            "/artifact_stage_cancel",
            "/import_program",
        ],
        (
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
        ),
    ),
    (
        &[
            "/artifact_stage_begin",
            "/artifact_stage_write",
            "/artifact_stage_finish",
            "/artifact_stage_cancel",
            "/restore_project",
        ],
        (
            LocalTool::RestoreWorkspaceProject,
            "restore_workspace_project",
            "Restore a project archive into a new saved project; closes the current project session.",
            &[
                ("project_id", "string", true),
                ("workspace_path", "string", true),
                ("project_name", "string", true),
                ("parent_dir", "string", false),
            ],
        ),
    ),
    (
        &[
            "/get_storage_info",
            "/artifact_file_read",
            "/artifact_file_delete",
            "/export_program",
        ],
        (
            LocalTool::ExportProgramToWorkspace,
            "export_program_to_workspace",
            "Export a packed program to the workspace.",
            &[
                ("project_id", "string", true),
                ("program_name", "string", true),
                ("workspace_path", "string", true),
                ("overwrite", "boolean", false),
            ],
        ),
    ),
    (
        &[
            "/get_storage_info",
            "/artifact_file_read",
            "/artifact_file_delete",
            "/archive_project",
        ],
        (
            LocalTool::ArchiveProjectToWorkspace,
            "archive_project_to_workspace",
            "Archive the selected project to the workspace.",
            &[
                ("project_id", "string", true),
                ("workspace_path", "string", true),
                ("overwrite", "boolean", false),
            ],
        ),
    ),
];

fn transfer_entries(contract: &BTreeMap<String, NativeTool>) -> Vec<Entry> {
    TRANSFER_ENTRY_SPECS
        .iter()
        .filter(|(required, _)| required.iter().all(|route| contract.contains_key(*route)))
        .map(|(_, (kind, name, description, fields))| local_entry(*kind, name, description, fields))
        .collect()
}

type ToolSpec = (
    LocalTool,
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str, bool)],
);
fn catalog_specs(specs: &[ToolSpec]) -> impl Iterator<Item = Entry> + '_ {
    specs
        .iter()
        .map(|(kind, name, description, fields)| local_entry(*kind, name, description, fields))
}

const BASE_SPECS: &[ToolSpec] = &[
    (
        LocalTool::ListProjects,
        "list_projects",
        "List saved analysis projects.",
        &[("query", "string", false), ("search_dir", "string", false)],
    ),
    (
        LocalTool::OpenProject,
        "open_project",
        "Attach a project to an available worker.",
        &[("project_id", "string", true)],
    ),
    (
        LocalTool::CloseProject,
        "close_project",
        "Close the selected project session.",
        &[("project_id", "string", true)],
    ),
    (
        LocalTool::SessionInfo,
        "project_session_info",
        "Inspect the selected project session.",
        &[("project_id", "string", true)],
    ),
    (
        LocalTool::SearchTools,
        "search_tools",
        "Search implemented public tool names and descriptions.",
        &[("query", "string", true), ("limit", "integer", false)],
    ),
    (
        LocalTool::CheckTools,
        "check_tools",
        "Check public tool availability.",
        &[("tools", "string", true)],
    ),
];

const MANAGEMENT_SPECS: &[ToolSpec] = &[
    (
        LocalTool::ListToolGroups,
        "list_tool_groups",
        "List the native tool groups currently available.",
        &[],
    ),
    (
        LocalTool::LoadToolGroup,
        "load_tool_group",
        "Inspect an already loaded native tool group; this catalog is eager.",
        &[("group", "string", true)],
    ),
    (
        LocalTool::ReleaseSession,
        "release_project_session",
        "Release a saved project session by closing its native handle.",
        &[
            ("project_id", "string", true),
            ("close_project", "boolean", false),
        ],
    ),
    (
        LocalTool::SetWorkerEnabled,
        "set_worker_enabled",
        "Enable or disable routing to an idle worker; optionally close its saved session.",
        &[
            ("worker_index", "integer", true),
            ("enabled", "boolean", true),
            ("close_project", "boolean", false),
        ],
    ),
    (
        LocalTool::ClearWorkerQueue,
        "clear_worker_queue",
        "Cancel waiting calls and accepted managed jobs for this worker. Running operations are untouched.",
        &[("worker_index", "integer", true)],
    ),
];

const STORAGE_SPECS: &[ToolSpec] = &[
    (
        LocalTool::CreateProject,
        "create_project",
        "Create a new native project; refuses existing markers or project storage.",
        &[("name", "string", true), ("parent_dir", "string", false)],
    ),
    (
        LocalTool::DeleteProject,
        "delete_project",
        "Permanently delete the selected saved native project; requires an idle worker and verified project storage.",
        &[("project_id", "string", true)],
    ),
];

const SUPERVISOR_SPECS: &[ToolSpec] = &[
    (
        LocalTool::RecoverWorker,
        "recover_worker",
        "Explicitly restart one inactive or quarantined native worker and verify its new process generation.",
        &[
            ("worker_index", "integer", true),
            ("timeout_seconds", "number", false),
        ],
    ),
    (
        LocalTool::StopWorker,
        "hard_stop_worker",
        "Explicitly stop one non-busy worker through its native supervisor.",
        &[
            ("worker_index", "integer", true),
            ("timeout_seconds", "number", false),
        ],
    ),
    (
        LocalTool::StartWorker,
        "start_worker",
        "Start a stopped native worker and verify its idle session.",
        &[
            ("worker_index", "integer", true),
            ("timeout_seconds", "number", false),
        ],
    ),
    (
        LocalTool::HeapSettings,
        "worker_heap_settings",
        "Read a worker's persisted JVM heap override.",
        &[("worker_index", "integer", true)],
    ),
    (
        LocalTool::SetHeap,
        "set_worker_max_heap_mb",
        "Persist the JVM heap ceiling and verify the restarted worker.",
        &[
            ("worker_index", "integer", true),
            ("max_heap_mb", "integer", true),
        ],
    ),
];

const STORED_SCRIPT_SPECS: &[ToolSpec] = &[
    (
        LocalTool::ListScripts,
        "list_scripts",
        "List reviewed Java source candidates in the project's Server workspace script directory.",
        &[("project_id", "string", true), ("filter", "string", false)],
    ),
    (
        LocalTool::ReadScript,
        "read_analysis_script",
        "Read a project-scoped Java source snapshot and its SHA-256 for review.",
        &[
            ("project_id", "string", true),
            ("script_name", "string", true),
        ],
    ),
    (
        LocalTool::InstallScript,
        "install_analysis_script",
        "Copy an exact reviewed Java source from analysis-script-imports/<project_id>/ into the same project's script directory. SHA-256 checked, no overwrite or execution.",
        &[
            ("project_id", "string", true),
            ("script_name", "string", true),
            ("source_sha256", "string", true),
        ],
    ),
    (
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
];

const SESSION_SETTINGS_SPECS: &[ToolSpec] = &[
    (
        LocalTool::SessionSettings,
        "project_session_settings",
        "Read persistent project idle-release settings.",
        &[],
    ),
    (
        LocalTool::SetIdleTimeout,
        "set_project_idle_timeout",
        "Persist the idle release timeout in seconds (0 disables).",
        &[("idle_timeout_seconds", "number", true)],
    ),
];

const RENAME_SPEC: &[ToolSpec] = &[(
    LocalTool::RenameProject,
    "rename_project",
    "Rename a closed project in its existing folder. Use the returned project_id for subsequent calls. Existing destinations are refused.",
    &[("project_id", "string", true), ("new_name", "string", true)],
)];

const STORAGE_NATIVE_ROUTES: &[(&str, &[(&str, &str)])] = &[
    (
        "/create_project",
        &[("name", "string"), ("parentDir", "string")],
    ),
    ("/delete_project", &[("projectPath", "string")]),
    (
        "/rename_project",
        &[("projectPath", "string"), ("newName", "string")],
    ),
];

fn matches_storage_route(tool: &NativeTool, params: &[(&str, &str)]) -> bool {
    tool.method == "POST"
        && tool.params.len() == params.len()
        && params.iter().all(|(name, kind)| {
            tool.params
                .iter()
                .any(|param| param.name == *name && param.kind == *kind && param.source == "body")
        })
}

fn include_storage_contract(
    schema: &NativeSchema,
    contract: &mut BTreeMap<String, NativeTool>,
) -> Result<(), EngineError> {
    for &(path, params) in STORAGE_NATIVE_ROUTES {
        let found = schema
            .tools
            .iter()
            .filter(|tool| tool.path == path)
            .collect::<Vec<_>>();
        if path == "/rename_project" && found.is_empty() {
            continue;
        }
        let [tool] = found.as_slice() else {
            return Err(EngineError::InvalidResponse);
        };
        if !matches_storage_route(tool, params) {
            return Err(EngineError::InvalidResponse);
        }
        contract.insert(path.to_owned(), (*tool).clone());
    }
    Ok(())
}

fn add_catalog_specs(entries: &mut BTreeMap<String, Entry>, specs: &[ToolSpec]) {
    for entry in catalog_specs(specs) {
        entries.insert(entry.tool.name.to_string(), entry);
    }
}

fn local_catalog_entries(
    contract: &BTreeMap<String, NativeTool>,
    flags: CatalogRuntime,
) -> BTreeMap<String, Entry> {
    let mut entries = BTreeMap::new();
    for entry in transfer_entries(contract) {
        entries.insert(entry.tool.name.to_string(), entry);
    }
    add_catalog_specs(&mut entries, BASE_SPECS);
    if flags.management {
        add_catalog_specs(&mut entries, MANAGEMENT_SPECS);
    }
    if flags.storage {
        add_catalog_specs(&mut entries, STORAGE_SPECS);
        if contract.contains_key("/rename_project") {
            add_catalog_specs(&mut entries, RENAME_SPEC);
        }
    }
    if flags.supervisor {
        add_catalog_specs(&mut entries, SUPERVISOR_SPECS);
    }
    entries
}

fn supported_native_route(native: &NativeTool) -> bool {
    matches!(native.method.as_str(), "GET" | "POST")
        && native.path.len() <= 128
        && native_name(native)
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn native_description(native: &NativeTool, public: &str) -> String {
    if native.description.trim().is_empty() {
        format!(
            "Run the {} operation on the selected project.",
            public.replace('_', " ")
        )
    } else {
        native.description.clone()
    }
}

fn native_catalog_entry(native: NativeTool) -> Result<Option<Entry>, EngineError> {
    if !project_scoped(&native) {
        return Ok(None);
    }
    if !supported_native_route(&native) {
        return Err(EngineError::InvalidResponse);
    }
    let public = native_name(&native).to_owned();
    let description = native_description(&native, &public);
    Ok(Some(native_entry(native, &public, &description)?))
}

fn include_native_entries(
    entries: &mut BTreeMap<String, Entry>,
    tools: Vec<NativeTool>,
) -> Result<(), EngineError> {
    let mut found = false;
    for native in tools {
        let Some(entry) = native_catalog_entry(native)? else {
            continue;
        };
        let name = entry.tool.name.to_string();
        if entries.contains_key(&name) {
            return Err(EngineError::InvalidResponse);
        }
        entries.insert(name, entry);
        found = true;
    }
    if !found {
        return Err(EngineError::InvalidResponse);
    }
    Ok(())
}
type JobRoute = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str, &'static str)],
);
const CORE_JOB_ROUTES: &[JobRoute] = &[
    (
        "/decompile_function",
        "GET",
        &[
            ("address", "string", "query"),
            ("functions", "string", "query"),
            ("program", "string", "query"),
            ("timeout", "integer", "query"),
        ],
    ),
    ("/list_open_programs", "GET", &[]),
];

const JOB_BASE_SPECS: &[ToolSpec] = &[
    (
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
    (
        LocalTool::JobStatus,
        "job_status",
        "Read persisted managed job status without replay.",
        &[("job_id", "string", true)],
    ),
    (
        LocalTool::JobRead,
        "job_read",
        "Read retained output from a byte cursor. One-shot jobs return native JSON after execution; project analysis jobs append NDJSON checkpoints.",
        &[
            ("job_id", "string", true),
            ("cursor", "integer", false),
            ("max_bytes", "integer", false),
        ],
    ),
    (
        LocalTool::JobCancel,
        "job_cancel",
        "Request cancellation. One-shot jobs may stop waiting after dispatch; project analysis jobs stop cooperatively at safe boundaries. An uncertain native outcome requires explicit worker recovery.",
        &[("job_id", "string", true)],
    ),
];

const CROSS_PROJECT_COPY_SPEC: ToolSpec = (
    LocalTool::StartCrossProjectCopyJob,
    "start_cross_project_copy_job",
    "Durable source-to-destination GZF copy phase. The two exact project IDs and path are required, no overwrite. A requested move NEVER deletes the source: separate authorized verified deletion is required.",
    &[
        ("job_id", "string", true),
        ("source_project_id", "string", true),
        ("destination_project_id", "string", true),
        ("source_program_path", "string", true),
        ("target_folder", "string", true),
        ("target_name", "string", true),
        ("mode", "string", false),
    ],
);

fn cross_project_copy_entry() -> Entry {
    let mut entry = catalog_spec_entry(CROSS_PROJECT_COPY_SPEC);
    let mut schema = (*entry.tool.input_schema).clone();
    schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .and_then(|props| props.get_mut("mode"))
        .and_then(Value::as_object_mut)
        .expect("copy mode descriptor")
        .insert("enum".into(), json!(["copy", "move"]));
    entry.tool.input_schema = Arc::new(schema);
    entry
}

const SCRIPT_JOB_ROUTE: JobRoute = (
    "/run_script_inline",
    "POST",
    &[
        ("code", "string", "body"),
        ("args", "string", "body"),
        ("program", "string", "query"),
    ],
);
const UEFI_JOB_ROUTE: JobRoute = (
    "/apply_firmware_uefi_types",
    "POST",
    &[
        ("program", "string", "query"),
        ("verify_only", "boolean", "body"),
    ],
);
const GUID_JOB_ROUTE: JobRoute = (
    "/discover_firmware_guids",
    "POST",
    &[
        ("program", "string", "query"),
        ("verify_only", "boolean", "body"),
    ],
);
const TABLE_JOB_ROUTE: JobRoute = (
    "/propagate_firmware_table_types",
    "POST",
    &[
        ("program", "string", "query"),
        ("verify_only", "boolean", "body"),
    ],
);

fn needed_job_routes(schema: &NativeSchema, flags: CatalogRuntime) -> Vec<JobRoute> {
    let mut routes = CORE_JOB_ROUTES.to_vec();
    if flags.scripts {
        routes.push(SCRIPT_JOB_ROUTE);
    }
    if crate::project_analysis::uefi_typing_available(schema) {
        routes.push(UEFI_JOB_ROUTE);
    }
    if crate::project_analysis::guid_discovery_available(schema) {
        routes.push(GUID_JOB_ROUTE);
    }
    if crate::project_analysis::table_propagation_available(schema) {
        routes.push(TABLE_JOB_ROUTE);
    }
    routes
}

fn has_job_route_contract(tool: &NativeTool, required: JobRoute) -> bool {
    let (path, method, params) = required;
    let structured = path == "/decompile_function"
        && tool.params.iter().any(|p| {
            p.name == "structured" && p.kind == "boolean" && p.source == "query" && !p.required
        });
    tool.method == method
        && tool.params.len() == params.len() + usize::from(structured)
        && params.iter().all(|(name, kind, source)| {
            tool.params
                .iter()
                .any(|param| param.name == *name && param.kind == *kind && param.source == *source)
        })
}

fn checked_job_route(schema: &NativeSchema, required: JobRoute) -> Result<NativeTool, EngineError> {
    let (path, _, _) = required;
    let found = schema
        .tools
        .iter()
        .filter(|tool| tool.path == path)
        .collect::<Vec<_>>();
    let [tool] = found.as_slice() else {
        return Err(EngineError::InvalidResponse);
    };
    if !has_job_route_contract(tool, required) {
        return Err(EngineError::InvalidResponse);
    }
    Ok((*tool).clone())
}

fn include_job_routes(
    schema: &NativeSchema,
    flags: CatalogRuntime,
    contract: &mut BTreeMap<String, NativeTool>,
) -> Result<(), EngineError> {
    for route in needed_job_routes(schema, flags) {
        contract.insert(route.0.into(), checked_job_route(schema, route)?);
    }
    Ok(())
}

type FieldSpec = (&'static str, &'static str, bool);

const BASE_SWEEP_FIELDS: &[FieldSpec] = &[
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

fn compatible_existing_binding(contract: &BTreeMap<String, NativeTool>) -> bool {
    contract.contains_key("/match_firmware_existing")
        && contract.contains_key("/bind_firmware_existing_section")
}

fn append_firmware_fields(
    fields: &mut Vec<FieldSpec>,
    entries: &BTreeMap<String, Entry>,
    contract: &BTreeMap<String, NativeTool>,
) {
    if !entries.contains_key("import_workspace_firmware_section") {
        return;
    }
    fields.extend([
        ("firmware_workspace_path", "string", false),
        ("firmware_sha256", "string", false),
    ]);
    if !compatible_existing_binding(contract) {
        return;
    }
    fields.push(("firmware_existing_folder", "string", false));
    if contract
        .get("/bind_firmware_existing_section")
        .is_some_and(compact_pe_repair_parameter)
    {
        fields.push(("repair_compact_pe_mappings", "boolean", false));
    }
}

fn append_uefi_fields(schema: &NativeSchema, fields: &mut Vec<FieldSpec>) {
    if !crate::project_analysis::uefi_typing_available(schema) {
        return;
    }
    fields.push(("apply_uefi_types", "boolean", false));
    if crate::project_analysis::table_propagation_available(schema) {
        fields.push(("propagate_uefi_tables", "boolean", false));
    }
    if crate::project_analysis::guid_discovery_available(schema) {
        fields.push(("discover_uefi_guids", "boolean", false));
    }
}

fn append_relation_fields(schema: &NativeSchema, fields: &mut Vec<FieldSpec>) {
    if !crate::project_relations::available(schema) {
        return;
    }
    fields.extend([
        ("dependency_job_id", "string", false),
        ("dependency_roots", "array", false),
        ("include_conditional_dependencies", "boolean", false),
        ("link_guid_candidates", "boolean", false),
        ("refresh_link_paths", "array", false),
        ("refresh_scope_sha256", "string", false),
    ]);
    if crate::project_relations::services_available(schema) {
        fields.push(("link_service_evidence", "boolean", false));
    }
}

fn append_recovery_fields(schema: &NativeSchema, fields: &mut Vec<FieldSpec>) {
    if crate::project_analysis::recovery_available(schema) {
        fields.push(("recover_direct_calls", "boolean", false));
    }
    if crate::project_analysis::evidenced_recovery_available(schema) {
        fields.push(("recover_functions", "boolean", false));
    }
}

fn analysis_sweep_fields(
    schema: &NativeSchema,
    entries: &BTreeMap<String, Entry>,
    contract: &BTreeMap<String, NativeTool>,
) -> Vec<FieldSpec> {
    let mut fields = BASE_SWEEP_FIELDS.to_vec();
    append_firmware_fields(&mut fields, entries, contract);
    append_uefi_fields(schema, &mut fields);
    append_relation_fields(schema, &mut fields);
    append_recovery_fields(schema, &mut fields);
    fields
}
const PROJECT_ANALYSIS_DESCRIPTION: &str = "Submit a tracked native analysis sweep of saved programs in a project folder. Requires an open project with no open program handles. Analyzes programs whose native analyzed flag is false, saves and reopens for verification; Optional export_c writes native C artifacts to the Server workspace; resume_from reuses confirmed matching exports from a prior job. Only managed firmware (firmware_workspace_path plus firmware_sha256) defaults to supported typing, tables, GUID discovery and both link stages. Set link_guid_candidates=false to skip both, or link_service_evidence=false for GUID candidates only. Other scopes stay opt-in. Optional apply_uefi_types applies and verifies phase-specific entry signatures from native firmware provenance, without replacing protected signatures; unresolved modules are reported. Optional propagate_uefi_tables uses bounded native SSA from verified entry types. Optional discover_uefi_guids requires apply_uefi_types and identifies referenced known GUID bytes without replacing existing data or inferring calls. Optional recover_direct_calls uses decoded direct calls; recover_functions additionally uses typed pointers, native computed-call references and registered entries when supported. Optional link_guid_candidates persists matching defined EFI_GUID evidence and explicit native import bindings before export, never inferred calls. Optional link_service_evidence also persists verified typed static producer-consumer dependencies; no runtime or ABI proof. program_paths selects exact paths; alternatively dependency_job_id and dependency_roots select a verified historical native dependency closure in the SAME call (imports by default; include_conditional_dependencies adds typed conditional service edges). The exact resolved paths and source digest are journaled for retries/resume; stale graphs are not claimed current. reanalyze explicitly reruns native analysis. When advertised, firmware_workspace_path and firmware_sha256 together stage and import verified native executable sections before the scoped sweep; optional firmware_existing_folder instead binds an exact existing folder without new imports, after a complete original-byte preflight. Optional repair_compact_pe_mappings explicitly requests native recovery of eligible missing compact PE32 mappings in existing programs; no replacement imports. No complete corpus claim. This is not complete firmware recovery. Identical UUID retries return the existing job. Cancellation is cooperative between programs.";

const FIRMWARE_CLOSURE_SPEC: ToolSpec = (
    LocalTool::FirmwareDependencyClosure,
    "get_firmware_dependency_closure",
    "Read a historical dependency graph from a confirmed relation job. Completed link stages with markup warnings or incomplete C output allow a read-only partial view when all relation proofs verify. Traverse explicit native imports and conditional typed service dependencies. Excludes GUID-only and dispatch candidates. Partial results cannot select another job.",
    &[
        ("project_id", "string", true),
        ("job_id", "string", true),
        ("roots", "array", true),
    ],
);
const VERIFY_ANALYSIS_SPEC: ToolSpec = (
    LocalTool::VerifyProjectAnalysisJob,
    "verify_project_analysis_job",
    "Read-only verification of a confirmed terminal C-export project job: validate journal, exact scope, every published C artifact and function inventory, and distinguish incomplete stages. Historical evidence, not current native state or complete firmware semantics.",
    &[("project_id", "string", true), ("job_id", "string", true)],
);
const JOB_LIST_SPEC: ToolSpec = (
    LocalTool::JobList,
    "job_list",
    "List durable job records for the selected project.",
    &[
        ("compact", "boolean", false),
        ("project_id", "string", true),
        ("offset", "integer", false),
        ("limit", "integer", false),
    ],
);
const JOB_CAPACITY_SPECS: &[ToolSpec] = &[
    (
        LocalTool::JobCapacitySettings,
        "job_capacity_settings",
        "Read persisted job retention and resource budgets. Unlimited record count never disables byte or identity protection.",
        &[],
    ),
    (
        LocalTool::SetJobCapacity,
        "set_job_capacity",
        "Persist managed job retention and resource budgets without deleting existing records. Null retained_record_limit disables only the record-count ceiling.",
        &[
            ("retained_record_limit", "integer", false),
            ("identity_limit", "integer", true),
            ("retained_output_budget_limit_bytes", "integer", true),
        ],
    ),
];
const JOB_DISCARD_SPEC: ToolSpec = (
    LocalTool::JobDiscardOutput,
    "job_discard_output",
    "Explicitly discard retained output from a confirmed terminal job, preserving its UUID and digest. Supply the original output_sha256 from job_status.",
    &[
        ("job_id", "string", true),
        ("output_sha256", "string", true),
    ],
);
const INLINE_SCRIPT_SPEC: ToolSpec = (
    LocalTool::StartScriptJob,
    "start_script_job",
    "Run explicitly authorized inline Java analysis code as a durable managed job. timeout_seconds is an outer request deadline, not a native interrupt. No dry-run guarantee.",
    &[
        ("job_id", "string", true),
        ("project_id", "string", true),
        ("program", "string", true),
        ("code", "string", true),
        ("args", "string", false),
        ("timeout_seconds", "integer", false),
    ],
);

fn catalog_spec_entry(spec: ToolSpec) -> Entry {
    local_entry(spec.0, spec.1, spec.2, spec.3)
}

fn extend_job_tools(
    schema: &NativeSchema,
    entries: &BTreeMap<String, Entry>,
    flags: CatalogRuntime,
    additions: &mut Vec<Entry>,
) {
    if crate::project_analysis::available(schema) && crate::project_relations::available(schema) {
        additions.push(catalog_spec_entry(FIRMWARE_CLOSURE_SPEC));
    }
    if entries.contains_key("import_workspace_file")
        || entries.contains_key("export_program_to_workspace")
    {
        additions.push(catalog_spec_entry(VERIFY_ANALYSIS_SPEC));
    }
    additions.extend(catalog_specs(JOB_CAPACITY_SPECS));
    additions.push(catalog_spec_entry(JOB_LIST_SPEC));
    additions.push(catalog_spec_entry(JOB_DISCARD_SPEC));
    if flags.scripts {
        additions.push(catalog_spec_entry(INLINE_SCRIPT_SPEC));
    }
}

fn append_job_entries(
    entries: &mut BTreeMap<String, Entry>,
    additions: Vec<Entry>,
) -> Result<(), EngineError> {
    for entry in additions {
        if entries.insert(entry.tool.name.to_string(), entry).is_some() {
            return Err(EngineError::InvalidResponse);
        }
    }
    Ok(())
}

fn analysis_job_entry(
    schema: &NativeSchema,
    entries: &BTreeMap<String, Entry>,
    contract: &BTreeMap<String, NativeTool>,
) -> Entry {
    let fields = analysis_sweep_fields(schema, entries, contract);
    local_entry(
        LocalTool::StartProjectAnalysisJob,
        "start_project_analysis_job",
        PROJECT_ANALYSIS_DESCRIPTION,
        &fields,
    )
}

fn catalog_tool_status<'a>(entries: &BTreeMap<String, Entry>, name: &'a str) -> (&'a str, Value) {
    (
        name,
        json!({"status":if entries.contains_key(name){"callable"}else{"not_found"}}),
    )
}
impl Catalog {
    pub fn from_schema(schema: NativeSchema) -> Result<Self, EngineError> {
        Self::with_transfers(schema, false)
    }

    pub fn with_transfers(schema: NativeSchema, enabled: bool) -> Result<Self, EngineError> {
        Self::with_runtime(
            schema,
            CatalogRuntime {
                transfers: enabled,
                ..Default::default()
            },
        )
    }

    pub fn with_runtime(
        schema: NativeSchema,
        runtime: CatalogRuntime,
    ) -> Result<Self, EngineError> {
        Self::with_supervisor(schema, runtime)
    }

    pub fn with_supervisor(
        schema: NativeSchema,
        flags: CatalogRuntime,
    ) -> Result<Self, EngineError> {
        if schema.tools.len() > 1024 {
            return Err(EngineError::InvalidResponse);
        }
        let mut contract = if flags.transfers {
            transfer_contract(&schema)
        } else {
            BTreeMap::new()
        };
        if flags.storage {
            include_storage_contract(&schema, &mut contract)?;
        }
        let mut entries = local_catalog_entries(&contract, flags);
        include_native_entries(&mut entries, schema.tools)?;
        Ok(Self(Arc::new(entries), Arc::new(contract)))
    }

    pub fn with_jobs(
        mut self,
        schema: &NativeSchema,
        flags: CatalogRuntime,
    ) -> Result<Self, EngineError> {
        if !flags.jobs {
            return Ok(self);
        }
        let contract = Arc::make_mut(&mut self.1);
        include_job_routes(schema, flags, contract)?;
        let entries = Arc::make_mut(&mut self.0);
        let mut additions = catalog_specs(JOB_BASE_SPECS).collect::<Vec<_>>();
        if crate::project_analysis::available(schema) {
            additions.push(analysis_job_entry(schema, entries, contract));
        }
        extend_job_tools(schema, entries, flags, &mut additions);
        if flags.transfers {
            additions.push(cross_project_copy_entry());
        }
        append_job_entries(entries, additions)?;
        Ok(self)
    }

    pub fn with_stored_scripts(mut self, enabled: bool) -> Result<Self, EngineError> {
        if enabled {
            let entries = Arc::make_mut(&mut self.0);
            for entry in catalog_specs(STORED_SCRIPT_SPECS) {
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
            for entry in catalog_specs(SESSION_SETTINGS_SPECS) {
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
        let results: Arguments = names
            .iter()
            .map(|name| {
                let (key, value) = catalog_tool_status(&self.0, name);
                (key.into(), value)
            })
            .collect();
        let count = results
            .values()
            .filter(|result| result.get("status").and_then(Value::as_str) == Some("callable"))
            .count();
        let requested = results.len();
        json!({"results":results,"summary":format!("{count}/{requested} callable")})
    }
}

#[cfg(test)]
#[test]
fn decompiler_contract_allows_only_optional_structured_query_extension() {
    let route = CORE_JOB_ROUTES[0];
    let params: Vec<_> = route
        .2
        .iter()
        .map(|(name, kind, source)| json!({"name":name,"type":kind,"source":source}))
        .collect();
    let mut tool: NativeTool = serde_json::from_value(json!({
        "path":route.0,"method":route.1,"params":params
    }))
    .unwrap();
    assert!(has_job_route_contract(&tool, route));
    check_structured_query_extension(&mut tool, route);
}

#[cfg(test)]
fn check_structured_query_extension(tool: &mut NativeTool, route: JobRoute) {
    tool.params.push(
        serde_json::from_value(json!({
            "name":"structured","type":"boolean","source":"query"
        }))
        .unwrap(),
    );
    assert!(has_job_route_contract(tool, route));
    tool.params.last_mut().unwrap().required = true;
    assert!(!has_job_route_contract(tool, route));
    tool.params.last_mut().unwrap().required = false;
    tool.params.last_mut().unwrap().name = "unknown".into();
    assert!(!has_job_route_contract(tool, route));
}

#[cfg(test)]
mod compact_mapping_contract_tests {
    use super::*;

    fn binding_parameter(name: &str) -> Value {
        json!({"name":name,"type":"string","source":"body","required":true})
    }

    fn native_binding_fixture() -> NativeTool {
        let params: Vec<_> = [
            "file_path",
            "sha256",
            "section_path",
            "section_sha256",
            "program_path",
            "domain_file_id",
        ]
        .iter()
        .map(|name| binding_parameter(name))
        .collect();
        serde_json::from_value(json!({
            "path":"/bind_firmware_existing_section",
            "method":"POST","params":params
        }))
        .unwrap()
    }

    fn exact_repair_param() -> NativeParam {
        serde_json::from_value(json!({
            "name":"repair_compact_pe_mappings","type":"boolean",
            "source":"body","required":false,"default":"false"
        }))
        .unwrap()
    }

    #[test]
    fn binding_remains_compatible_but_repair_requires_exact_optional_descriptor() {
        let mut tool = native_binding_fixture();
        let original = transfer_contract(&NativeSchema {
            tools: vec![tool.clone()],
        });
        assert!(original.contains_key(&tool.path));
        assert!(!compact_pe_repair_parameter(&original[&tool.path]));
        tool.params.push(exact_repair_param());
        let exact = transfer_contract(&NativeSchema {
            tools: vec![tool.clone()],
        });
        assert!(compact_pe_repair_parameter(&exact[&tool.path]));
        tool.params.last_mut().unwrap().required = true;
        assert!(transfer_contract(&NativeSchema { tools: vec![tool] }).is_empty());
    }
}

#[cfg(test)]
mod catalog_query_contract_tests {
    use super::*;

    #[test]
    fn check_summary_counts_unique_result_entries() {
        let native: NativeTool = serde_json::from_value(json!({
            "path":"/list_open_programs","method":"GET","params":[]
        }))
        .unwrap();
        let catalog = Catalog::from_schema(NativeSchema {
            tools: vec![native],
        })
        .unwrap();
        let result = catalog.check("list_projects,list_projects,missing");
        assert_eq!(result["summary"], "1/2 callable");
        assert_eq!(result["results"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn native_cross_project_copy_descriptor_is_narrow_and_explicit() {
        let copy = cross_project_copy_entry();
        let schema = &copy.tool.input_schema;
        assert_eq!(copy.tool.name, "start_cross_project_copy_job");
        assert_eq!(
            schema["properties"]["mode"]["enum"],
            json!(["copy", "move"])
        );
        let required = schema["required"].as_array().unwrap();
        for name in ["source_project_id", "destination_project_id"] {
            assert!(required.contains(&json!(name)));
        }
        assert!(schema["properties"].get("renames").is_none());
    }
}
