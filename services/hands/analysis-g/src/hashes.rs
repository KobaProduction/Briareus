//! Bounded function fingerprint queries, separate from mutation and cross-project matching.
use crate::vocabulary::VocabularyMode;
use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};

type Arguments = Map<String, Value>;
pub const ROUTE_ID: &str = "typed_function_hashes";
const SOURCES: &[&str] = &["get_function_hash", "get_bulk_function_hashes"];

#[cfg(test)]
pub fn is_native_source(name: &str) -> bool {
    SOURCES.contains(&name)
}

pub fn any_source_present(names: &[String]) -> bool {
    SOURCES
        .iter()
        .any(|name| names.iter().any(|value| value == name))
}

pub fn source_ready(names: &[String]) -> bool {
    SOURCES
        .iter()
        .all(|name| names.iter().any(|value| value == name))
}

pub fn public_name(mode: VocabularyMode) -> &'static str {
    match mode {
        VocabularyMode::Command => "query_action_hashes",
        VocabularyMode::Standard => "query_function_hashes",
    }
}

pub fn tool(mode: VocabularyMode) -> Tool {
    let target = if mode == VocabularyMode::Command {
        "action"
    } else {
        "function"
    };
    Tool::new(public_name(mode), "Exact function hash or bounded inventory of normalized function fingerprints.",
        json!({"type":"object", "additionalProperties":false,
            "required":["kind","project_id","program"],
            "properties":{
                "kind":{"type":"string","enum":["single","bulk"]},
                "project_id":{"type":"string"}, "program":{"type":"string"},
                (target):{"type":"string","description":"Exact space-qualified native function address"},
                "filter":{"type":"string"},
                "limit":{"type":"integer","minimum":1,"maximum":1000,"default":100},
                "offset":{"type":"integer","minimum":0,"maximum":1000000,"default":0}
            }
        }).as_object().unwrap().clone())
}

fn reject() -> ErrorData {
    ErrorData::invalid_params("Invalid function hash query; inspect help", None)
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

fn bounded_number(args: &mut Arguments, key: &str, max: u64) -> Result<Option<Value>, ErrorData> {
    let Some(value) = args.remove(key) else {
        return Ok(None);
    };
    let Some(number) = value.as_u64() else {
        return Err(reject());
    };
    if number > max || (key == "limit" && number == 0) {
        return Err(reject());
    }
    Ok(Some(value))
}

fn project_common(args: &mut Arguments, native: &mut Arguments) -> Result<(), ErrorData> {
    for key in ["project_id", "program"] {
        native.insert(key.into(), required_text(args, key)?);
    }
    Ok(())
}

fn project_single(
    mode: VocabularyMode,
    args: &mut Arguments,
    native: &mut Arguments,
) -> Result<(), ErrorData> {
    let key = if mode == VocabularyMode::Command {
        "action"
    } else {
        "function"
    };
    native.insert("address".into(), required_text(args, key)?);
    Ok(())
}

fn project_bulk(args: &mut Arguments, native: &mut Arguments) -> Result<(), ErrorData> {
    let filter = args.remove("filter").unwrap_or(json!(""));
    if filter.as_str().is_none_or(|text| text.len() > 2048) {
        return Err(reject());
    }
    native.insert("filter".into(), filter);
    for (key, max) in [("limit", 1000), ("offset", 1000000)] {
        if let Some(value) = bounded_number(args, key, max)? {
            native.insert(key.into(), value);
        }
    }
    Ok(())
}

/// One bounded native read, never automatically expands into N individual tool calls.
pub fn route(mode: VocabularyMode, mut args: Arguments) -> Result<(String, Arguments), ErrorData> {
    let kind = required_text(&mut args, "kind")?;
    let mut native = Arguments::new();
    project_common(&mut args, &mut native)?;
    let method = match kind.as_str() {
        Some("single") => {
            project_single(mode, &mut args, &mut native)?;
            "get_function_hash"
        }
        Some("bulk") => {
            project_bulk(&mut args, &mut native)?;
            "get_bulk_function_hashes"
        }
        _ => return Err(reject()),
    };
    if !args.is_empty() {
        return Err(reject());
    }
    Ok((method.into(), native))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_hashes_are_one_native_bounded_request() {
        let args = json!({"kind":"bulk","project_id":"alpha","program":"a.elf","limit":42});
        let (name, native) =
            route(VocabularyMode::Command, args.as_object().unwrap().clone()).unwrap();
        assert_eq!(name, "get_bulk_function_hashes");
        assert_eq!(native["limit"], 42);
        assert_eq!(native["filter"], "");
    }
}
