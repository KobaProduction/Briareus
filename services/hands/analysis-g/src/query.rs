//! Bounded, variant-typed public function queries routed to native Ghidra reads.
//! None of the query variants mutates a program or changes the active target.

use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};

use crate::vocabulary::VocabularyMode;

pub type Arguments = Map<String, Value>;
pub const ROUTE_ID: &str = "query_native_functions";
const SOURCES: &[&str] = &[
    "list_functions",
    "list_functions_enhanced",
    "search_functions",
    "search_functions_enhanced",
    "get_function_count",
];

#[cfg(test)]
pub fn is_native_source(name: &str) -> bool {
    SOURCES.contains(&name)
}

pub fn any_native_source_present(names: &[String]) -> bool {
    SOURCES
        .iter()
        .any(|source| names.iter().any(|name| name == source))
}

pub fn all_native_sources_present(names: &[String]) -> bool {
    SOURCES
        .iter()
        .all(|source| names.iter().any(|name| name == source))
}

pub fn public_name(mode: VocabularyMode) -> &'static str {
    match mode {
        VocabularyMode::Command => "query_actions",
        VocabularyMode::Standard => "query_functions",
    }
}

pub fn tool(mode: VocabularyMode) -> Tool {
    let mut schema = schema();
    if mode == VocabularyMode::Command {
        let properties = schema["properties"].as_object_mut().unwrap();
        for (old, new) in [
            ("is_thunk", "is_forwarder"),
            ("min_xrefs", "min_links"),
            ("max_xrefs", "max_links"),
        ] {
            let description = properties.remove(old).unwrap();
            properties.insert(new.into(), description);
        }
    }
    Tool::new(
        public_name(mode),
        "Bounded function listing, filtering and counting by exact project and program.",
        schema.as_object().unwrap().clone(),
    )
}

fn schema() -> Value {
    json!({
        "type":"object", "additionalProperties":false,
        "required":["kind","project_id","program"],
        "properties": schema_properties()
    })
}

fn schema_properties() -> Value {
    json!({
        "kind":{"type":"string","enum":["count","list","search","search_advanced"]},
        "project_id":{"type":"string","description":"Exact saved Ghidra project ID"},
        "program":{"type":"string","description":"Exact required program name"},
        "limit":{"type":"integer","minimum":1,"maximum":1000,"default":100},
        "offset":{"type":"integer","minimum":0,"maximum":1000000,"default":0},
        "name_pattern":{"type":"string"},
        "comment_pattern":{"type":"string"},
        "calling_convention":{"type":"string"},
        "sort_by":{"type":"string","description":"Native function sort selector"},
        "has_custom_name":{"type":"boolean"},
        "is_external":{"type":"boolean"},
        "is_thunk":{"type":"boolean"},
        "regex":{"type":"boolean"},
        "min_xrefs":{"type":"integer","minimum":0},
        "max_xrefs":{"type":"integer","minimum":0}
    })
}

#[derive(Clone, Copy)]
enum Kind {
    Count,
    List,
    Search,
    Advanced,
}

impl Kind {
    fn parse(value: Option<&Value>) -> Result<Self, ErrorData> {
        match value.and_then(Value::as_str) {
            Some("count") => Ok(Self::Count),
            Some("list") => Ok(Self::List),
            Some("search") => Ok(Self::Search),
            Some("search_advanced") => Ok(Self::Advanced),
            _ => Err(reject()),
        }
    }

    fn native(self) -> &'static str {
        match self {
            Self::Count => "get_function_count",
            Self::List => "list_functions_enhanced",
            Self::Search => "search_functions",
            Self::Advanced => "search_functions_enhanced",
        }
    }
}

fn reject() -> ErrorData {
    ErrorData::invalid_params(
        "Invalid typed function query; refresh Analyzer-G help",
        None,
    )
}

fn native_key(mode: VocabularyMode, key: &str) -> &str {
    match (mode, key) {
        (VocabularyMode::Command, "is_forwarder") => "is_thunk",
        (VocabularyMode::Command, "min_links") => "min_xrefs",
        (VocabularyMode::Command, "max_links") => "max_xrefs",
        _ => key,
    }
}

fn accepts(kind: Kind, key: &str) -> bool {
    match kind {
        Kind::Count => false,
        Kind::List => matches!(key, "limit" | "offset"),
        Kind::Search => matches!(key, "name_pattern" | "comment_pattern" | "limit" | "offset"),
        Kind::Advanced => accepts_advanced(key),
    }
}

fn accepts_advanced(key: &str) -> bool {
    matches!(
        key,
        "name_pattern"
            | "calling_convention"
            | "has_custom_name"
            | "is_external"
            | "is_thunk"
            | "regex"
            | "min_xrefs"
            | "max_xrefs"
            | "sort_by"
            | "limit"
            | "offset"
    )
}

fn valid(key: &str, value: &Value) -> bool {
    match key {
        "name_pattern" | "comment_pattern" | "calling_convention" | "sort_by" => {
            value.as_str().is_some_and(|text| text.len() <= 2048)
        }
        "has_custom_name" | "is_external" | "is_thunk" | "regex" => value.is_boolean(),
        "limit" => value.as_u64().is_some_and(|v| (1..=1000).contains(&v)),
        "offset" => value.as_u64().is_some_and(|v| v <= 1000000),
        "min_xrefs" | "max_xrefs" => value.as_u64().is_some(),
        _ => false,
    }
}

fn target(arguments: &mut Arguments, native: &mut Arguments) -> Result<(), ErrorData> {
    for key in ["project_id", "program"] {
        let value = arguments.remove(key).ok_or_else(reject)?;
        if !value
            .as_str()
            .is_some_and(|text| !text.trim().is_empty() && text.len() <= 512)
        {
            return Err(reject());
        }
        native.insert(key.into(), value);
    }
    Ok(())
}

/// Pick exactly one known native read and validate all variant-specific fields.
pub fn route(
    mode: VocabularyMode,
    mut arguments: Arguments,
) -> Result<(String, Arguments), ErrorData> {
    let kind = Kind::parse(arguments.remove("kind").as_ref())?;
    let mut native = Arguments::new();
    target(&mut arguments, &mut native)?;
    for (name, value) in arguments {
        let key = native_key(mode, &name);
        if !accepts(kind, key) || !valid(key, &value) || native.insert(key.into(), value).is_some()
        {
            return Err(reject());
        }
    }
    if let (Some(min), Some(max)) = (native.get("min_xrefs"), native.get("max_xrefs"))
        && min.as_u64() > max.as_u64()
    {
        return Err(reject());
    }
    Ok((kind.native().into(), native))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_variants_are_scoped_and_do_not_dispatch_unsupported_arguments() {
        let params = json!({"kind":"search_advanced","project_id":"p","program":"a.elf",
            "is_forwarder":false,"min_links":2,"limit":100});
        let (name, native) =
            route(VocabularyMode::Command, params.as_object().unwrap().clone()).unwrap();
        assert_eq!(name, "search_functions_enhanced");
        assert_eq!(native["is_thunk"], false);
        assert_eq!(native["min_xrefs"], 2);
        assert!(
            route(
                VocabularyMode::Command,
                json!({"kind":"count","project_id":"p",
            "program":"a.elf","limit":5})
                .as_object()
                .unwrap()
                .clone()
            )
            .is_err()
        );
    }
}
