//! Two distinct bounded native read families: function call links and address references.
//! Different evidence types intentionally remain separate operations.
use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};

use crate::vocabulary::VocabularyMode;

type Arguments = Map<String, Value>;
pub const ACTION_ROUTE: &str = "typed_function_call_links";
pub const REFERENCE_ROUTE: &str = "typed_address_references";
const CALL_SOURCES: &[&str] = &["get_function_callers", "get_function_callees"];
const XREF_SOURCES: &[&str] = &["get_xrefs_to", "get_xrefs_from"];

#[cfg(test)]
pub fn is_native_source(name: &str) -> bool {
    CALL_SOURCES.contains(&name) || XREF_SOURCES.contains(&name)
}

pub fn source_ready(names: &[String], call: bool) -> bool {
    let source = if call { CALL_SOURCES } else { XREF_SOURCES };
    source
        .iter()
        .all(|route| names.iter().any(|name| name == route))
}

pub fn any_source_present(names: &[String], call: bool) -> bool {
    let source = if call { CALL_SOURCES } else { XREF_SOURCES };
    source
        .iter()
        .any(|route| names.iter().any(|name| name == route))
}

pub fn public_name(mode: VocabularyMode, call: bool) -> &'static str {
    match (mode, call) {
        (VocabularyMode::Command, true) => "query_action_links",
        (VocabularyMode::Standard, true) => "query_function_calls",
        (VocabularyMode::Command, false) => "query_references",
        (VocabularyMode::Standard, false) => "query_references",
    }
}

pub fn tool(mode: VocabularyMode, call: bool) -> Tool {
    let description = if call {
        "Bounded incoming/outgoing function call links; preserves native static call evidence."
    } else {
        "Bounded incoming/outgoing address cross-references; not a function call graph."
    };
    Tool::new(
        public_name(mode, call),
        description,
        schema(mode, call).as_object().unwrap().clone(),
    )
}

fn schema(mode: VocabularyMode, call: bool) -> Value {
    let mut props = json!({
        "project_id":{"type":"string"}, "program":{"type":"string"},
        "direction":{"type":"string", "enum":["inbound", "outbound"]},
        "limit":{"type":"integer", "minimum":1, "maximum":1000, "default":100},
        "offset":{"type":"integer", "minimum":0, "maximum":1000000, "default":0}
    });
    let selector = if call {
        if mode == VocabularyMode::Command {
            "action"
        } else {
            "function"
        }
    } else {
        "address"
    };
    props[selector] = json!({"type":"string","description":"Exact function/address selector"});
    json!({"type":"object", "additionalProperties":false,
        "required":["project_id","program","direction",selector], "properties":props})
}

fn reject() -> ErrorData {
    ErrorData::invalid_params("Invalid bounded call/reference query; inspect help", None)
}

fn selector(mode: VocabularyMode, call: bool) -> &'static str {
    if !call {
        return "address";
    }
    match mode {
        VocabularyMode::Command => "action",
        VocabularyMode::Standard => "function",
    }
}

fn required_text(args: &mut Arguments, name: &str) -> Result<Value, ErrorData> {
    let value = args.remove(name).ok_or_else(reject)?;
    if !value
        .as_str()
        .is_some_and(|text| !text.trim().is_empty() && text.len() <= 512)
    {
        return Err(reject());
    }
    Ok(value)
}

fn limit(args: &mut Arguments, native: &mut Arguments, name: &str) -> Result<(), ErrorData> {
    let Some(value) = args.remove(name) else {
        return Ok(());
    };
    let number = value.as_u64().ok_or_else(reject)?;
    let accepted = if name == "limit" {
        (1..=1000).contains(&number)
    } else {
        number <= 1000000
    };
    if !accepted {
        return Err(reject());
    }
    native.insert(name.into(), value);
    Ok(())
}

/// The two routes have identical native argument sets, but distinct output semantics.
pub fn route(
    mode: VocabularyMode,
    call: bool,
    mut args: Arguments,
) -> Result<(String, Arguments), ErrorData> {
    let direction = args.remove("direction").ok_or_else(reject)?;
    let native_name = match (call, direction.as_str()) {
        (true, Some("inbound")) => "get_function_callers",
        (true, Some("outbound")) => "get_function_callees",
        (false, Some("inbound")) => "get_xrefs_to",
        (false, Some("outbound")) => "get_xrefs_from",
        _ => return Err(reject()),
    };
    Ok((native_name.into(), reference_arguments(mode, call, args)?))
}

fn reference_arguments(
    mode: VocabularyMode,
    call: bool,
    mut args: Arguments,
) -> Result<Arguments, ErrorData> {
    let mut native = Arguments::new();
    for key in ["project_id", "program"] {
        native.insert(key.into(), required_text(&mut args, key)?);
    }
    let target = required_text(&mut args, selector(mode, call))?;
    native.insert(if call { "name" } else { "address" }.into(), target);
    for key in ["limit", "offset"] {
        limit(&mut args, &mut native, key)?;
    }
    if !args.is_empty() {
        return Err(reject());
    }
    Ok(native)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_route(call: bool, input: &Value) -> Result<(String, Arguments), ErrorData> {
        route(
            VocabularyMode::Command,
            call,
            input.as_object().unwrap().clone(),
        )
    }

    #[test]
    fn directional_links_keep_function_and_address_semantics_separate() {
        let call = json!({"project_id":"alpha","program":"a.elf","direction":"inbound",
            "action":"main"});
        let reference = json!({"project_id":"alpha","program":"a.elf","direction":"outbound",
            "address":"mem:1000"});
        assert_eq!(
            fixture_route(true, &call).unwrap().0,
            "get_function_callers"
        );
        let (_, args) = fixture_route(false, &reference).unwrap();
        assert_eq!(args["address"], "mem:1000");
        assert!(fixture_route(true, &reference).is_err());
    }
}
