use super::*;

pub(super) type JobRoute = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str, &'static str)],
);
pub(super) const CORE_JOB_ROUTES: &[JobRoute] = &[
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

pub(super) const JOB_BASE_SPECS: &[ToolSpec] = &[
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

pub(super) fn cross_project_copy_entry() -> Entry {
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

// The sweep always enumerates the complete inventory. Only an optional,
// empty query filter is equivalent to the original unfiltered descriptor.
pub(super) fn unfiltered_inventory(schema: &mut NativeSchema) {
    for tool in &mut schema.tools {
        if tool.path == "/list_functions_enhanced" && tool.params.len() == 4 {
            tool.params.retain(|p| !empty_inventory_filter(p));
        }
    }
}

fn empty_inventory_filter(p: &NativeParam) -> bool {
    p.name == "filter"
        && p.kind == "string"
        && p.source == "query"
        && !p.required
        && p.default.as_ref().is_none_or(|value| value == "")
}

pub(super) fn has_job_route_contract(tool: &NativeTool, required: JobRoute) -> bool {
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

pub(super) fn include_job_routes(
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
    ("session_generation", "string", false),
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

pub(super) fn extend_job_tools(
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

pub(super) fn append_job_entries(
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

pub(super) fn analysis_job_entry(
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
