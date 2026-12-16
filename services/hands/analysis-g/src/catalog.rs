//! Semantic projection of the Ghidra MCP catalog. No Java descriptors here.
use std::{collections::BTreeMap, sync::Arc};

use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};

use crate::vocabulary;

type Arguments = Map<String, Value>;

#[derive(Clone)]
pub struct CatalogEntry {
    pub tool: Tool,
    pub native_name: String,
    pub group: Option<String>,
    arguments: BTreeMap<String, String>,
}

impl CatalogEntry {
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
        if self.group.is_some()
            && vocabulary::collapsed_selector(&self.native_name)
            && native
                .get("name")
                .and_then(Value::as_str)
                .is_none_or(|name| name.trim().is_empty())
        {
            return Err(ErrorData::invalid_params("action is required", None));
        }
        Ok(native)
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
pub struct Catalog(Arc<BTreeMap<String, CatalogEntry>>);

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
    )
}

#[derive(Clone, Copy)]
enum DiagnosticTopic {
    Capabilities,
    Vocabulary,
    Search,
    Check,
    Help,
}

impl DiagnosticTopic {
    fn parse(arguments: &Arguments) -> Result<Self, ErrorData> {
        match arguments.get("topic").and_then(Value::as_str) {
            Some("capabilities") => Ok(Self::Capabilities),
            Some("vocabulary") => Ok(Self::Vocabulary),
            Some("search") => Ok(Self::Search),
            Some("check") => Ok(Self::Check),
            Some("help") => Ok(Self::Help),
            _ => Err(Catalog::catalog_query_error()),
        }
    }

    fn allowed_keys(self) -> &'static [&'static str] {
        match self {
            Self::Capabilities | Self::Vocabulary => &["topic"],
            Self::Search => &["topic", "subject", "limit"],
            Self::Check | Self::Help => &["topic", "subject"],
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
    fn new(tool: &Tool) -> Result<Self, ErrorData> {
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
            .map(vocabulary::group_name);
        Ok(Self {
            native_name,
            group,
            arguments: BTreeMap::new(),
        })
    }

    fn collapsed_selector(&self) -> bool {
        self.group.is_some() && vocabulary::collapsed_selector(&self.native_name)
    }

    fn public_name(&self) -> String {
        if self.group.is_some() {
            vocabulary::tool_name(&self.native_name)
        } else {
            self.native_name.clone()
        }
    }

    fn public_argument_name(&self, native: &str) -> Option<String> {
        if self.collapsed_selector() && native == "address" {
            return None;
        }
        Some(if self.group.is_some() {
            vocabulary::argument_name(&self.native_name, native)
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
        if self.collapsed_selector() && !required.iter().any(|name| name == "action") {
            if !self.arguments.contains_key("action") {
                return Err(invalid());
            }
            required.push("action".into());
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
            arguments: self.arguments,
        };
        Ok((name, entry))
    }
}

fn diagnostics_tool() -> Tool {
    Tool::new(
        "diagnostics",
        "Read-only catalog diagnostics. Topics: capabilities, vocabulary, help, search, check.",
        Map::from_iter([
            ("type".into(), json!("object")),
            (
                "properties".into(),
                json!({
                    "topic": {"type":"string", "enum":["capabilities","vocabulary","help","search","check"]},
                    "subject": {"type":"string", "description":"Exact tool name for help, query for search, comma-separated names for check"},
                    "limit": {"type":"integer", "minimum":1, "maximum":100, "description":"Search result cap; default 15"}
                }),
            ),
            ("required".into(), json!(["topic"])),
            ("additionalProperties".into(), json!(false)),
        ]),
    )
}

impl Catalog {
    pub fn new(tools: Vec<Tool>) -> Result<Self, ErrorData> {
        if tools.is_empty() || tools.len() > 1024 {
            return Err(invalid());
        }
        let mut entries = BTreeMap::new();
        for tool in tools {
            // A stale native catalog cannot resurrect direct script execution.
            if private_script_operation(tool.name.as_ref())
                || retired_local_discovery(tool.name.as_ref())
            {
                continue;
            }
            let (name, entry) = ToolProjection::new(&tool)?.project(tool)?;
            if entries.insert(name, entry).is_some() {
                return Err(invalid());
            }
        }
        if entries.is_empty() {
            return Err(invalid());
        }
        Self::insert_diagnostics(&mut entries)?;
        Ok(Self(Arc::new(entries)))
    }

    fn insert_diagnostics(entries: &mut BTreeMap<String, CatalogEntry>) -> Result<(), ErrorData> {
        let name = "diagnostics";
        if entries.contains_key(name) {
            return Err(invalid());
        }
        let arguments = ["topic", "subject", "limit"]
            .map(|name| (name.to_owned(), name.to_owned()))
            .into_iter()
            .collect();
        entries.insert(
            name.into(),
            CatalogEntry {
                tool: diagnostics_tool(),
                native_name: String::new(),
                group: None,
                arguments,
            },
        );
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&CatalogEntry> {
        self.0.get(name)
    }
    pub fn tools(&self) -> Vec<Tool> {
        self.0.values().map(|e| e.tool.clone()).collect()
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
                let text = format!("{} {description}", entry.tool.name).to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .map(|entry| {
                json!({
                    "name":entry.tool.name,
                    "status":"callable",
                    "description":entry.tool.description
                })
            })
            .collect()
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
        let name = Self::subject(arguments)?;
        if name.len() > 128 {
            return Err(Self::catalog_query_error());
        }
        let entry = self.get(name).ok_or_else(Self::catalog_query_error)?;
        let owner = if entry.native_name.is_empty() {
            "analysis-g"
        } else {
            "ghidra"
        };
        Ok(json!({
            "name":entry.tool.name,
            "description":entry.tool.description,
            "input_schema":entry.tool.input_schema.as_ref(),
            "owner":owner
        }))
    }

    fn diagnostics(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let topic = DiagnosticTopic::parse(arguments)?;
        Self::ensure_keys(arguments, topic.allowed_keys())?;
        match topic {
            DiagnosticTopic::Capabilities => Ok(self.groups()),
            DiagnosticTopic::Vocabulary => Ok(vocabulary::vocabulary()),
            DiagnosticTopic::Search => self.search_tools(arguments),
            DiagnosticTopic::Check => self.check_tools(arguments),
            DiagnosticTopic::Help => self.tool_help(arguments),
        }
    }

    pub fn local(&self, name: &str, args: &Arguments) -> Option<Result<Value, ErrorData>> {
        (name == "diagnostics").then(|| self.diagnostics(args))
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

fn project_result_object(object: Arguments) -> Result<Value, ErrorData> {
    let mut projected = Arguments::new();
    for (native_name, value) in object {
        let name = vocabulary::result_key(&native_name);
        let value = if opaque_result_field(&name) {
            value
        } else {
            adapt_result(value)?
        };
        if projected.insert(name, value).is_some() {
            return Err(invalid());
        }
    }
    Ok(Value::Object(projected))
}

/// Preserve opaque payloads verbatim while projecting known semantic keys.
pub fn adapt_result(value: Value) -> Result<Value, ErrorData> {
    match value {
        Value::Object(object) => project_result_object(object),
        Value::Array(values) => values
            .into_iter()
            .map(adapt_result)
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

    #[test]
    fn public_decompile_schema_preserves_required_arguments_and_defaults() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let entry = catalog.get("get_high_level_behavior_view").unwrap();
        assert_eq!(
            entry.tool.input_schema["properties"]["timeout"]["default"],
            60
        );
        assert!(
            entry.tool.input_schema["properties"]
                .get("address")
                .is_none()
        );
        assert_eq!(
            entry.tool.input_schema["required"],
            json!(["project_id", "program"])
        );
        assert!(catalog.get("decompile_function").is_none());
    }

    #[test]
    fn projected_arguments_recover_exact_native_parameters() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let entry = catalog.get("get_high_level_behavior_view").unwrap();
        let public = json!({
            "project_id":"ghp_example", "program":"sample", "actions":"one,two", "timeout":30
        });
        let native = json!({
            "project_id":"ghp_example", "program":"sample", "functions":"one,two", "timeout":30
        });
        assert_eq!(
            entry
                .translate(public.as_object().unwrap().clone())
                .unwrap(),
            native.as_object().unwrap().clone()
        );
        assert!(
            entry
                .translate(json!({"functions":"f"}).as_object().unwrap().clone())
                .is_err()
        );
    }

    #[test]
    fn mandatory_program_is_enforced_before_native_argument_translation() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let entry = catalog.get("get_high_level_behavior_view").unwrap();
        let invalid = [
            json!({"project_id":"p","actions":"one"}),
            json!({"project_id":"p","program":"","actions":"one"}),
            json!({"program":"main.elf","actions":"one"}),
        ];
        for args in invalid {
            assert!(entry.translate(args.as_object().unwrap().clone()).is_err());
        }
        let valid = json!({"project_id":"p","program":"main.elf","actions":"one"});
        assert!(entry.translate(valid.as_object().unwrap().clone()).is_ok());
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
        let catalog = Catalog::new(vec![callers_tool()]).unwrap();
        let entry = catalog.get("get_inbound_action_links").unwrap();
        assert!(
            entry.tool.input_schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("action"))
        );
        assert!(
            entry
                .translate(json!({"address":"0010"}).as_object().unwrap().clone())
                .is_err()
        );
        assert!(
            entry
                .translate(json!({}).as_object().unwrap().clone())
                .is_err()
        );
    }

    #[test]
    fn collapsed_selector_recovers_native_name_and_group() {
        let catalog = Catalog::new(vec![callers_tool()]).unwrap();
        let entry = catalog.get("get_inbound_action_links").unwrap();
        let args = json!({"action":"0010","project_id":"alpha","program":"a.elf"})
            .as_object()
            .unwrap()
            .clone();
        assert_eq!(entry.translate(args).unwrap()["name"], "0010");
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
        let arguments = json!({"topic":"check","subject":"get_high_level_behavior_view,unknown"});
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
            .find(|tool| tool.name.as_ref() != "diagnostics")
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
        ];
        let mut tools = vec![decompile_tool()];
        for name in names {
            tools.push(native_tool(name, "utility", json!({}), json!([])));
        }
        let catalog = Catalog::new(tools).unwrap();
        assert_eq!(catalog.tools().len(), 2);
        for name in names {
            assert!(catalog.get(name).is_none());
        }
    }

    #[test]
    fn diagnostics_help_exposes_only_public_schema() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let args = json!({"topic":"help","subject":"get_high_level_behavior_view"});
        let help = catalog
            .local("diagnostics", args.as_object().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(help["owner"], "ghidra");
        assert_eq!(
            help["input_schema"]["required"],
            json!(["project_id", "program"])
        );
        assert!(help.get("native_name").is_none());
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
            "list_functions",
            "listing",
            json!({
                "project_id":{"type":"string"},
                "program":{"type":"string","description":"omit to use the active program"}
            }),
            json!(["project_id", "program"]),
        );
        let catalog = Catalog::new(vec![tool]).unwrap();
        let schema = &catalog.get("list_actions").unwrap().tool.input_schema;
        let description = schema["properties"]["program"]["description"]
            .as_str()
            .unwrap();
        assert!(description.contains("required"));
        assert!(!description.contains("omit"));
        assert_eq!(schema["required"], json!(["project_id", "program"]));
    }

    #[test]
    fn optional_program_description_is_not_rewritten() {
        let tool = native_tool(
            "list_functions",
            "listing",
            json!({
                "project_id":{"type":"string"},
                "program":{"type":"string","description":"omit to use the active program"}
            }),
            json!(["project_id"]),
        );
        let catalog = Catalog::new(vec![tool]).unwrap();
        let schema = &catalog.get("list_actions").unwrap().tool.input_schema;
        assert_eq!(
            schema["properties"]["program"]["description"],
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
        assert_eq!(catalog.tools().len(), 2);
        assert!(catalog.get("start_script_job").is_some());
        for name in &names[1..] {
            assert!(catalog.get(name).is_none(), "{name} must remain private");
        }
    }

    #[test]
    fn private_script_catalog_is_not_healthy() {
        let retired = native_tool("run_script_inline", "jobs", json!({}), json!([]));
        assert!(Catalog::new(vec![retired]).is_err());
    }
}
