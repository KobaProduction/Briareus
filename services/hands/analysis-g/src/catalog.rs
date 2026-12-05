//! Semantic projection of the Ghidra MCP catalog. No Java descriptors here.
use std::{collections::BTreeMap, sync::Arc};

use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};

use crate::vocabulary;

type Arguments = Map<String, Value>;

#[derive(Clone)]
pub struct Entry {
    pub tool: Tool,
    pub native_name: String,
    pub group: Option<String>,
    arguments: BTreeMap<String, String>,
}

impl Entry {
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
pub struct Catalog(Arc<BTreeMap<String, Entry>>);

fn invalid() -> ErrorData {
    ErrorData::internal_error(
        "Invalid Ghidra MCP catalog or ambiguous semantic mapping",
        None,
    )
}

impl Catalog {
    pub fn new(tools: Vec<Tool>) -> Result<Self, ErrorData> {
        if tools.is_empty() || tools.len() > 1024 {
            return Err(invalid());
        }
        let mut entries = BTreeMap::new();
        for mut tool in tools {
            let native_name = tool.name.to_string();
            if native_name.is_empty()
                || native_name.len() > 128
                || !native_name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(invalid());
            }
            // Only Java-derived operations receive semantic transformation.
            // Managed projects/jobs and transfers keep their existing contracts.
            let group = tool
                .meta
                .as_ref()
                .and_then(|m| m.0.get("briareus"))
                .and_then(|v| v.get("native_group"))
                .and_then(Value::as_str)
                .map(vocabulary::group_name);
            let semantic = group.is_some();
            let public = if semantic {
                vocabulary::tool_name(&native_name)
            } else {
                native_name.clone()
            };
            let mut schema = (*tool.input_schema).clone();
            let mut properties = Arguments::new();
            let mut arguments = BTreeMap::new();
            let original = schema
                .remove("properties")
                .and_then(|v| v.as_object().cloned())
                .ok_or_else(invalid)?;
            for (name, value) in original {
                if semantic && name == "address" && vocabulary::collapsed_selector(&native_name) {
                    continue;
                }
                let public_arg = if semantic {
                    vocabulary::argument_name(&native_name, &name)
                } else {
                    name.clone()
                };
                if arguments.insert(public_arg.clone(), name).is_some() {
                    return Err(invalid());
                }
                properties.insert(public_arg, value);
            }
            let mut required = Vec::new();
            if let Some(values) = schema.get("required").and_then(Value::as_array) {
                for value in values {
                    let name = value.as_str().ok_or_else(invalid)?;
                    if let Some((public_arg, _)) =
                        arguments.iter().find(|(_, native)| native.as_str() == name)
                    {
                        required.push(public_arg.clone());
                    } else if !(semantic
                        && name == "address"
                        && vocabulary::collapsed_selector(&native_name))
                    {
                        return Err(invalid());
                    }
                }
            }
            if semantic
                && vocabulary::collapsed_selector(&native_name)
                && !required.iter().any(|a| a == "action")
            {
                if !arguments.contains_key("action") {
                    return Err(invalid());
                }
                required.push("action".into());
            }
            schema.insert("properties".into(), Value::Object(properties));
            schema.insert("required".into(), json!(required));
            tool.name = public.clone().into();
            tool.input_schema = Arc::new(schema);
            tool.meta = None;
            if entries
                .insert(
                    public,
                    Entry {
                        tool,
                        native_name,
                        group,
                        arguments,
                    },
                )
                .is_some()
            {
                return Err(invalid());
            }
        }
        // This is vocabulary documentation, not a second operational service.
        let vocabulary = Tool::new(
            "get_analysis_vocabulary",
            "Return the public Analyzer-G vocabulary.",
            Map::from_iter([
                ("type".into(), json!("object")),
                ("properties".into(), json!({})),
                ("required".into(), json!([])),
                ("additionalProperties".into(), json!(false)),
            ]),
        );
        if entries.contains_key("get_analysis_vocabulary") {
            return Err(invalid());
        }
        entries.insert(
            "get_analysis_vocabulary".into(),
            Entry {
                tool: vocabulary,
                native_name: String::new(),
                group: None,
                arguments: BTreeMap::new(),
            },
        );
        Ok(Self(Arc::new(entries)))
    }
    pub fn get(&self, name: &str) -> Option<&Entry> {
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
    pub fn local(&self, name: &str, args: &Arguments) -> Option<Result<Value, ErrorData>> {
        let bad = || ErrorData::invalid_params("Invalid catalog query", None);
        Some(match name {
            "get_analysis_vocabulary" if args.is_empty() => Ok(vocabulary::vocabulary()),
            "get_analysis_vocabulary" => Err(bad()),
            "list_tool_groups" if args.is_empty() => Ok(self.groups()),
            "list_tool_groups" => Err(bad()),
            "load_tool_group" => (|| {
                let name = args.get("group").and_then(Value::as_str).ok_or_else(bad)?;
                let groups = self.groups();
                let all = groups["groups"].as_array().ok_or_else(invalid)?;
                if name == "all" {
                    return Ok(
                        json!({"loaded":"all","new_tools":0,"new_tool_names":[],"total_loaded":groups["total_tools"]}),
                    );
                }
                let group = all
                    .iter()
                    .find(|g| g["group"].as_str() == Some(name))
                    .ok_or_else(bad)?;
                Ok(
                    json!({"message":"Group is already loaded","tools":group["tools"],"loaded_groups":all.iter().filter_map(|g|g["group"].as_str()).collect::<Vec<_>>() }),
                )
            })(),
            "check_tools" => (|| {
                let names: Vec<_> = args
                    .get("tools")
                    .and_then(Value::as_str)
                    .ok_or_else(bad)?
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let count = names.iter().filter(|name| self.get(name).is_some()).count();
                let results:Arguments=names.iter().map(|name|((*name).into(),json!({"status":if self.get(name).is_some(){"callable"}else{"not_found"}}))).collect();
                Ok(json!({"results":results,"summary":format!("{count}/{} callable",names.len())}))
            })(),
            "search_tools" => (|| {
                let query = args.get("query").and_then(Value::as_str).ok_or_else(bad)?;
                let limit = match args.get("limit") {
                    None => 15,
                    Some(v) => v.as_u64().ok_or_else(bad)?.clamp(1, 100) as usize,
                };
                let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
                let matches:Vec<_>=self.0.values().filter(|e|{
                    let text=format!("{} {}",e.tool.name,e.tool.description.as_deref().unwrap_or_default()).to_lowercase();
                    words.iter().all(|w|text.contains(w))
                }).map(|e|json!({"name":e.tool.name,"status":"callable","description":e.tool.description})).collect();
                let count = matches.len();
                let returned: Vec<_> = matches.into_iter().take(limit).collect();
                Ok(
                    json!({"query":query,"match_count":count,"returned":returned.len(),"matches":returned}),
                )
            })(),
            _ => return None,
        })
    }
}

/// Preserve payloads (source, bytes, comments, job output) verbatim.
pub fn adapt_result(value: Value) -> Result<Value, ErrorData> {
    match value {
        Value::Object(object) => {
            let mut mapped = Arguments::new();
            for (key, value) in object {
                let key = vocabulary::result_key(&key);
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
                    return Err(invalid());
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use rmcp::model::MetaObject;

    pub(crate) fn native_tool(name: &str, group: &str, properties: Value, required: Value) -> Tool {
        let mut tool = Tool::new(name.to_owned(), "Native Ghidra operation",
            json!({"type":"object","properties":properties,"required":required,"additionalProperties":false}).as_object().unwrap().clone());
        let mut meta = MetaObject::new();
        meta.0
            .insert("briareus".into(), json!({"native_group":group}));
        tool.meta = Some(meta);
        tool
    }

    #[test]
    fn projection_keeps_exact_arguments_and_opaque_results() {
        let t = native_tool(
            "decompile_function",
            "function",
            json!({"address":{"type":"string","default":""},"functions":{"type":"string","default":""},"program":{"type":"string"},"project_id":{"type":"string"},"timeout":{"type":"integer","default":60}}),
            json!(["project_id", "program"]),
        );
        let c = Catalog::new(vec![t]).unwrap();
        let e = c.get("get_high_level_behavior_view").unwrap();
        assert_eq!(e.tool.input_schema["properties"]["timeout"]["default"], 60);
        assert!(e.tool.input_schema["properties"].get("address").is_none());
        assert_eq!(
            e.tool.input_schema["required"],
            json!(["project_id", "program"])
        );
        assert_eq!(e.translate(json!({"project_id":"ghp_example","program":"sample","actions":"one,two","timeout":30}).as_object().unwrap().clone()).unwrap(),
            json!({"project_id":"ghp_example","program":"sample","functions":"one,two","timeout":30}).as_object().unwrap().clone());
        assert!(
            e.translate(json!({"functions":"f"}).as_object().unwrap().clone())
                .is_err()
        );
        assert_eq!(adapt_result(json!({"functions":[{"function_name":"f","decompiled_code":"int function(void) { return 1; }","data":{"function":"literal"}}]})).unwrap(),
            json!({"actions":[{"action_name":"f","behavior":"int function(void) { return 1; }","data":{"function":"literal"}}]}));
        assert!(adapt_result(json!({"function":"a","action":"b"})).is_err());
        assert!(c.get("decompile_function").is_none());
    }

    #[test]
    fn projection_rejects_collisions_and_requires_one_selector() {
        let t = native_tool(
            "get_function_callers",
            "function",
            json!({"name":{"type":"string"},"address":{"type":"string"},"project_id":{"type":"string"},"program":{"type":"string"}}),
            json!(["project_id", "program"]),
        );
        let c = Catalog::new(vec![t.clone()]).unwrap();
        let e = c.get("get_inbound_action_links").unwrap();
        assert!(
            e.tool.input_schema["required"]
                .as_array()
                .unwrap()
                .contains(&json!("action"))
        );
        assert!(
            e.translate(json!({"address":"0010"}).as_object().unwrap().clone())
                .is_err()
        );
        assert!(e.translate(json!({}).as_object().unwrap().clone()).is_err());
        assert_eq!(
            e.translate(json!({"action":"0010"}).as_object().unwrap().clone())
                .unwrap()["name"],
            "0010"
        );
        assert!(Catalog::new(vec![t.clone(), t]).is_err());
        assert_eq!(c.groups()["groups"][0]["group"], "actions");
    }
}
