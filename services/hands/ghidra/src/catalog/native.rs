use super::*;

const NATIVE_ROUTING_EXCLUSIONS: &[&str] = &[
    crate::bulk::STATS,
    crate::bulk::READ,
    crate::bulk::BATCH,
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

pub(super) fn typed_default(param: &NativeParam) -> Option<Value> {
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

pub(super) fn make_schema(properties: Arguments, required: Vec<String>) -> Arguments {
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
    crate::mcp::editor::extend(&native.path, &mut properties);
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

pub(super) fn include_native_entries(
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
