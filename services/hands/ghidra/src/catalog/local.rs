use super::*;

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

pub(super) fn local_entry(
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

pub(super) type ToolSpec = (
    LocalTool,
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str, bool)],
);
pub(super) fn catalog_specs(specs: &[ToolSpec]) -> impl Iterator<Item = Entry> + '_ {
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
            ("session_generation", "string", false),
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
        "Permanently delete the selected saved native project; requires an idle worker and verified project storage. Pass closed_repository to require a closed project matching its repository_identity.",
        &[
            ("project_id", "string", true),
            ("closed_repository", "string", false),
        ],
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

pub(super) const STORED_SCRIPT_SPECS: &[ToolSpec] = &[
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

pub(super) const SESSION_SETTINGS_SPECS: &[ToolSpec] = &[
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

const STORAGE_NATIVE_ROUTES: &[RouteSpec] = &[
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

pub(super) fn include_storage_contract(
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

pub(super) fn local_catalog_entries(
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
