//! Semantic projection of the Ghidra MCP catalog. No Java descriptors here.
use std::{collections::BTreeMap, sync::Arc};

use briareus_guidance::help;
use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};

use crate::{
    analysis_job, annotations, confidence, families, hashes, operations, query, references,
    scripts,
    vocabulary::{self, VocabularyMode},
};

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
            confidence::READ_ROUTE => Self::route_confidence_read(args),
            confidence::WRITE_ROUTE => Self::reject_confidence_write(),
            query::ROUTE_ID => query::route(self.mode, args),
            analysis_job::ROUTE_ID => analysis_job::route(args),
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

    fn route_confidence_read(args: Arguments) -> Result<(String, Arguments), ErrorData> {
        let request = confidence::parse_read(args)?;
        Ok((
            "get_function_documentation".into(),
            confidence::read_selector(&request)?,
        ))
    }

    fn reject_confidence_write() -> Result<(String, Arguments), ErrorData> {
        Err(ErrorData::invalid_params(
            "Evidence mutation requires native preflight and readback",
            None,
        ))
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

/// One native Ghidra operation projected into a stable public vocabulary.
/// The mapping is computed once at catalog admission, never during dispatch.
struct ToolProjection {
    native_name: String,
    group: Option<String>,
    mode: VocabularyMode,
    arguments: BTreeMap<String, String>,
}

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
        annotations::READ_ROUTE => Some(annotations::READ_ROUTE),
        annotations::WRITE_ROUTE => Some(annotations::WRITE_ROUTE),
        hashes::ROUTE_ID => Some(hashes::ROUTE_ID),
        scripts::ROUTE_ID => Some(scripts::ROUTE_ID),
        confidence::READ_ROUTE => Some(confidence::READ_ROUTE),
        confidence::WRITE_ROUTE => Some(confidence::WRITE_ROUTE),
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
        analysis_job::ROUTE_ID
            | annotations::WRITE_ROUTE
            | scripts::ROUTE_ID
            | confidence::WRITE_ROUTE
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

fn clarify_required_program(schema: &mut Arguments) {
    let required = schema.get("required").and_then(Value::as_array);
    if !required.is_some_and(|items| items.iter().any(|item| item == "program")) {
        return;
    }
    let Some(value) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(program) = value.get_mut("program").and_then(Value::as_object_mut) else {
        return;
    };
    let description = program.get("description").and_then(Value::as_str);
    if description.is_some_and(|text| text.contains("omit to use the active program")) {
        program.insert(
            "description".into(),
            json!("Target program name (required; select the exact program explicitly)."),
        );
    }
}

impl ToolProjection {
    fn new(tool: &Tool, mode: VocabularyMode) -> Result<Self, ErrorData> {
        let native_name = tool.name.to_string();
        if !valid_native_tool_name(&native_name) {
            return Err(invalid());
        }
        let group = tool
            .meta
            .as_ref()
            .and_then(|meta| meta.0.get("briareus"))
            .and_then(|value| value.get("native_group"))
            .and_then(Value::as_str)
            .map(|name| vocabulary::group_name_for(mode, name));
        Ok(Self {
            native_name,
            group,
            mode,
            arguments: BTreeMap::new(),
        })
    }

    fn collapsed_selector(&self) -> bool {
        self.group.is_some() && vocabulary::collapsed_selector(&self.native_name)
    }

    fn public_name(&self) -> String {
        if self.group.is_some() {
            vocabulary::tool_name_for(self.mode, &self.native_name)
        } else {
            self.native_name.clone()
        }
    }

    fn public_argument_name(&self, native: &str) -> Option<String> {
        if self.collapsed_selector() && native == "address" {
            return None;
        }
        Some(if self.group.is_some() {
            vocabulary::argument_name_for(self.mode, &self.native_name, native)
        } else {
            native.to_owned()
        })
    }

    fn insert_property(
        &mut self,
        native_name: String,
        value: Value,
        properties: &mut Arguments,
    ) -> Result<(), ErrorData> {
        let Some(public_name) = self.public_argument_name(&native_name) else {
            return Ok(());
        };
        if self
            .arguments
            .insert(public_name.clone(), native_name)
            .is_some()
        {
            return Err(invalid());
        }
        properties.insert(public_name, value);
        Ok(())
    }

    fn rewrite_properties(&mut self, schema: &mut Arguments) -> Result<(), ErrorData> {
        let original = schema
            .remove("properties")
            .and_then(|value| value.as_object().cloned())
            .ok_or_else(invalid)?;
        let mut properties = Arguments::new();
        for (name, value) in original {
            self.insert_property(name, value, &mut properties)?;
        }
        schema.insert("properties".into(), Value::Object(properties));
        Ok(())
    }

    fn required_argument(&self, native: &str) -> Result<Option<String>, ErrorData> {
        if let Some((public, _)) = self
            .arguments
            .iter()
            .find(|(_, candidate)| candidate.as_str() == native)
        {
            return Ok(Some(public.clone()));
        }
        if self.collapsed_selector() && native == "address" {
            Ok(None)
        } else {
            Err(invalid())
        }
    }

    fn ensure_collapsed_selector(&self, required: &mut Vec<String>) -> Result<(), ErrorData> {
        if !self.collapsed_selector() {
            return Ok(());
        }
        let selector = if self.mode == VocabularyMode::Command {
            "action"
        } else {
            "function"
        };
        if !self.arguments.contains_key(selector) {
            return Err(invalid());
        }
        if !required.iter().any(|name| name == selector) {
            required.push(selector.into());
        }
        Ok(())
    }

    fn rewrite_required(&self, schema: &mut Arguments) -> Result<(), ErrorData> {
        let mut required = Vec::new();
        if let Some(values) = schema.get("required").and_then(Value::as_array) {
            for value in values {
                let name = value.as_str().ok_or_else(invalid)?;
                required.extend(self.required_argument(name)?);
            }
        }
        self.ensure_collapsed_selector(&mut required)?;
        schema.insert("required".into(), json!(required));
        Ok(())
    }

    fn project(mut self, mut tool: Tool) -> Result<(String, CatalogEntry), ErrorData> {
        let mut schema = (*tool.input_schema).clone();
        self.rewrite_properties(&mut schema)?;
        self.rewrite_required(&mut schema)?;
        clarify_required_program(&mut schema);
        let name = self.public_name();
        tool.name = name.clone().into();
        tool.input_schema = Arc::new(schema);
        tool.meta = None;
        let entry = CatalogEntry {
            tool,
            native_name: self.native_name,
            group: self.group,
            mode: self.mode,
            arguments: self.arguments,
            variants: None,
        };
        Ok((name, entry))
    }
}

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

impl Catalog {
    pub fn new(tools: Vec<Tool>) -> Result<Self, ErrorData> {
        Self::with_mode(tools, VocabularyMode::Command)
    }

    pub fn mode(&self) -> VocabularyMode {
        self.1
    }

    pub fn with_mode(tools: Vec<Tool>, mode: VocabularyMode) -> Result<Self, ErrorData> {
        let names: Vec<_> = tools.iter().map(|tool| tool.name.to_string()).collect();
        families::checked_mapping()?;
        Self::validate_inventory(&names)?;
        let mut entries = Self::project_native(tools, mode)?;
        Self::insert_synthetic(&mut entries, mode, &names)?;
        if entries.is_empty() {
            return Err(invalid());
        }
        Self::insert_diagnostics(&mut entries, mode)?;
        Self::insert_help(&mut entries, mode)?;
        Ok(Self(Arc::new(entries), mode))
    }

    fn insert_help(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
    ) -> Result<(), ErrorData> {
        for tool in [help::tool()] {
            let name = tool.name.to_string();
            let entry = CatalogEntry {
                tool,
                native_name: String::new(),
                group: None,
                mode,
                arguments: BTreeMap::new(),
                variants: None,
            };
            if entries.insert(name, entry).is_some() {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn validate_inventory(names: &[String]) -> Result<(), ErrorData> {
        if names.is_empty()
            || names.len() > 1024
            || names.iter().any(|name| !valid_native_tool_name(name))
        {
            return Err(invalid());
        }
        if hashes::any_source_present(names) && !hashes::source_ready(names) {
            return Err(invalid());
        }
        if annotations::any_source_present(names) && !annotations::source_ready(names) {
            return Err(invalid());
        }
        if query::any_native_source_present(names) && !query::all_native_sources_present(names) {
            return Err(invalid());
        }
        Self::validate_reference_inventory(names)
    }

    fn validate_reference_inventory(names: &[String]) -> Result<(), ErrorData> {
        for kind in [true, false] {
            if references::any_source_present(names, kind) && !references::source_ready(names, kind)
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    fn project_native(
        tools: Vec<Tool>,
        mode: VocabularyMode,
    ) -> Result<BTreeMap<String, CatalogEntry>, ErrorData> {
        let mut grouped: BTreeMap<String, BTreeMap<String, CatalogEntry>> = BTreeMap::new();
        for tool in tools {
            let Some(group) = families::group(tool.name.as_ref()) else {
                continue;
            };
            if !publish_native_tool(tool.name.as_ref()) {
                continue;
            }
            let (_, mut entry) = ToolProjection::new(&tool, mode)?.project(tool)?;
            let name = families::operation(&entry.native_name, mode);
            entry.tool.name = name.clone().into();
            let variants = grouped.entry(group.into()).or_default();
            Self::insert_unique(variants, name, entry)?;
        }
        Self::materialize_families(grouped, mode)
    }

    fn materialize_families(
        grouped: BTreeMap<String, BTreeMap<String, CatalogEntry>>,
        mode: VocabularyMode,
    ) -> Result<BTreeMap<String, CatalogEntry>, ErrorData> {
        let mut entries = BTreeMap::new();
        for (group, variants) in grouped {
            let (name, entry) = Self::family_entry(&group, variants, mode)?;
            if entries.insert(name, entry).is_some() {
                return Err(invalid());
            }
        }
        Ok(entries)
    }

    fn family_entry(
        group: &str,
        variants: BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
    ) -> Result<(String, CatalogEntry), ErrorData> {
        let name = families::name(group, mode);
        let names: Vec<_> = variants.keys().cloned().collect();
        let schemas: Vec<Value> = variants
            .values()
            .map(|variant| Value::Object(variant.tool.input_schema.as_ref().clone()))
            .collect();
        let refs: Vec<_> = schemas.iter().collect();
        let schema = families::public_schema(&names, &refs)?;
        let tool = Tool::new(name.clone(), families::description(group), schema);
        let entry = CatalogEntry {
            tool,
            native_name: format!("family:{group}"),
            group: Some(group.into()),
            mode,
            arguments: BTreeMap::new(),
            variants: Some(Arc::new(variants)),
        };
        Ok((name, entry))
    }

    fn insert_synthetic(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        names: &[String],
    ) -> Result<(), ErrorData> {
        Self::insert_query(entries, mode, query::all_native_sources_present(names))?;
        let analysis = names.iter().any(|name| name == analysis_job::NATIVE_ID);
        Self::insert_analysis_job(entries, mode, analysis)?;
        Self::insert_hashes(entries, mode, hashes::source_ready(names))?;
        Self::insert_scripts(entries, mode, scripts::supported(names))?;
        Self::insert_scoped_metadata(entries, mode, names)?;
        Self::insert_confidence(entries, mode, names)?;
        Ok(())
    }

    fn insert_scoped_metadata(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        names: &[String],
    ) -> Result<(), ErrorData> {
        for kind in [true, false] {
            if references::source_ready(names, kind) {
                Self::insert_references(entries, mode, kind)?;
            }
            if annotations::source_ready(names) {
                Self::insert_annotations(entries, mode, kind)?;
            }
        }
        Ok(())
    }

    fn insert_unique(
        entries: &mut BTreeMap<String, CatalogEntry>,
        name: String,
        entry: CatalogEntry,
    ) -> Result<(), ErrorData> {
        if entries.insert(name, entry).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn insert_diagnostics(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
    ) -> Result<(), ErrorData> {
        let name = "diagnostics";
        if entries.contains_key(name) {
            return Err(invalid());
        }
        entries.insert(name.into(), Self::diagnostics_entry(mode));
        Ok(())
    }

    fn diagnostics_entry(mode: VocabularyMode) -> CatalogEntry {
        let arguments = ["topic", "subject", "operation", "limit", "project_id"]
            .map(|value| (value.to_owned(), value.to_owned()))
            .into_iter()
            .collect();
        CatalogEntry {
            tool: diagnostics_tool(mode),
            native_name: String::new(),
            group: None,
            mode,
            arguments,
            variants: None,
        }
    }

    fn insert_query(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        supported: bool,
    ) -> Result<(), ErrorData> {
        if !supported {
            return Ok(());
        }
        let name = query::public_name(mode);
        let entry = CatalogEntry {
            tool: query::tool(mode),
            native_name: query::ROUTE_ID.into(),
            group: Some(vocabulary::group_name_for(mode, "function")),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        if entries.insert(name.into(), entry).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn insert_analysis_job(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        supported: bool,
    ) -> Result<(), ErrorData> {
        if !supported {
            return Ok(());
        }
        let name = analysis_job::NATIVE_ID;
        let entry = CatalogEntry {
            tool: analysis_job::tool(),
            native_name: analysis_job::ROUTE_ID.into(),
            group: None,
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        if entries.insert(name.into(), entry).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn insert_scripts(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        modes: scripts::SourceModes,
    ) -> Result<(), ErrorData> {
        if !modes.inline && !modes.stored {
            return Ok(());
        }
        let name = scripts::public_name();
        let entry = CatalogEntry {
            tool: scripts::tool(modes),
            native_name: scripts::ROUTE_ID.into(),
            group: Some("jobs".into()),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        Self::insert_unique(entries, name.into(), entry)
    }

    fn insert_hashes(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        supported: bool,
    ) -> Result<(), ErrorData> {
        if !supported {
            return Ok(());
        }
        let name = hashes::public_name(mode);
        let entry = CatalogEntry {
            tool: hashes::tool(mode),
            native_name: hashes::ROUTE_ID.into(),
            group: Some("hashes".into()),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        if entries.insert(name.into(), entry).is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    fn insert_references(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        call: bool,
    ) -> Result<(), ErrorData> {
        let name = references::public_name(mode, call);
        let id = if call {
            references::ACTION_ROUTE
        } else {
            references::REFERENCE_ROUTE
        };
        let group = if call { "function" } else { "reference" };
        let entry = CatalogEntry {
            tool: references::tool(mode, call),
            native_name: id.into(),
            group: Some(vocabulary::group_name_for(mode, group)),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        Self::insert_unique(entries, name.into(), entry)
    }

    fn insert_annotations(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        write: bool,
    ) -> Result<(), ErrorData> {
        let name = annotations::public_name(write);
        let id = if write {
            annotations::WRITE_ROUTE
        } else {
            annotations::READ_ROUTE
        };
        let entry = CatalogEntry {
            tool: annotations::tool(write),
            native_name: id.into(),
            group: Some("annotations".into()),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        Self::insert_unique(entries, name.into(), entry)
    }

    fn insert_confidence(
        entries: &mut BTreeMap<String, CatalogEntry>,
        mode: VocabularyMode,
        names: &[String],
    ) -> Result<(), ErrorData> {
        if !Self::confidence_sources_ready(names) {
            return Ok(());
        }
        for write in [false, true] {
            let (name, entry) = Self::confidence_entry(mode, write);
            Self::insert_unique(entries, name, entry)?;
        }
        Ok(())
    }

    fn confidence_sources_ready(names: &[String]) -> bool {
        names
            .iter()
            .any(|name| name == "get_function_documentation")
            && names
                .iter()
                .any(|name| name == "apply_function_documentation")
    }

    fn confidence_entry(mode: VocabularyMode, write: bool) -> (String, CatalogEntry) {
        let (tool, operation) = if write {
            (confidence::write_tool(mode), confidence::WRITE_ROUTE)
        } else {
            (confidence::read_tool(mode), confidence::READ_ROUTE)
        };
        let name = tool.name.to_string();
        let entry = CatalogEntry {
            tool,
            native_name: operation.into(),
            group: Some("evidence".into()),
            mode,
            arguments: BTreeMap::new(),
            variants: None,
        };
        (name, entry)
    }

    pub fn get(&self, name: &str) -> Option<&CatalogEntry> {
        self.0.get(name)
    }
    pub fn tools(&self) -> Vec<Tool> {
        self.0
            .get(help::TOOL)
            .into_iter()
            .chain(self.0.values().filter(|e| e.tool.name != help::TOOL))
            .map(|e| e.tool.clone())
            .collect()
    }
    // Projected discovery describes the public catalog, never worker state.
    pub fn groups(&self) -> Value {
        let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for e in self.0.values() {
            if let Some(group) = &e.group {
                groups.entry(group).or_default().push(e.tool.name.as_ref());
            }
        }
        let total: usize = groups.values().map(Vec::len).sum();
        json!({"total_tools":total,"groups":groups.into_iter().map(|(group,tools)|json!({"group":group,"loaded":true,"default":true,"tool_count":tools.len(),"tools":tools})).collect::<Vec<_>>()})
    }
    fn catalog_query_error() -> ErrorData {
        ErrorData::invalid_params("Invalid catalog query", None)
    }

    fn ensure_keys(arguments: &Arguments, allowed: &[&str]) -> Result<(), ErrorData> {
        if arguments.keys().all(|key| allowed.contains(&key.as_str())) {
            Ok(())
        } else {
            Err(Self::catalog_query_error())
        }
    }

    fn subject(arguments: &Arguments) -> Result<&str, ErrorData> {
        let value = arguments
            .get("subject")
            .and_then(Value::as_str)
            .ok_or_else(Self::catalog_query_error)?;
        if value.trim().is_empty() || value.len() > 2048 {
            return Err(Self::catalog_query_error());
        }
        Ok(value)
    }

    fn requested_tool_names(arguments: &Arguments) -> Result<Vec<&str>, ErrorData> {
        let names: Vec<_> = Self::subject(arguments)?
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        if names.is_empty() || names.len() > 100 || names.iter().any(|name| name.len() > 128) {
            return Err(Self::catalog_query_error());
        }
        Ok(names)
    }

    fn check_tools(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let names = Self::requested_tool_names(arguments)?;
        let results: Arguments = names
            .iter()
            .map(|name| {
                let status = if self.get(name).is_some() {
                    "callable"
                } else {
                    "not_found"
                };
                ((*name).into(), json!({"status":status}))
            })
            .collect();
        let count = results
            .values()
            .filter(|result| result.get("status").and_then(Value::as_str) == Some("callable"))
            .count();
        let requested = results.len();
        Ok(json!({"results":results,"summary":format!("{count}/{requested} callable")}))
    }

    fn matching_tools(&self, words: &[String]) -> Vec<Value> {
        self.0
            .values()
            .filter(|entry| {
                let description = entry.tool.description.as_deref().unwrap_or_default();
                let variants = entry
                    .variants
                    .as_ref()
                    .map(|variants| variants.keys().cloned().collect::<Vec<_>>().join(" "))
                    .unwrap_or_default();
                let text = format!("{} {description} {variants}", entry.tool.name).to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .map(Self::matched_tool_metadata)
            .collect()
    }

    fn matched_tool_metadata(entry: &CatalogEntry) -> Value {
        json!({
            "name":entry.tool.name,"status":"callable",
            "description":entry.tool.description
        })
    }

    fn search_tools(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let query = Self::subject(arguments)?;
        let limit = match arguments.get("limit") {
            None => 15,
            Some(value) => value
                .as_u64()
                .filter(|value| (1..=100).contains(value))
                .ok_or_else(Self::catalog_query_error)? as usize,
        };
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        let matched = self.matching_tools(&words);
        let count = matched.len();
        let returned: Vec<_> = matched.into_iter().take(limit).collect();
        Ok(json!({"query":query,"match_count":count,"returned":returned.len(),"matches":returned}))
    }

    fn tool_help(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let operation = arguments
            .get("operation")
            .map(|value| value.as_str().ok_or_else(Self::catalog_query_error))
            .transpose()?;
        self.help_for(Self::subject(arguments)?, operation)
    }

    pub fn help_for(&self, name: &str, operation: Option<&str>) -> Result<Value, ErrorData> {
        if name.len() > 128 {
            return Err(Self::catalog_query_error());
        }
        let entry = self.get(name).ok_or_else(Self::catalog_query_error)?;
        if let Some(variants) = &entry.variants {
            return self.family_help(entry, variants, operation);
        }
        if operation.is_some() {
            return Err(Self::catalog_query_error());
        }
        Ok(self.tool_metadata_help(entry))
    }

    pub fn guidance_tools(&self) -> Vec<briareus_guidance::instructions::ToolChoice> {
        self.0
            .iter()
            .map(|(name, entry)| Self::guidance_choice(name, entry))
            .collect()
    }

    fn guidance_choice(
        name: &str,
        entry: &CatalogEntry,
    ) -> briareus_guidance::instructions::ToolChoice {
        let mut choice = help::choice(&entry.tool);
        choice.name = name.to_owned();
        choice.native = (!entry.native_name.is_empty()).then(|| entry.native_name.clone());
        if let Some(variants) = &entry.variants {
            choice.operations = variants.keys().cloned().collect();
            for (op, variant) in variants.iter() {
                choice
                    .variants
                    .insert(op.clone(), variant.native_name.clone());
                if let Some(text) = &variant.tool.description {
                    choice
                        .descriptions
                        .insert(choice.variant_key(op), text.to_string());
                }
            }
        }
        choice
    }

    pub fn guidance_targets(
        &self,
        tool: Option<&str>,
        operation: Option<&str>,
    ) -> Result<Vec<String>, ErrorData> {
        let mut keys = vec![String::new()];
        if let Some(name) = tool {
            let entry = self.get(name).ok_or_else(Self::catalog_query_error)?;
            let id = if entry.native_name.is_empty() {
                name
            } else {
                &entry.native_name
            };
            keys.push(format!("tool:{id}"));
            if let Some(op) = operation {
                Self::append_guidance_operation(&mut keys, entry, op)?;
            }
        } else if operation.is_some() {
            return Err(Self::catalog_query_error());
        }
        Ok(keys)
    }

    fn append_guidance_operation(
        keys: &mut Vec<String>,
        entry: &CatalogEntry,
        operation: &str,
    ) -> Result<(), ErrorData> {
        let variant = entry
            .variants
            .as_ref()
            .and_then(|v| v.get(operation))
            .ok_or_else(Self::catalog_query_error)?;
        keys.push(format!("operation:{}", variant.native_name));
        Ok(())
    }

    fn tool_metadata_help(&self, entry: &CatalogEntry) -> Value {
        let native = entry.native_name.as_str();
        let owner = if native.is_empty() {
            "analysis-g"
        } else {
            "ghidra"
        };
        let id = if native.is_empty() {
            Some(entry.tool.name.as_ref())
        } else {
            synthetic_operation_id(native).or_else(|| operations::known(native).map(|op| op.id))
        };
        let effect = semantic_effect(native);
        json!({"name":entry.tool.name,"description":entry.tool.description,
            "input_schema":entry.tool.input_schema.as_ref(),"owner":owner,
            "effect":effect,"vocabulary":self.1.as_str(),
            "operation_id":id})
    }

    fn family_help(
        &self,
        family: &CatalogEntry,
        variants: &BTreeMap<String, CatalogEntry>,
        operation: Option<&str>,
    ) -> Result<Value, ErrorData> {
        let Some(operation) = operation else {
            let names: Vec<_> = variants.keys().collect();
            return Ok(json!({"name":family.tool.name,"owner":"ghidra",
                "vocabulary":self.1.as_str(),"operations":names,
                "help":"Pass operation for its input schema and declared effect."}));
        };
        let entry = variants
            .get(operation)
            .ok_or_else(Self::catalog_query_error)?;
        Ok(
            json!({"family":family.tool.name,"operation":operation,"owner":"ghidra",
            "operation_id":entry.native_name,"input_schema":entry.tool.input_schema.as_ref(),
            "description":entry.tool.description,"effect":semantic_effect(&entry.native_name),
            "vocabulary":self.1.as_str()}),
        )
    }

    fn diagnostics(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let topic = DiagnosticTopic::parse(arguments)?;
        Self::ensure_keys(arguments, topic.allowed_keys())?;
        match topic {
            DiagnosticTopic::Capabilities => Ok(self.groups()),
            DiagnosticTopic::Vocabulary => match self.1 {
                VocabularyMode::Command => Ok(vocabulary::vocabulary()),
                VocabularyMode::Standard => Ok(vocabulary::vocabulary_for(self.1)),
            },
            DiagnosticTopic::Mode => Ok(json!({"mode":self.1.as_str()})),
            DiagnosticTopic::Search => self.search_tools(arguments),
            DiagnosticTopic::Check => self.check_tools(arguments),
            DiagnosticTopic::Help => self.tool_help(arguments),
            DiagnosticTopic::Health
            | DiagnosticTopic::Connection
            | DiagnosticTopic::Version
            | DiagnosticTopic::Storage
            | DiagnosticTopic::ProjectState => Err(Self::catalog_query_error()),
        }
    }

    pub fn local(&self, name: &str, args: &Arguments) -> Option<Result<Value, ErrorData>> {
        if name != "diagnostics" {
            return None;
        }
        if let Ok(topic) = DiagnosticTopic::parse(args)
            && topic.native_name().is_some()
        {
            return None;
        }
        Some(self.diagnostics(args))
    }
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
pub(crate) mod tests {
    use super::*;
    use rmcp::model::MetaObject;

    pub(crate) fn native_tool(name: &str, group: &str, properties: Value, required: Value) -> Tool {
        let schema = json!({
            "type":"object", "properties":properties,
            "required":required, "additionalProperties":false
        });
        let mut tool = Tool::new(
            name.to_owned(),
            "Native Ghidra operation",
            schema.as_object().unwrap().clone(),
        );
        let mut meta = MetaObject::new();
        meta.0
            .insert("briareus".into(), json!({"native_group":group}));
        tool.meta = Some(meta);
        tool
    }

    fn decompile_tool() -> Tool {
        native_tool(
            "decompile_function",
            "function",
            json!({
                "address":{"type":"string","default":""},
                "functions":{"type":"string","default":""},
                "program":{"type":"string"},
                "project_id":{"type":"string"},
                "timeout":{"type":"integer","default":60}
            }),
            json!(["project_id", "program"]),
        )
    }

    fn callers_tool() -> Tool {
        native_tool(
            "get_function_callers",
            "function",
            json!({
                "name":{"type":"string"}, "address":{"type":"string"},
                "project_id":{"type":"string"}, "program":{"type":"string"}
            }),
            json!(["project_id", "program"]),
        )
    }

    fn call_link_tools() -> Vec<Tool> {
        vec![
            callers_tool(),
            native_tool(
                "get_function_callees",
                "function",
                json!({
                    "name":{"type":"string"}, "address":{"type":"string"},
                    "project_id":{"type":"string"}, "program":{"type":"string"}
                }),
                json!(["project_id", "program"]),
            ),
        ]
    }

    #[test]
    fn public_decompile_schema_preserves_required_arguments_and_defaults() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let entry = catalog.get("action_behavior").unwrap();
        assert_required_decompile_schema(entry);
        let args = json!({"topic":"help","subject":"action_behavior",
            "operation":"get_high_level_behavior_view"});
        let help = fixture_diagnostics_help(&catalog, &args);
        assert_eq!(help["input_schema"]["properties"]["timeout"]["default"], 60);
        assert_eq!(
            help["input_schema"]["required"],
            json!(["project_id", "program"])
        );
        assert!(catalog.get("decompile_function").is_none());
    }

    fn fixture_diagnostics_help(catalog: &Catalog, args: &Value) -> Value {
        catalog
            .local("diagnostics", args.as_object().unwrap())
            .unwrap()
            .unwrap()
    }

    fn assert_required_decompile_schema(entry: &CatalogEntry) {
        assert_eq!(
            entry.tool.input_schema["required"],
            json!(["operation", "program", "project_id"])
        );
        assert!(
            entry.tool.input_schema["properties"]["operation"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("get_high_level_behavior_view"))
        );
    }

    #[test]
    fn projected_arguments_recover_exact_native_parameters() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let entry = catalog.get("action_behavior").unwrap();
        let public = json!({"operation":"get_high_level_behavior_view",
            "project_id":"ghp_example","program":"sample","actions":"one,two","timeout":30});
        let (name, args) = entry.route(public.as_object().unwrap().clone()).unwrap();
        assert_eq!(name, "decompile_function");
        assert_eq!(args["functions"], "one,two");
        assert_eq!(args["timeout"], 30);
        assert!(
            entry
                .route(
                    json!({"operation":"decompile_function","functions":"f"})
                        .as_object()
                        .unwrap()
                        .clone()
                )
                .is_err()
        );
    }

    #[test]
    fn mandatory_program_is_enforced_before_native_argument_translation() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let entry = catalog.get("action_behavior").unwrap();
        for args in [
            json!({"operation":"get_high_level_behavior_view","project_id":"p","actions":"one"}),
            json!({"operation":"get_high_level_behavior_view","project_id":"p","program":"","actions":"one"}),
            json!({"operation":"get_high_level_behavior_view","program":"main.elf","actions":"one"}),
        ] {
            assert!(entry.route(args.as_object().unwrap().clone()).is_err());
        }
        let valid = json!({"operation":"get_high_level_behavior_view",
            "project_id":"p","program":"main.elf","actions":"one"});
        assert!(entry.route(valid.as_object().unwrap().clone()).is_ok());
    }

    #[test]
    fn opaque_program_payloads_are_never_translated() {
        let native = json!({"functions":[{
            "function_name":"f", "decompiled_code":"int function(void) { return 1; }",
            "data":{"function":"literal"}
        }]});
        let public = json!({"actions":[{
            "action_name":"f", "behavior":"int function(void) { return 1; }",
            "data":{"function":"literal"}
        }]});
        assert_eq!(adapt_result(native).unwrap(), public);
        assert!(adapt_result(json!({"function":"a","action":"b"})).is_err());
    }

    #[test]
    fn collapsed_selector_rejects_missing_or_legacy_address_argument() {
        let catalog = Catalog::new(call_link_tools()).unwrap();
        let entry = catalog.get("query_action_links").unwrap();
        assert!(
            entry.tool.input_schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("action"))
        );
        assert_legacy_selector_rejected(entry);
        assert!(entry.route(json!({}).as_object().unwrap().clone()).is_err());
    }

    const LINK_SELECTOR_CASES: [(VocabularyMode, &str, &str, &str); 2] = [
        (
            VocabularyMode::Command,
            "query_action_links",
            "action",
            "function",
        ),
        (
            VocabularyMode::Standard,
            "query_function_calls",
            "function",
            "action",
        ),
    ];

    #[test]
    fn current_link_route_rejects_the_other_modes_selector() {
        for (mode, name, accepted, retired) in LINK_SELECTOR_CASES {
            let catalog = Catalog::with_mode(call_link_tools(), mode).unwrap();
            let entry = catalog.get(name).unwrap();
            let scope = json!({"project_id":"alpha","program":"a.elf","direction":"inbound"});
            let mut args = scope.as_object().unwrap().clone();
            args.insert(retired.into(), json!("main"));
            assert!(entry.route(args.clone()).is_err());
            args.remove(retired);
            args.insert(accepted.into(), json!("main"));
            assert!(entry.route(args).is_ok());
        }
    }

    fn assert_legacy_selector_rejected(entry: &CatalogEntry) {
        assert!(
            entry
                .route(
                    json!({"address":"0010","direction":"inbound"})
                        .as_object()
                        .unwrap()
                        .clone()
                )
                .is_err()
        );
    }

    #[test]
    fn collapsed_selector_recovers_native_name_and_group() {
        let catalog = Catalog::new(call_link_tools()).unwrap();
        let entry = catalog.get("query_action_links").unwrap();
        let args = json!({"action":"0010","direction":"inbound",
            "project_id":"alpha","program":"a.elf"});
        let (native, routed) = entry.route(args.as_object().unwrap().clone()).unwrap();
        assert_eq!(native, "get_function_callers");
        assert_eq!(routed["name"], "0010");
        assert_eq!(catalog.groups()["groups"][0]["group"], "actions");
    }

    #[test]
    fn duplicate_tools_or_invalid_identifiers_fail_catalog_admission() {
        let tool = callers_tool();
        assert!(Catalog::new(vec![tool.clone(), tool]).is_err());
        assert!(Catalog::new(vec![]).is_err());
        assert!(
            Catalog::new(vec![native_tool(
                "bad/name",
                "function",
                json!({}),
                json!([])
            )])
            .is_err()
        );
    }

    #[test]
    fn unknown_required_property_never_creates_a_broken_public_contract() {
        let tool = native_tool(
            "get_function_callers",
            "function",
            json!({"name":{"type":"string"}}),
            json!(["not_in_schema"]),
        );
        assert!(Catalog::new(vec![tool]).is_err());
    }

    fn recovery_catalog() -> Catalog {
        Catalog::new(vec![native_tool(
            "recover_call_site",
            "analysis",
            json!({
                "project_id":{"type":"string"}, "program":{"type":"string"},
                "call_site":{"type":"string"}, "caller_entry":{"type":"string"},
                "repair_start":{"type":"string"}, "dry_run":{"type":"boolean","default":true}
            }),
            json!(["project_id", "program", "call_site", "caller_entry"]),
        )])
        .unwrap()
    }

    #[test]
    fn targeted_recovery_routes_only_the_selected_call_site() {
        let catalog = recovery_catalog();
        let entry = catalog.get("action_quality_write").unwrap();
        let mut args = json!({"operation":"recover_call_site", "project_id":"ghp_example",
            "program":"sample", "call_site":"1012", "caller_entry":"1000",
            "repair_start":"1008", "dry_run":true});
        let (name, routed) = entry.route(args.as_object().unwrap().clone()).unwrap();
        assert_eq!(name, "recover_call_site");
        args.as_object_mut().unwrap().remove("operation");
        assert_eq!(Value::Object(routed), args);
    }

    #[test]
    fn targeted_recovery_requires_caller_entry() {
        let catalog = recovery_catalog();
        let entry = catalog.get("action_quality_write").unwrap();
        let mut args = json!({"operation":"recover_call_site", "project_id":"ghp_example",
            "program":"sample", "call_site":"1012", "caller_entry":"1000",
            "repair_start":"1008", "dry_run":true});
        args["operation"] = json!("recover_call_site");
        args.as_object_mut().unwrap().remove("caller_entry");
        assert!(entry.route(args.as_object().unwrap().clone()).is_err());
    }

    #[test]
    fn disassembly_and_call_site_repair_are_never_advertised_as_reads() {
        for name in ["disassemble_bytes", "recover_call_site"] {
            assert_eq!(semantic_effect(name), "native_policy_required");
        }
        assert_eq!(semantic_effect("disassemble_function"), "read_only");
    }

    #[test]
    fn read_only_catalog_discovery_remains_explicit_and_bounded() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        for topic in ["vocabulary", "capabilities"] {
            let args = json!({"topic":topic});
            let result = catalog
                .local("diagnostics", args.as_object().unwrap())
                .unwrap();
            assert!(result.is_ok());
        }
        for name in [
            "list_tool_groups",
            "get_analysis_vocabulary",
            "unrecognized",
        ] {
            assert!(catalog.local(name, &Arguments::new()).is_none());
        }
    }

    #[test]
    fn catalog_tool_check_reports_present_and_absent_public_names() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let arguments = json!({"topic":"check","subject":"action_behavior,unknown"});
        let result = catalog
            .local("diagnostics", arguments.as_object().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(result["summary"], "1/2 callable");
    }

    #[test]
    fn catalog_tool_check_summary_counts_unique_public_names() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let known = catalog
            .tools()
            .into_iter()
            .find(|tool| !matches!(tool.name.as_ref(), "diagnostics" | help::TOOL))
            .unwrap()
            .name
            .to_string();
        let arguments = json!({"topic":"check","subject":format!("{known},{known},unknown")});
        let result = catalog
            .local("diagnostics", arguments.as_object().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(result["summary"], "1/2 callable");
        assert_eq!(result["results"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn diagnostics_replaces_only_the_eager_discovery_surface() {
        let names = [
            "search_tools",
            "check_tools",
            "list_tool_groups",
            "load_tool_group",
            "mcp_schema",
        ];
        let mut tools = vec![decompile_tool()];
        for name in names {
            tools.push(native_tool(name, "utility", json!({}), json!([])));
        }
        let catalog = Catalog::new(tools).unwrap();
        assert_eq!(catalog.tools().len(), 3);
        assert!(catalog.get("diagnostics").is_some());
        for name in names {
            assert!(catalog.get(name).is_none());
        }
    }

    #[test]
    fn diagnostics_help_rejects_retired_native_schema() {
        let native = native_tool("mcp_schema", "utility", json!({}), json!([]));
        let catalog = Catalog::new(vec![decompile_tool(), native]).unwrap();
        let query = json!({"topic":"help","subject":"mcp_schema"});
        let args = query.as_object().unwrap();
        let outcome = catalog.local("diagnostics", args);
        assert!(matches!(outcome, Some(Err(_))));
    }

    fn dictionary_diagnostics(catalog: &Catalog, args: Value) -> Value {
        catalog
            .local("diagnostics", args.as_object().unwrap())
            .unwrap()
            .unwrap()
    }

    fn project_metadata_catalog(mode: VocabularyMode) -> Catalog {
        let project = native_tool("list_projects", "projects", json!({}), json!([]));
        Catalog::with_mode(vec![project], mode).unwrap()
    }

    #[test]
    fn dictionary_descriptions_follow_mode_without_catalog_or_schema_growth() {
        let command = project_metadata_catalog(VocabularyMode::Command);
        let standard = project_metadata_catalog(VocabularyMode::Standard);
        let c = &command.get("diagnostics").unwrap().tool;
        let s = &standard.get("diagnostics").unwrap().tool;
        assert_eq!(command.tools().len(), 3);
        assert_eq!(command.tools().len(), standard.tools().len());
        assert_eq!(c.input_schema, s.input_schema);
        assert_eq!(c.name, s.name);
        assert_diagnostics_dictionary(&command, c, "action", "function");
        assert_diagnostics_dictionary(&standard, s, "function", "action");
    }

    fn assert_diagnostics_dictionary(catalog: &Catalog, tool: &Tool, own: &str, other: &str) {
        let help = dictionary_diagnostics(catalog, json!({"topic":"help","subject":"diagnostics"}));
        assert_eq!(help["description"], json!(tool.description));
        let description = help["description"].as_str().unwrap();
        assert!(description.contains(catalog.mode().as_str()));
        assert_eq!(help["vocabulary"], catalog.mode().as_str());
        assert_eq!(help["owner"], "analysis-g");
        assert!(catalog.get("diagnostics").unwrap().native_name.is_empty());
        let terms = dictionary_diagnostics(catalog, json!({"topic":"vocabulary"}));
        assert!(terms.get(own).is_some() && terms.get(other).is_none());
    }

    fn inert_metadata_descriptor() -> Tool {
        native_tool(
            "describe_function_metadata",
            "listing",
            json!({
                "project_id":{"type":"string","minLength":1},
                "function":{"type":"string","minLength":1,"maxLength":32},
                "limit":{"type":"integer","minimum":1,"maximum":20}
            }),
            json!(["project_id", "function"]),
        )
    }

    #[test]
    fn dictionary_projection_preserves_fixture_types_bounds_and_native_identity() {
        let fixture = inert_metadata_descriptor();
        for (mode, word) in [
            (VocabularyMode::Command, "action"),
            (VocabularyMode::Standard, "function"),
        ] {
            let expected = format!("describe_{word}_metadata");
            assert_fixture_projection(&fixture, mode, word, &expected);
            let valid = native_tool("list_projects", "projects", json!({}), json!([]));
            let published = Catalog::with_mode(vec![valid, fixture.clone()], mode).unwrap();
            assert!(published.get(&expected).is_none());
            assert!(published.get(fixture.name.as_ref()).is_none());
        }
    }

    fn assert_fixture_projection(fixture: &Tool, mode: VocabularyMode, word: &str, expected: &str) {
        let (name, entry) = ToolProjection::new(fixture, mode)
            .unwrap()
            .project(fixture.clone())
            .unwrap();
        let schema = &entry.tool.input_schema;
        let native = &fixture.input_schema["properties"];
        assert_eq!(name, expected);
        assert_eq!(schema["required"], json!(["project_id", word]));
        assert_eq!(schema["properties"][word], native["function"]);
        assert_eq!(schema["properties"]["limit"], native["limit"]);
        assert_eq!(entry.arguments[word], "function");
        assert_eq!(entry.native_name, "describe_function_metadata");
    }

    #[test]
    fn diagnostics_help_exposes_only_public_schema() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let family = json!({"topic":"help","subject":"action_behavior"});
        let short = fixture_diagnostics_help(&catalog, &family);
        assert_eq!(short["owner"], "ghidra");
        assert_eq!(short["operations"], json!(["get_high_level_behavior_view"]));
        let query = json!({"topic":"help","subject":"action_behavior",
            "operation":"get_high_level_behavior_view"});
        let help = fixture_diagnostics_help(&catalog, &query);
        assert_eq!(
            help["input_schema"]["required"],
            json!(["project_id", "program"])
        );
        assert_eq!(help["operation_id"], "decompile_function");
        assert_fixture_diagnostics_route(&catalog, &query);
    }

    fn assert_fixture_diagnostics_route(catalog: &Catalog, query: &Value) {
        let diagnostics = catalog.get("diagnostics").unwrap();
        let (route, args) = diagnostics
            .route(query.as_object().unwrap().clone())
            .unwrap();
        assert!(route.is_empty());
        assert_eq!(args["operation"], "get_high_level_behavior_view");
    }

    #[test]
    fn native_decompiler_and_emulator_have_separate_tool_effects() {
        let emulator = fixture_emulator_descriptor();
        let refresh = fixture_refresh_descriptor();
        let catalog = Catalog::new(vec![decompile_tool(), emulator, refresh]).unwrap();
        assert!(catalog.get("action_behavior").is_some());
        assert!(catalog.get("action_emulation").is_some());
        assert!(catalog.get("emulate_function").is_none());
        assert_fixture_tool_effects(&catalog);
    }

    fn fixture_emulator_descriptor() -> Tool {
        native_tool(
            "emulate_function",
            "emulation",
            json!({
                "project_id":{"type":"string"},"program":{"type":"string"},
                "address":{"type":"string"},"registers":{"anyOf":[{"type":"object"},{"type":"string"}]},
                "memory":{"type":"array"}
            }),
            json!(["project_id", "program", "address", "registers", "memory"]),
        )
    }

    fn fixture_refresh_descriptor() -> Tool {
        native_tool(
            "force_decompile",
            "function",
            json!({
                "project_id":{"type":"string"},"program":{"type":"string"},
                "address":{"type":"string"}
            }),
            json!(["project_id", "program", "address"]),
        )
    }

    fn assert_fixture_tool_effects(catalog: &Catalog) {
        let query = json!({"topic":"help","subject":"action_emulation",
            "operation":"emulate_action"});
        let help = fixture_diagnostics_help(catalog, &query);
        assert_eq!(help["effect"], "isolated_emulation");
        assert_eq!(help["operation_id"], "emulate_function");
        assert_fixture_other_tool_effects(catalog);
    }

    fn assert_fixture_other_tool_effects(catalog: &Catalog) {
        let refresh = json!({"topic":"help","subject":"action_behavior",
            "operation":"refresh_high_level_behavior_view"});
        let help = fixture_diagnostics_help(catalog, &refresh);
        assert_eq!(help["effect"], "cache_refresh");
        let c = json!({"topic":"help","subject":"action_behavior",
            "operation":"get_high_level_behavior_view"});
        assert_eq!(
            catalog
                .local("diagnostics", c.as_object().unwrap())
                .unwrap()
                .unwrap()["effect"],
            "read_only"
        );
    }

    #[test]
    fn native_structure_type_alias_is_not_a_second_public_write() {
        let canonical = fixture_canonical_structure_descriptor();
        let alias = native_tool("modify_struct_field_type", "datatype", json!({}), json!([]));
        let catalog = Catalog::new(vec![canonical, alias]).unwrap();
        assert!(catalog.get("modify_struct_field_type").is_none());
        let entry = catalog.get("type_edit").unwrap();
        let operation = families::operation("modify_struct_field", VocabularyMode::Command);
        let input = json!({"operation":operation,"project_id":"p","program":"a.elf",
            "struct_name":"Header","field_name":"type","new_type":"uint32_t"});
        let (name, args) = entry.route(input.as_object().unwrap().clone()).unwrap();
        assert_eq!(name, "modify_struct_field");
        assert_eq!(args["new_type"], "uint32_t");
        assert!(!args.contains_key("new_name"));
    }

    fn fixture_canonical_structure_descriptor() -> Tool {
        native_tool(
            "modify_struct_field",
            "datatype",
            json!({
                "project_id":{"type":"string"},"program":{"type":"string"},
                "struct_name":{"type":"string"},"field_name":{"type":"string"},
                "new_type":{"type":"string"},"new_name":{"type":"string"}
            }),
            json!(["project_id", "program", "struct_name"]),
        )
    }

    #[test]
    fn project_diagnostics_explain_and_forward_the_required_id() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let entry = catalog.get("diagnostics").unwrap();
        let hint = &entry.tool.input_schema["properties"]["project_id"]["description"];
        let topics = [
            "health",
            "connection",
            "version",
            "storage",
            "project_state",
        ];
        for topic in topics {
            assert!(hint.as_str().unwrap().contains(topic));
            let mut args = Arguments::from_iter([("topic".into(), json!(topic))]);
            assert_invalid_project_ids(entry, args.clone());
            args.insert("project_id".into(), json!("ghp_example"));
            let (_, forwarded) = entry.route(args).unwrap();
            assert_eq!(json!(forwarded), json!({"project_id":"ghp_example"}));
        }
    }

    fn assert_invalid_project_ids(entry: &CatalogEntry, mut args: Arguments) {
        let missing = entry.route(args.clone()).unwrap_err();
        assert!(missing.message.contains("project_id"));
        for id in [json!(" "), json!(7), json!("x".repeat(513))] {
            args.insert("project_id".into(), id);
            let err = entry.route(args.clone()).unwrap_err();
            assert_eq!(err.message, missing.message);
        }
    }

    #[test]
    fn diagnostics_topics_require_scoped_bounded_inputs() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let invalid = [
            json!({"topic":"run","subject":"list_actions"}),
            json!({"topic":"help","subject":"run_script_inline"}),
            json!({"topic":"search","subject":""}),
            json!({"topic":"search","subject":"action","limit":101}),
            json!({"topic":"capabilities","subject":"list_actions"}),
            json!({"topic":"check","subject":",,,"}),
        ];
        for args in invalid {
            assert!(
                catalog
                    .local("diagnostics", args.as_object().unwrap())
                    .unwrap()
                    .is_err()
            );
        }
    }

    #[test]
    fn required_program_description_never_invites_omission() {
        let tool = native_tool(
            "get_function_signature",
            "listing",
            json!({
                "project_id":{"type":"string"},
                "program":{"type":"string","description":"omit to use the active program"}
            }),
            json!(["project_id", "program"]),
        );
        let catalog = Catalog::new(vec![tool]).unwrap();
        let variant = families::operation("get_function_signature", VocabularyMode::Command);
        let args = json!({"topic":"help","subject":"action_read","operation":variant});
        let help = fixture_diagnostics_help(&catalog, &args);
        let description = help["input_schema"]["properties"]["program"]["description"]
            .as_str()
            .unwrap();
        assert!(description.contains("required"));
        assert!(!description.contains("omit"));
    }

    #[test]
    fn optional_program_description_is_not_rewritten() {
        let tool = native_tool(
            "get_function_signature",
            "listing",
            json!({
                "project_id":{"type":"string"},
                "program":{"type":"string","description":"omit to use the active program"}
            }),
            json!(["project_id"]),
        );
        let catalog = Catalog::new(vec![tool]).unwrap();
        let variant = families::operation("get_function_signature", VocabularyMode::Command);
        let args = json!({"topic":"help","subject":"action_read","operation":variant});
        let help = fixture_diagnostics_help(&catalog, &args);
        assert_eq!(
            help["input_schema"]["properties"]["program"]["description"],
            "omit to use the active program"
        );
    }

    #[test]
    fn stale_direct_script_capabilities_are_never_published() {
        let names = [
            "start_script_job",
            "run_ghidra_script",
            "run_script_inline",
            "run_analysis_script",
            "run_analysis_script_inline",
        ];
        let tools = names
            .iter()
            .map(|name| native_tool(name, "jobs", json!({}), json!([])))
            .collect();
        let catalog = Catalog::new(tools).unwrap();
        assert_eq!(catalog.tools().len(), 3);
        assert!(catalog.get("start_managed_script_job").is_some());
        for name in names {
            assert!(catalog.get(name).is_none());
        }
    }

    #[test]
    fn both_vocabulary_modes_share_native_operation_ids_without_double_publication() {
        let mut native = vec![decompile_tool()];
        native.extend(call_link_tools());
        let command = Catalog::with_mode(native.clone(), VocabularyMode::Command).unwrap();
        let standard = Catalog::with_mode(native, VocabularyMode::Standard).unwrap();
        assert!(command.get("action_behavior").is_some());
        assert!(command.get("function_behavior").is_none());
        assert!(standard.get("function_behavior").is_some());
        assert!(standard.get("action_behavior").is_none());
        assert_eq!(command.tools().len(), standard.tools().len());
        assert!(
            standard
                .get("function_behavior")
                .unwrap()
                .variants
                .is_some()
        );
        assert_standard_fixture_route(&standard);
    }

    fn assert_standard_fixture_route(standard: &Catalog) {
        let entry = standard.get("query_function_calls").unwrap();
        let args = json!({"project_id":"p","program":"a.elf","direction":"outbound",
            "function":"0x1000"});
        let (name, routed) = entry.route(args.as_object().unwrap().clone()).unwrap();
        assert_eq!(name, "get_function_callees");
        assert_eq!(routed["name"], "0x1000");
    }

    #[test]
    fn standard_mode_preserves_user_bytes_and_native_results() {
        let data = json!({"function_name":"f", "decompiled_code":"const char *function = \"action\";",
            "data":{"function":"unaltered","action":"also unaltered"}});
        assert_eq!(
            adapt_result_for(data.clone(), VocabularyMode::Standard).unwrap(),
            data
        );
        let converted = adapt_result_for(data, VocabularyMode::Command).unwrap();
        assert_eq!(converted["action_name"], "f");
        assert_eq!(converted["behavior"], "const char *function = \"action\";");
        assert_eq!(converted["data"]["action"], "also unaltered");
    }

    #[test]
    fn unreviewed_native_methods_are_never_auto_published() {
        let known = decompile_tool();
        let extra = native_tool(
            "new_unreviewed_native_method",
            "analysis",
            json!({}),
            json!([]),
        );
        let catalog = Catalog::new(vec![known, extra]).unwrap();
        assert!(catalog.get("new_unreviewed_native_method").is_none());
        assert!(catalog.get("action_behavior").is_some());
        assert_eq!(catalog.tools().len(), 3);
    }

    #[test]
    fn partial_function_query_catalog_is_rejected_without_legacy_fallback() {
        let a = native_tool("list_functions", "function", json!({}), json!([]));
        let b = native_tool("search_functions", "function", json!({}), json!([]));
        assert!(Catalog::new(vec![a, b]).is_err());
    }

    #[test]
    fn private_script_catalog_is_not_healthy() {
        let retired = native_tool("run_script_inline", "jobs", json!({}), json!([]));
        assert!(Catalog::new(vec![retired]).is_err());
    }
}
