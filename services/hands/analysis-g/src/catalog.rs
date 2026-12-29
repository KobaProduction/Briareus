//! Semantic projection of the Ghidra MCP catalog. No Java descriptors here.
use std::{collections::BTreeMap, sync::Arc};

use briareus_guidance::help;
use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};

use crate::{
    analysis_job, annotations, families, hashes, operations, query, references, scripts,
    vocabulary::{self, VocabularyMode},
};

// Ghidra owns these schemas and their execution. Only names vary by vocabulary.
const READ: &str = "read_function_evidence";
const WRITE: &str = "annotate_function";
const STATS: &str = "project_statistics";
const BATCH: &str = "batch_annotate_functions";

type Arguments = Map<String, Value>;

#[derive(Clone)]
pub struct CatalogEntry {
    pub tool: Tool,
    pub native_name: String,
    pub group: Option<String>,
    pub mode: VocabularyMode,
    arguments: BTreeMap<String, String>,
    variants: Option<Arc<BTreeMap<String, CatalogEntry>>>,
}

impl CatalogEntry {
    pub fn route(&self, args: Arguments) -> Result<(String, Arguments), ErrorData> {
        if let Some(variants) = &self.variants {
            return Self::route_family(variants, args);
        }
        self.route_single(args)
    }

    fn route_family(
        variants: &BTreeMap<String, CatalogEntry>,
        mut args: Arguments,
    ) -> Result<(String, Arguments), ErrorData> {
        let operation = args
            .remove("operation")
            .and_then(|value| value.as_str().map(str::to_owned))
            .ok_or_else(|| {
                ErrorData::invalid_params("Select typed operation; use diagnostics(help)", None)
            })?;
        let entry = variants
            .get(&operation)
            .ok_or_else(|| ErrorData::invalid_params("Unknown operation in this family", None))?;
        let schema = Value::Object(entry.tool.input_schema.as_ref().clone());
        families::validate_arguments(&schema, &args)?;
        families::refine_variant(&entry.native_name, &args)?;
        Ok((entry.native_name.clone(), entry.translate(args)?))
    }

    fn route_single(&self, args: Arguments) -> Result<(String, Arguments), ErrorData> {
        match self.native_name.as_str() {
            READ | WRITE | STATS | BATCH => Ok((self.native_name.clone(), args)),
            query::ROUTE_ID => query::route(self.mode, args),
            analysis_job::ROUTE_ID => analysis_job::route(args),
            _ => self.route_metadata(args),
        }
    }

    fn route_metadata(&self, args: Arguments) -> Result<(String, Arguments), ErrorData> {
        match self.native_name.as_str() {
            references::ACTION_ROUTE => references::route(self.mode, true, args),
            references::REFERENCE_ROUTE => references::route(self.mode, false, args),
            annotations::READ_ROUTE => annotations::route(self.mode, false, args),
            annotations::WRITE_ROUTE => annotations::route(self.mode, true, args),
            hashes::ROUTE_ID => hashes::route(self.mode, args),
            scripts::ROUTE_ID => self.route_scripts(args),
            "" => self.route_diagnostics(args),
            _ => Ok((self.native_name.clone(), self.translate(args)?)),
        }
    }

    fn route_scripts(&self, args: Arguments) -> Result<(String, Arguments), ErrorData> {
        let modes = &self.tool.input_schema["properties"]["source"]["properties"]["kind"]["enum"];
        let inline = modes
            .as_array()
            .is_some_and(|values| values.contains(&json!("inline")));
        let stored = modes
            .as_array()
            .is_some_and(|values| values.contains(&json!("stored")));
        scripts::route(args, scripts::SourceModes { inline, stored })
    }

    fn route_diagnostics(&self, args: Arguments) -> Result<(String, Arguments), ErrorData> {
        let topic = DiagnosticTopic::parse(&args)?;
        Catalog::ensure_keys(&args, topic.allowed_keys())?;
        if let Some(native) = topic.native_name() {
            let target = args
                .get("project_id")
                .and_then(Value::as_str)
                .filter(|value| !value.trim().is_empty() && value.len() <= 512)
                .ok_or_else(|| {
                    ErrorData::invalid_params(
                        "This diagnostics topic requires the exact project_id of an open project (non-blank string, at most 512 bytes).",
                        None,
                    )
                })?;
            let routed = Arguments::from_iter([("project_id".into(), json!(target))]);
            return Ok((native.into(), routed));
        }
        Ok((self.native_name.clone(), self.translate(args)?))
    }

    pub fn translate(&self, args: Arguments) -> Result<Arguments, ErrorData> {
        self.validate_required(&args)?;
        let mut native = Arguments::new();
        for (key, value) in args {
            let key = self
                .arguments
                .get(&key)
                .ok_or_else(|| ErrorData::invalid_params("Unknown public argument", None))?;
            native.insert(key.clone(), value);
        }
        self.validate_collapsed_selector(&native)?;
        Ok(native)
    }

    fn validate_collapsed_selector(&self, native: &Arguments) -> Result<(), ErrorData> {
        let missing = self.group.is_some()
            && vocabulary::collapsed_selector(&self.native_name)
            && native
                .get("name")
                .and_then(Value::as_str)
                .is_none_or(|name| name.trim().is_empty());
        if missing {
            let field = if self.mode == VocabularyMode::Command {
                "action"
            } else {
                "function"
            };
            return Err(ErrorData::invalid_params(
                format!("{field} is required"),
                None,
            ));
        }
        Ok(())
    }

    fn validate_required(&self, arguments: &Arguments) -> Result<(), ErrorData> {
        let required = self
            .tool
            .input_schema
            .get("required")
            .and_then(Value::as_array);
        for field in required.into_iter().flatten() {
            let name = field.as_str().ok_or_else(invalid)?;
            if missing_required_value(name, arguments.get(name)) {
                return Err(ErrorData::invalid_params(
                    "Required public argument missing",
                    None,
                ));
            }
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Catalog(Arc<BTreeMap<String, CatalogEntry>>, VocabularyMode);

fn invalid() -> ErrorData {
    ErrorData::internal_error(
        "Invalid Ghidra MCP catalog or ambiguous semantic mapping",
        None,
    )
}

fn missing_required_value(name: &str, value: Option<&Value>) -> bool {
    value.is_none_or(Value::is_null)
        || (name == "program"
            && value
                .and_then(Value::as_str)
                .is_none_or(|program| program.trim().is_empty()))
}

use projection::ToolProjection;

fn private_script_operation(name: &str) -> bool {
    matches!(
        name,
        "run_ghidra_script"
            | "run_script_inline"
            | "run_analysis_script"
            | "run_analysis_script_inline"
    )
}

fn retired_local_discovery(name: &str) -> bool {
    matches!(
        name,
        "get_analysis_vocabulary"
            | "list_tool_groups"
            | "load_tool_group"
            | "check_tools"
            | "search_tools"
            | "health"
            | "check_connection"
            | "get_version"
            | "get_storage_info"
            | "mcp_schema"
    )
}

fn publish_native_tool(name: &str) -> bool {
    !private_script_operation(name)
        && !retired_local_discovery(name)
        && (operations::known(name).is_some() || name == "start_cross_project_copy_job")
        && families::group(name).is_some()
}

fn synthetic_operation_id(native: &str) -> Option<&'static str> {
    match native {
        "" => Some("diagnostics"),
        query::ROUTE_ID => Some(query::ROUTE_ID),
        analysis_job::ROUTE_ID => Some(analysis_job::ROUTE_ID),
        references::ACTION_ROUTE => Some(references::ACTION_ROUTE),
        references::REFERENCE_ROUTE => Some(references::REFERENCE_ROUTE),
        _ => metadata_operation(native),
    }
}

fn metadata_operation(native: &str) -> Option<&'static str> {
    match native {
        annotations::READ_ROUTE => Some(annotations::READ_ROUTE),
        annotations::WRITE_ROUTE => Some(annotations::WRITE_ROUTE),
        hashes::ROUTE_ID => Some(hashes::ROUTE_ID),
        scripts::ROUTE_ID => Some(scripts::ROUTE_ID),
        READ => Some(READ),
        WRITE => Some(WRITE),
        STATS => Some(STATS),
        BATCH => Some(BATCH),
        _ => None,
    }
}

const EXPLICIT_NATIVE_EFFECTS: &[&str] = &[
    "decompile_function",
    "disassemble_function",
    "get_function_pcode",
    "get_function_by_address",
    "get_function_signature",
    "get_function_callers",
    "get_function_callees",
    "get_function_call_graph",
    "get_full_call_graph",
    "get_xrefs_to",
    "get_xrefs_from",
    "get_bulk_xrefs",
    "get_function_xrefs",
    "analyze_control_flow",
    "analyze_dataflow",
    "find_similar_functions",
    "find_similar_functions_fuzzy",
    "get_function_hash",
    "get_bulk_function_hashes",
];

const EXPLICIT_FAMILY_EFFECTS: &[&str] = &[
    "project_read",
    "worker_read",
    "program_read",
    "program_memory_read",
    "function_read",
    "function_tag_read",
    "type_read",
    "reference_read",
    "search_program",
    "annotation_bookmark_read",
    "documentation_read",
    "firmware_read",
    "job_query",
    "script_source",
];

fn semantic_effect(native: &str) -> &'static str {
    if matches!(native, "emulate_function" | "emulate_hash_batch") {
        return "isolated_emulation";
    }
    if native == "force_decompile" {
        return "cache_refresh";
    }
    if EXPLICIT_NATIVE_EFFECTS.contains(&native) {
        return "read_only";
    }
    if let Some(group) = native.strip_prefix("family:") {
        return family_semantic_effect(group);
    }
    native_semantic_effect(native)
}

fn family_semantic_effect(group: &str) -> &'static str {
    if EXPLICIT_FAMILY_EFFECTS.contains(&group) {
        "read_only"
    } else {
        "native_policy_required"
    }
}

fn native_semantic_effect(native: &str) -> &'static str {
    if matches!(
        native,
        analysis_job::ROUTE_ID | annotations::WRITE_ROUTE | scripts::ROUTE_ID | WRITE | BATCH
    ) {
        "native_policy_required"
    } else if synthetic_operation_id(native).is_some() {
        "read_only"
    } else {
        operations::known(native)
            .map(|op| op.effect.label())
            .unwrap_or("native_policy_required")
    }
}

#[derive(Clone, Copy)]
enum DiagnosticTopic {
    Capabilities,
    Vocabulary,
    Mode,
    Search,
    Check,
    Help,
    Health,
    Connection,
    Version,
    Storage,
    ProjectState,
}

impl DiagnosticTopic {
    fn parse(arguments: &Arguments) -> Result<Self, ErrorData> {
        match arguments.get("topic").and_then(Value::as_str) {
            Some("capabilities") => Ok(Self::Capabilities),
            Some("vocabulary") => Ok(Self::Vocabulary),
            Some("mode") => Ok(Self::Mode),
            Some("search") => Ok(Self::Search),
            Some("check") => Ok(Self::Check),
            Some("help") => Ok(Self::Help),
            topic => Self::native_topic(topic),
        }
    }

    fn native_topic(topic: Option<&str>) -> Result<Self, ErrorData> {
        match topic {
            Some("health") => Ok(Self::Health),
            Some("connection") => Ok(Self::Connection),
            Some("version") => Ok(Self::Version),
            Some("storage") => Ok(Self::Storage),
            Some("project_state") => Ok(Self::ProjectState),
            _ => Err(Catalog::catalog_query_error()),
        }
    }

    fn allowed_keys(self) -> &'static [&'static str] {
        match self {
            Self::Capabilities | Self::Vocabulary | Self::Mode => &["topic"],
            Self::Search => &["topic", "subject", "limit"],
            Self::Check => &["topic", "subject"],
            Self::Help => &["topic", "subject", "operation"],
            Self::Health
            | Self::Connection
            | Self::Version
            | Self::Storage
            | Self::ProjectState => &["topic", "project_id"],
        }
    }

    fn native_name(self) -> Option<&'static str> {
        match self {
            Self::Health => Some("health"),
            Self::Connection => Some("check_connection"),
            Self::Version => Some("get_version"),
            Self::Storage => Some("get_storage_info"),
            Self::ProjectState => Some("get_project_info"),
            _ => None,
        }
    }
}

fn valid_native_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

mod build;
mod discovery;
mod projection;
fn diagnostics_tool(mode: VocabularyMode) -> Tool {
    let description = match mode {
        VocabularyMode::Command => "Read-only discovery, command terms and exact-project status.",
        VocabularyMode::Standard => "Read-only discovery, standard terms and exact-project status.",
    };
    Tool::new(
        "diagnostics",
        description,
        Map::from_iter([
            ("type".into(), json!("object")),
            ("properties".into(), diagnostics_properties()),
            ("required".into(), json!(["topic"])),
            ("additionalProperties".into(), json!(false)),
        ]),
    )
}

fn diagnostics_properties() -> Value {
    json!({
        "topic": {"type":"string", "enum":["capabilities","vocabulary","mode","help","search","check","health","connection","version","storage","project_state"]},
        "project_id": {"type":"string", "description":"Required for health, connection, version, storage and project_state. Use the exact project_id of an open project (project_session operation open_project)."},
        "subject": {"type":"string", "description":"Public name for help; search query; comma-separated names for check."},
        "operation": {"type":"string", "description":"Exact family variant for help."},
        "limit": {"type":"integer", "minimum":1, "maximum":100, "description":"Search cap; default 15"}
    })
}

/// These fields carry original source, bytes, comments or output; their
/// nested keys and payloads are not semantic vocabulary.
fn opaque_result_field(name: &str) -> bool {
    matches!(
        name,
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
    )
}

fn project_result_object(object: Arguments, mode: VocabularyMode) -> Result<Value, ErrorData> {
    let mut projected = Arguments::new();
    for (native_name, value) in object {
        let name = vocabulary::result_key_for(mode, &native_name);
        let value = if opaque_result_field(&name) {
            value
        } else {
            adapt_result_for(value, mode)?
        };
        if projected.insert(name, value).is_some() {
            return Err(invalid());
        }
    }
    Ok(Value::Object(projected))
}

pub fn adapt_result(value: Value) -> Result<Value, ErrorData> {
    adapt_result_for(value, VocabularyMode::Command)
}

pub fn adapt_result_for(value: Value, mode: VocabularyMode) -> Result<Value, ErrorData> {
    if mode == VocabularyMode::Standard {
        return Ok(value);
    }
    match value {
        Value::Object(object) => project_result_object(object, mode),
        Value::Array(values) => values
            .into_iter()
            .map(|value| adapt_result_for(value, mode))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        other => Ok(other),
    }
}

#[cfg(test)]
pub(crate) mod tests;
