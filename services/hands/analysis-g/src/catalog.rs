//! The public contract is projected from native descriptors, not a second engine.
//! Worker-global operations require a separate orchestration contract.
use std::{collections::BTreeMap, sync::Arc};

use rmcp::model::Tool;
use serde_json::{Value, json};

use crate::{
    dispatch::{NativeRequest, supports_synthetic_dry_run},
    engine::{Arguments, EngineError, NativeParam, NativeSchema, NativeTool},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalTool {
    ListProjects,
    OpenProject,
    CloseProject,
    SessionInfo,
    SearchTools,
    CheckTools,
    ImportWorkspaceFile,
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

// Program-scoped native operations use the existing descriptor contract.
// Operations that affect the worker/project identity or another service need
// explicit orchestration and must never fall through this route.
fn project_scoped(native: &NativeTool) -> bool {
    let path = native.path.as_str();
    if matches!(
        path,
        "/run_ghidra_script"
            | "/run_script_inline"
            | "/switch_program"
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
    native.path.trim_start_matches('/')
}

fn public_argument(native: &NativeTool, name: &str) -> String {
    crate::vocabulary::argument_name(native_name(native), name)
}

fn hidden_selector(native: &NativeTool, name: &str) -> bool {
    name == "address" && crate::vocabulary::collapsed_selector(native_name(native))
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
        if hidden_selector(&native, &param.name) {
            continue;
        }
        let name = public_argument(&native, &param.name);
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
        if param.required
            || program_selector(&param.name)
            || (param.name == "name" && crate::vocabulary::collapsed_selector(native_name(&native)))
        {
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
    Ok(Entry {
        tool: Tool::new(public.to_owned(), description.to_owned(), schema),
        group: crate::vocabulary::group_name(&native.category),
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
        .map(|(name, kind, _)| ((*name).into(), json!({"type":kind})))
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
            && tool.params.len() == params.len()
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
        if schema.tools.len() > 1024 {
            return Err(EngineError::InvalidResponse);
        }
        let contract = if enabled {
            transfer_contract(&schema)
        } else {
            BTreeMap::new()
        };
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
            let public = crate::vocabulary::tool_name(native_name(&native));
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

pub fn prepare_native(
    native: &NativeTool,
    mut args: Arguments,
) -> Result<NativeRequest, EngineError> {
    for param in &native.params {
        if hidden_selector(native, &param.name) {
            if args.contains_key(&param.name) {
                return Err(EngineError::Invalid("use action selector"));
            }
            continue;
        }
        let public = public_argument(native, &param.name);
        if public != param.name {
            if args.contains_key(&param.name) {
                return Err(EngineError::Invalid("use the public argument name"));
            }
            if let Some(value) = args.remove(&public) {
                args.insert(param.name.clone(), value);
            }
        }
    }
    if crate::vocabulary::collapsed_selector(native_name(native))
        && args
            .get("name")
            .and_then(Value::as_str)
            .is_none_or(|name| name.trim().is_empty())
    {
        return Err(EngineError::Invalid("action is required"));
    }
    NativeRequest::from_descriptor(native, args, true)
}

/// Translate structured keys; never rewrite source code, addresses, symbols or paths.
/// Do not silently overwrite fields when the native payload contains aliases.
pub fn adapt_result(value: Value) -> Result<Value, EngineError> {
    match value {
        Value::Object(object) => {
            let mut mapped = Arguments::new();
            for (key, value) in object {
                let key = crate::vocabulary::result_key(&key);
                let value = if matches!(
                    key.as_str(),
                    "behavior"
                        | "code"
                        | "source"
                        | "bytes"
                        | "data"
                        | "value"
                        | "comment"
                        | "output"
                        | "stdout"
                        | "stderr"
                        | "data_base64"
                ) {
                    value
                } else {
                    adapt_result(value)?
                };
                if mapped.insert(key, value).is_some() {
                    return Err(EngineError::InvalidResponse);
                }
            }
            Ok(Value::Object(mapped))
        }
        Value::Array(values) => values
            .into_iter()
            .map(adapt_result)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        other => Ok(other),
    }
}
