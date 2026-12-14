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
}

#[derive(Clone)]
pub struct Catalog(Arc<BTreeMap<String, CatalogEntry>>);

fn invalid() -> ErrorData {
    ErrorData::internal_error(
        "Invalid Ghidra MCP catalog or ambiguous semantic mapping",
        None,
    )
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

fn valid_native_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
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

fn vocabulary_tool() -> Tool {
    Tool::new(
        "get_analysis_vocabulary",
        "Return the public Analyzer-G vocabulary.",
        Map::from_iter([
            ("type".into(), json!("object")),
            ("properties".into(), json!({})),
            ("required".into(), json!([])),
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
            if private_script_operation(tool.name.as_ref()) {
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
        Self::insert_vocabulary(&mut entries)?;
        Ok(Self(Arc::new(entries)))
    }

    fn insert_vocabulary(entries: &mut BTreeMap<String, CatalogEntry>) -> Result<(), ErrorData> {
        let name = "get_analysis_vocabulary";
        if entries.contains_key(name) {
            return Err(invalid());
        }
        entries.insert(
            name.into(),
            CatalogEntry {
                tool: vocabulary_tool(),
                native_name: String::new(),
                group: None,
                arguments: BTreeMap::new(),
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

    fn require_empty_query(arguments: &Arguments) -> Result<(), ErrorData> {
        if arguments.is_empty() {
            Ok(())
        } else {
            Err(Self::catalog_query_error())
        }
    }

    fn load_group(&self, arguments: &Arguments) -> Result<Value, ErrorData> {
        let group = arguments
            .get("group")
            .and_then(Value::as_str)
            .ok_or_else(Self::catalog_query_error)?;
        self.group_status(group)
    }

    fn group_status(&self, name: &str) -> Result<Value, ErrorData> {
        let groups = self.groups();
        let all = groups["groups"].as_array().ok_or_else(invalid)?;
        if name == "all" {
            return Ok(
                json!({"loaded":"all","new_tools":0,"new_tool_names":[],"total_loaded":groups["total_tools"]}),
            );
        }
        let selected = all
            .iter()
            .find(|item| item["group"].as_str() == Some(name))
            .ok_or_else(Self::catalog_query_error)?;
        let loaded: Vec<_> = all
            .iter()
            .filter_map(|item| item["group"].as_str())
            .collect();
        Ok(
            json!({"message":"Group is already loaded","tools":selected["tools"],"loaded_groups":loaded}),
        )
    }

    fn requested_tool_names(arguments: &Arguments) -> Result<Vec<&str>, ErrorData> {
        let raw = arguments
            .get("tools")
            .and_then(Value::as_str)
            .ok_or_else(Self::catalog_query_error)?;
        Ok(raw
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect())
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
        let query = arguments
            .get("query")
            .and_then(Value::as_str)
            .ok_or_else(Self::catalog_query_error)?;
        let limit = match arguments.get("limit") {
            None => 15,
            Some(value) => value
                .as_u64()
                .ok_or_else(Self::catalog_query_error)?
                .clamp(1, 100) as usize,
        };
        let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
        let matched = self.matching_tools(&words);
        let count = matched.len();
        let returned: Vec<_> = matched.into_iter().take(limit).collect();
        Ok(json!({"query":query,"match_count":count,"returned":returned.len(),"matches":returned}))
    }

    pub fn local(&self, name: &str, args: &Arguments) -> Option<Result<Value, ErrorData>> {
        match name {
            "get_analysis_vocabulary" => {
                Some(Self::require_empty_query(args).map(|()| vocabulary::vocabulary()))
            }
            "list_tool_groups" => Some(Self::require_empty_query(args).map(|()| self.groups())),
            "load_tool_group" => Some(self.load_group(args)),
            "check_tools" => Some(self.check_tools(args)),
            "search_tools" => Some(self.search_tools(args)),
            _ => None,
        }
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
        let args = json!({"action":"0010"}).as_object().unwrap().clone();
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
        assert!(
            catalog
                .local("get_analysis_vocabulary", &Arguments::new())
                .unwrap()
                .is_ok()
        );
        assert!(
            catalog
                .local("list_tool_groups", &Arguments::new())
                .unwrap()
                .is_ok()
        );
        assert!(catalog.local("unrecognized", &Arguments::new()).is_none());
    }

    #[test]
    fn catalog_tool_check_reports_present_and_absent_public_names() {
        let catalog = Catalog::new(vec![decompile_tool()]).unwrap();
        let arguments = json!({"tools":"get_high_level_behavior_view,unknown"});
        let result = catalog
            .local("check_tools", arguments.as_object().unwrap())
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
            .find(|tool| tool.name.as_ref() != "get_analysis_vocabulary")
            .unwrap()
            .name
            .to_string();
        let arguments = json!({"tools":format!("{known},{known},unknown")});
        let result = catalog
            .local("check_tools", arguments.as_object().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(result["summary"], "1/2 callable");
        assert_eq!(result["results"].as_object().unwrap().len(), 2);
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
