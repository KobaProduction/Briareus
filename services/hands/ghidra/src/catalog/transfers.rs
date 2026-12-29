use super::*;

pub(super) fn compact_pe_repair_parameter(tool: &NativeTool) -> bool {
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
const TRANSFER_ENDPOINTS: &[RouteSpec] = &[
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

pub(super) fn transfer_contract(schema: &NativeSchema) -> BTreeMap<String, NativeTool> {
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

pub(super) fn transfer_entries(contract: &BTreeMap<String, NativeTool>) -> Vec<Entry> {
    TRANSFER_ENTRY_SPECS
        .iter()
        .filter(|(required, _)| required.iter().all(|route| contract.contains_key(*route)))
        .map(|(_, (kind, name, description, fields))| local_entry(*kind, name, description, fields))
        .collect()
}
