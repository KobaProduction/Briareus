//! Explicit semantic public families. Native names are internal capabilities,
//! never automatically visible MCP tools. The exhaustive mapping is reviewed
//! against the native inventory in the final acceptance matrix.
use std::collections::{BTreeMap, BTreeSet};

use rmcp::ErrorData;
use serde_json::{Map, Value, json};

use crate::vocabulary::{self, VocabularyMode};

const MAPPING: &str = include_str!("public-families.txt");
pub type Arguments = Map<String, Value>;

pub fn group(native: &str) -> Option<&'static str> {
    MAPPING.lines().find_map(|line| {
        let (name, group) = line.split_once(' ')?;
        (name == native).then_some(group)
    })
}

pub fn name(group: &str, mode: VocabularyMode) -> String {
    if mode == VocabularyMode::Standard {
        return group.into();
    }
    group
        .replace("function", "action")
        .replace("reference", "link")
        .replace("documentation", "description")
}

pub fn operation(native: &str, mode: VocabularyMode) -> String {
    vocabulary::tool_name_for(mode, native)
}

const GROUP_DESCRIPTIONS: &[(&str, &str)] = &[
    (
        "function_behavior",
        "Native C pseudocode and low-level disassembly; not runtime tracing.",
    ),
    (
        "function_emulation",
        "Isolated P-code emulation and API-hash candidate matching; never a live execution trace.",
    ),
    (
        "function_read",
        "Inspect a function's identity, signature, P-code and saved evidence, read-only.",
    ),
    (
        "analysis_graph",
        "Static call-graph, control-flow and bounded P-code dataflow evidence; not execution tracing.",
    ),
    (
        "analysis_report",
        "Function similarity, cross-binary matching, behavioral indicators and reports; heuristic results are not proof.",
    ),
    (
        "function_quality_read",
        "Read-only function identification, naming-quality and documentation checks.",
    ),
    (
        "function_quality_write",
        "Evidence-constrained native function recovery; writes require native owner policy.",
    ),
    (
        "reference_read",
        "Inspect external, firmware and semantic references; function calls and address xrefs stay distinct.",
    ),
    (
        "reference_write",
        "Explicitly create/rebind a native reference, with Ghidra owner authorization.",
    ),
    (
        "firmware_link",
        "Native firmware GUID/service linking with independent write authorization.",
    ),
    (
        "project_transfer_copy",
        "Ghidra-owned durable GZF copy stage, not atomic move or verified content identity.",
    ),
];

const DEFAULT_GROUP_DESCRIPTION: &str = "Exact target-scoped typed Ghidra operations. Native permissions and side effects are enforced.";

pub fn description(group: &str) -> String {
    let about = GROUP_DESCRIPTIONS
        .iter()
        .find_map(|&(key, literal)| (key == group).then_some(literal))
        .unwrap_or(DEFAULT_GROUP_DESCRIPTION);
    format!(
        "{about} Select the closed operation variant; use diagnostics(help,subject=tool,operation=choice) for exact arguments."
    )
}

const COMPACT_SCHEMA_KEYS: &[&str] = &[
    "type",
    "anyOf",
    "oneOf",
    "enum",
    "const",
    "items",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "format",
];

pub fn compact_property(name: &str, value: &Value) -> Value {
    // Advertise the minimum sound super-schema; a typed variant is checked
    // against its full original native schema before dispatch.
    let Some(source) = value.as_object() else {
        return json!({});
    };
    let mut compact = Arguments::new();
    for &key in COMPACT_SCHEMA_KEYS {
        if let Some(value) = source.get(key) {
            compact.insert(key.into(), value.clone());
        }
    }
    if let Some(description) = scope_description(name) {
        compact.insert("description".into(), json!(description));
    }
    Value::Object(compact)
}

fn scope_description(name: &str) -> Option<&'static str> {
    match name {
        "project_id" => Some("Exact project ID"),
        "program" => Some("Exact program"),
        _ => None,
    }
}

pub fn merge_properties(variants: &[&Value]) -> Result<Arguments, ErrorData> {
    let mut properties = Arguments::new();
    for schema in variants {
        let native = schema
            .get("properties")
            .and_then(Value::as_object)
            .ok_or_else(reject)?;
        for (name, field) in native {
            let compact = compact_property(name, field);
            let value = match properties.get(name) {
                Some(previous) => merge_field(previous, &compact)?,
                None => compact,
            };
            properties.insert(name.clone(), value);
        }
    }
    Ok(properties)
}

const SHARED_CONSTRAINT_KEYS: &[&str] = &[
    "enum",
    "const",
    "items",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "format",
    "description",
    "properties",
    "required",
    "anyOf",
    "oneOf",
    "additionalProperties",
];

fn distinct_alternatives(previous: &Value, incoming: &Value) -> Vec<Value> {
    let mut alternatives = Vec::new();
    for field in [previous, incoming] {
        let variants = field.get("anyOf").and_then(Value::as_array);
        for value in variants
            .into_iter()
            .flatten()
            .chain(variants.is_none().then_some(field))
        {
            if !alternatives.contains(value) {
                alternatives.push(value.clone());
            }
        }
    }
    alternatives
}

fn merge_field(previous: &Value, incoming: &Value) -> Result<Value, ErrorData> {
    let alternatives = distinct_alternatives(previous, incoming);
    let type_value = alternatives.first().and_then(|field| field.get("type"));
    let incompatible = alternatives
        .iter()
        .any(|field| field.get("type") != type_value);
    if incompatible {
        return Ok(json!({"anyOf":alternatives}));
    }
    let mut common = alternatives[0].as_object().cloned().ok_or_else(reject)?;
    for &key in SHARED_CONSTRAINT_KEYS {
        if alternatives.iter().any(|v| v.get(key) != common.get(key)) {
            common.remove(key);
        }
    }
    Ok(Value::Object(common))
}

pub fn public_schema(operations: &[String], schemas: &[&Value]) -> Result<Arguments, ErrorData> {
    if operations.is_empty() || operations.len() > 64 || operations.len() != schemas.len() {
        return Err(reject());
    }
    let mut properties = merge_properties(schemas)?;
    if properties.contains_key("operation") {
        return Err(reject());
    }
    let mut required = common_required(schemas)?;
    required.insert(0, "operation".into());
    properties.insert(
        "operation".into(),
        json!({"type":"string","enum":operations}),
    );
    Ok(closed_object_schema(properties, required))
}

fn closed_object_schema(properties: Arguments, required: Vec<String>) -> Arguments {
    Arguments::from_iter([
        ("type".into(), json!("object")),
        ("properties".into(), Value::Object(properties)),
        ("required".into(), json!(required)),
        ("additionalProperties".into(), json!(false)),
    ])
}

fn common_required(schemas: &[&Value]) -> Result<Vec<String>, ErrorData> {
    let mut common: Option<BTreeSet<String>> = None;
    for schema in schemas {
        let values = schema.get("required").and_then(Value::as_array);
        let mut current = BTreeSet::new();
        for field in values.into_iter().flatten() {
            current.insert(field.as_str().ok_or_else(reject)?.to_owned());
        }
        common = Some(match common {
            None => current,
            Some(previous) => previous.intersection(&current).cloned().collect(),
        });
    }
    Ok(common.unwrap_or_default().into_iter().collect())
}

pub fn checked_mapping() -> Result<BTreeMap<&'static str, &'static str>, ErrorData> {
    let mut result = BTreeMap::new();
    let mut families = BTreeSet::new();
    for line in MAPPING.lines() {
        let (native, family) = line.split_once(' ').ok_or_else(reject)?;
        if !valid(native) || !valid(family) || result.insert(native, family).is_some() {
            return Err(reject());
        }
        families.insert(family);
    }
    if result.is_empty() || families.len() > 64 {
        return Err(reject());
    }
    Ok(result)
}

fn valid(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|v| v.is_ascii_lowercase() || v.is_ascii_digit() || v == b'_')
}

fn reject() -> ErrorData {
    ErrorData::invalid_params(
        "Invalid typed operation or variant-specific parameters",
        None,
    )
}

pub fn validate_arguments(schema: &Value, args: &Arguments) -> Result<(), ErrorData> {
    if args.len() > 256 {
        return Err(reject());
    }
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(reject)?;
    validate_required(args, schema)?;
    for (name, value) in args {
        let field = properties.get(name).ok_or_else(reject)?;
        validate_scope_field(name, value)?;
        validate_value(value, field, 0)?;
    }
    Ok(())
}

fn validate_scope_field(name: &str, value: &Value) -> Result<(), ErrorData> {
    if matches!(name, "project_id" | "program")
        && value
            .as_str()
            .is_none_or(|value| value.trim().is_empty() || value.len() > 512)
    {
        return Err(reject());
    }
    Ok(())
}

pub fn refine_variant(native: &str, args: &Arguments) -> Result<(), ErrorData> {
    match native {
        "decompile_function" => check_decompile(args),
        "get_function_call_graph" => check_function_graph(args),
        "get_full_call_graph" => check_full_graph(args),
        "get_function_pcode" => check_pcode(args),
        "analyze_dataflow" => check_dataflow(args),
        "emulate_function" => check_emulation(args),
        "emulate_hash_batch" => check_hash_batch(args),
        "find_similar_functions" | "find_similar_functions_fuzzy" => check_similarity(args),
        "recover_evidenced_functions" | "recover_direct_call_functions" => check_recovery(args),
        _ => Ok(()),
    }
}

fn bounded_integer(args: &Arguments, name: &str, max: u64) -> Result<(), ErrorData> {
    if args
        .get(name)
        .is_some_and(|v| v.as_u64().is_none_or(|n| n == 0 || n > max))
    {
        return Err(reject());
    }
    Ok(())
}

fn accepted_string(args: &Arguments, name: &str, allowed: &[&str]) -> Result<(), ErrorData> {
    if args
        .get(name)
        .is_some_and(|v| v.as_str().is_none_or(|text| !allowed.contains(&text)))
    {
        return Err(reject());
    }
    Ok(())
}

fn one_selector(args: &Arguments, a: &str, b: &str) -> Result<(), ErrorData> {
    let present = |name: &str| {
        args.get(name)
            .is_some_and(|v| v.as_str().is_some_and(|text| !text.trim().is_empty()))
    };
    if present(a) == present(b) {
        return Err(reject());
    }
    Ok(())
}

fn invalid_batch_selector(batch: &str) -> bool {
    batch.split(',').count() > 64
        || batch.len() > 16 * 1024
        || batch.split(',').any(|v| v.trim().is_empty())
}

fn selector_fields(args: &Arguments) -> (&'static str, &'static str) {
    let a = if args.contains_key("action") {
        "action"
    } else {
        "address"
    };
    let b = if args.contains_key("actions") {
        "actions"
    } else {
        "functions"
    };
    (a, b)
}

fn check_decompile(args: &Arguments) -> Result<(), ErrorData> {
    let (a, b) = selector_fields(args);
    one_selector(args, a, b)?;
    bounded_integer(args, "timeout", 300)?;
    if args
        .get(b)
        .and_then(Value::as_str)
        .is_some_and(invalid_batch_selector)
    {
        return Err(reject());
    }
    Ok(())
}

fn check_function_graph(args: &Arguments) -> Result<(), ErrorData> {
    let named = ["action", "function", "name"].iter().any(|key| {
        args.get(*key)
            .is_some_and(|v| v.as_str().is_some_and(|text| !text.trim().is_empty()))
    });
    let address = args
        .get("address")
        .is_some_and(|v| v.as_str().is_some_and(|text| !text.trim().is_empty()));
    if named == address {
        return Err(reject());
    }
    bounded_integer(args, "depth", 12)?;
    accepted_string(args, "direction", &["both", "callers", "callees"])
}

const FULL_GRAPH_FORMATS: &[&str] = &[
    "edges",
    "adjacency",
    "dot",
    "mermaid",
    "json_edges",
    "unresolved_calls",
];

fn check_full_graph(args: &Arguments) -> Result<(), ErrorData> {
    bounded_integer(args, "limit", 1000)?;
    if args.get("cursor").is_some_and(|cursor| {
        cursor.as_str().is_none_or(|s| {
            s.len() > 256
                || (!s.is_empty()
                    && args.get("format").and_then(Value::as_str) != Some("unresolved_calls"))
        })
    }) {
        return Err(reject());
    }
    accepted_string(args, "format", FULL_GRAPH_FORMATS)
}

fn check_pcode(args: &Arguments) -> Result<(), ErrorData> {
    accepted_string(args, "granularity", &["basic", "high"])
}

fn check_dataflow(args: &Arguments) -> Result<(), ErrorData> {
    bounded_integer(args, "max_steps", 200)?;
    accepted_string(args, "direction", &["backward", "forward"])
}

fn check_emulation(args: &Arguments) -> Result<(), ErrorData> {
    bounded_integer(args, "max_steps", 10000)?;
    for name in ["registers", "memory", "read_memory_after"] {
        if let Some(value) = args.get(name) {
            let bytes = serde_json::to_vec(value).map_err(|_| reject())?;
            if bytes.len() > 128 * 1024 {
                return Err(reject());
            }
        }
    }
    Ok(())
}

fn valid_candidates(candidates: &[Value]) -> Result<(), ErrorData> {
    if candidates.is_empty() || candidates.len() > 10_000 {
        return Err(reject());
    }
    for item in candidates {
        let name = item.as_str().ok_or_else(reject)?;
        if name.trim().is_empty() || name.len() > 1024 || name.chars().any(char::is_control) {
            return Err(reject());
        }
    }
    Ok(())
}

fn check_candidate_value(value: &Value) -> Result<(), ErrorData> {
    match value {
        Value::Array(values) => valid_candidates(values),
        Value::String(json) => {
            if json.len() > 512 * 1024 {
                return Err(reject());
            }
            let parsed: Value = serde_json::from_str(json).map_err(|_| reject())?;
            let candidates = parsed.as_array().ok_or_else(reject)?;
            valid_candidates(candidates)
        }
        _ => Err(reject()),
    }
}

fn check_hash_batch(args: &Arguments) -> Result<(), ErrorData> {
    let value = args.get("candidates").ok_or_else(reject)?;
    if serde_json::to_vec(value).map_err(|_| reject())?.len() > 512 * 1024 {
        return Err(reject());
    }
    check_candidate_value(value)?;
    if let Some(registers) = args.get("initial_registers")
        && serde_json::to_vec(registers).map_err(|_| reject())?.len() > 128 * 1024
    {
        return Err(reject());
    }
    Ok(())
}

fn check_similarity(args: &Arguments) -> Result<(), ErrorData> {
    if args
        .get("threshold")
        .is_some_and(|v| v.as_f64().is_none_or(|score| !(0.0..=1.0).contains(&score)))
    {
        return Err(reject());
    }
    bounded_integer(args, "limit", 100)
}

fn check_recovery(args: &Arguments) -> Result<(), ErrorData> {
    bounded_integer(args, "max_candidates", 512)?;
    bounded_integer(args, "max_passes", 16)
}

fn validate_required(object: &Arguments, schema: &Value) -> Result<(), ErrorData> {
    for name in schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = name.as_str().ok_or_else(reject)?;
        if object.get(name).is_none_or(Value::is_null) {
            return Err(reject());
        }
    }
    Ok(())
}

fn valid_type(value: &Value, kind: &str) -> bool {
    match kind {
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "boolean" => value.is_boolean(),
        "number" => value.is_number(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        "null" => value.is_null(),
        _ => false,
    }
}

fn validate_union(value: &Value, schema: &Value, depth: usize) -> Option<Result<(), ErrorData>> {
    if let Some(types) = schema.get("anyOf").and_then(Value::as_array) {
        return Some(
            types
                .iter()
                .any(|branch| validate_value(value, branch, depth + 1).is_ok())
                .then_some(())
                .ok_or_else(reject),
        );
    }
    if let Some(types) = schema.get("oneOf").and_then(Value::as_array) {
        let matched = types
            .iter()
            .filter(|branch| validate_value(value, branch, depth + 1).is_ok())
            .count();
        return Some((matched == 1).then_some(()).ok_or_else(reject));
    }
    None
}

fn validate_literals(value: &Value, schema: &Value) -> Result<(), ErrorData> {
    if schema
        .get("enum")
        .and_then(Value::as_array)
        .is_some_and(|variants| !variants.contains(value))
    {
        return Err(reject());
    }
    if schema
        .get("const")
        .is_some_and(|constant| constant != value)
    {
        return Err(reject());
    }
    Ok(())
}

fn validate_type(value: &Value, schema: &Value) -> Result<(), ErrorData> {
    let valid = match schema.get("type") {
        Some(Value::String(kind)) => valid_type(value, kind),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .any(|kind| kind.as_str().is_some_and(|name| valid_type(value, name))),
        Some(_) => false,
        None => true,
    };
    if !valid {
        return Err(reject());
    }
    Ok(())
}

fn validate_value(value: &Value, schema: &Value, depth: usize) -> Result<(), ErrorData> {
    if depth > 8 {
        return Err(reject());
    }
    if let Some(result) = validate_union(value, schema, depth) {
        return result;
    }
    validate_literals(value, schema)?;
    validate_type(value, schema)?;
    validate_limits(value, schema)?;
    if let Some(items) = value.as_array() {
        validate_array(items, schema, depth)?;
    }
    if let Some(object) = value.as_object() {
        validate_object(object, schema, depth)?;
    }
    Ok(())
}

fn validate_limits(value: &Value, schema: &Value) -> Result<(), ErrorData> {
    if let Some(min) = schema.get("minimum").and_then(Value::as_f64)
        && value.as_f64().is_some_and(|number| number < min)
    {
        return Err(reject());
    }
    if let Some(max) = schema.get("maximum").and_then(Value::as_f64)
        && value.as_f64().is_some_and(|number| number > max)
    {
        return Err(reject());
    }
    if let Some(text) = value.as_str() {
        validate_text_limits(text, schema)?;
    }
    Ok(())
}

fn validate_text_limits(text: &str, schema: &Value) -> Result<(), ErrorData> {
    if text.len() > 32 * 1024 * 1024 {
        return Err(reject());
    }
    let length = text.chars().count() as u64;
    if schema
        .get("minLength")
        .and_then(Value::as_u64)
        .is_some_and(|min| length < min)
        || schema
            .get("maxLength")
            .and_then(Value::as_u64)
            .is_some_and(|max| length > max)
    {
        return Err(reject());
    }
    Ok(())
}

fn validate_array(items: &[Value], schema: &Value, depth: usize) -> Result<(), ErrorData> {
    if items.len() > 4096
        || schema
            .get("minItems")
            .and_then(Value::as_u64)
            .is_some_and(|min| (items.len() as u64) < min)
        || schema
            .get("maxItems")
            .and_then(Value::as_u64)
            .is_some_and(|max| items.len() as u64 > max)
    {
        return Err(reject());
    }
    if let Some(item) = schema.get("items") {
        for value in items {
            validate_value(value, item, depth + 1)?;
        }
    }
    Ok(())
}

fn validate_object(object: &Arguments, schema: &Value, depth: usize) -> Result<(), ErrorData> {
    if object.len() > 256 {
        return Err(reject());
    }
    validate_required(object, schema)?;
    let props = schema.get("properties").and_then(Value::as_object);
    for (key, value) in object {
        if let Some(field) = props.and_then(|fields| fields.get(key)) {
            validate_value(value, field, depth + 1)?;
        } else if let Some(allowed) = schema.get("additionalProperties") {
            validate_additional(value, allowed, depth)?;
        }
    }
    Ok(())
}

fn validate_additional(value: &Value, allowed: &Value, depth: usize) -> Result<(), ErrorData> {
    match allowed {
        Value::Bool(true) => Ok(()),
        rule if rule.is_object() => validate_value(value, rule, depth + 1),
        _ => Err(reject()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_public_mapping_is_finite_and_unique() {
        let mapping = checked_mapping().unwrap();
        assert!(mapping.len() > 180);
        assert_eq!(group("list_projects"), Some("project_read"));
        assert_eq!(group("nonsense_native_method"), None);
    }

    const RETIRED_FIXTURE_NAMES: &[&str] = &[
        "health",
        "check_connection",
        "get_version",
        "get_storage_info",
        "load_program_from_project",
        "mcp_schema",
        "list_tool_groups",
        "load_tool_group",
        "search_tools",
        "check_tools",
        "modify_struct_field_type",
        "convert_number",
    ];

    fn is_private_fixture_name(name: &&str) -> bool {
        crate::query::is_native_source(name)
            || crate::references::is_native_source(name)
            || crate::annotations::is_native_source(name)
            || crate::hashes::is_native_source(name)
            || crate::scripts::is_native_source(name)
            || *name == crate::analysis_job::NATIVE_ID
            || RETIRED_FIXTURE_NAMES.contains(name)
    }

    #[test]
    fn all_original_native_operations_have_explicit_exposure_decision() {
        let inventory = include_str!("native-operations.txt");
        let private: Vec<_> = inventory.lines().filter(is_private_fixture_name).collect();
        let grouped: Vec<_> = inventory
            .lines()
            .filter(|name| group(name).is_some())
            .collect();
        assert_eq!(inventory.lines().count(), 253);
        assert_eq!(group("recover_call_site"), Some("function_quality_write"));
        assert_eq!(grouped.len(), 222);
        assert_eq!(grouped.len() + private.len(), 253);
        let unique: std::collections::BTreeSet<_> =
            grouped.iter().chain(private.iter()).copied().collect();
        assert_eq!(unique.len(), 253);
    }

    #[test]
    fn compact_public_family_inventory_is_below_80_without_dynamic_publish() {
        let mapping = checked_mapping().unwrap();
        let groups: std::collections::BTreeSet<_> = mapping.values().copied().collect();
        assert_eq!(groups.len(), 54);
        assert!(groups.len() + 12 < 80);
        assert_eq!(
            group("start_cross_project_copy_job"),
            Some("project_transfer_copy")
        );
        assert!(group("new_native_tool_discovered_after_release").is_none());
    }

    #[test]
    fn native_decompiler_and_isolated_emulator_use_distinct_public_families() {
        assert_eq!(group("decompile_function"), Some("function_behavior"));
        assert_eq!(group("emulate_function"), Some("function_emulation"));
        assert_eq!(group("emulate_hash_batch"), Some("function_emulation"));
        assert_ne!(
            name("function_behavior", VocabularyMode::Command),
            name("function_emulation", VocabularyMode::Command)
        );
        assert_ne!(
            name("function_behavior", VocabularyMode::Standard),
            name("function_emulation", VocabularyMode::Standard)
        );
    }

    #[test]
    fn variant_validation_rejects_mismatched_names_and_shapes() {
        let schema = json!({"type":"object","required":["project_id","program","name"],
            "properties":{"project_id":{"type":"string"},"program":{"type":"string"},
            "name":{"type":"string"}}});
        let good = json!({"project_id":"alpha","program":"a.elf","name":"f"});
        assert!(validate_arguments(&schema, good.as_object().unwrap()).is_ok());
        let bad = json!({"project_id":"alpha","program":"a.elf","address":"123"});
        assert!(validate_arguments(&schema, bad.as_object().unwrap()).is_err());
    }

    fn closed_source_fixture() -> Value {
        let schema = json!({"type":"object","additionalProperties":false,
        "required":["project_id","source"],"properties":{
            "project_id":{"type":"string"},
            "source":{"type":"object","additionalProperties":false,
                "required":["kind","code"],"properties":{
                    "kind":{"type":"string","enum":["inline"]},
                    "code":{"type":"string","minLength":1,"maxLength":4096}
                }}
        }});
        schema
    }

    #[test]
    fn native_nested_variant_requires_closed_source_and_valid_types() {
        let schema = closed_source_fixture();
        for body in [
            json!({"project_id":"p","source":{"kind":"inline"}}),
            json!({"project_id":"p","source":{"kind":"stored","code":"a"}}),
            json!({"project_id":"p","source":{"kind":"inline","code":7}}),
            json!({"project_id":"p","source":{"kind":"inline","code":"a","unreviewed":true}}),
        ] {
            assert!(validate_arguments(&schema, body.as_object().unwrap()).is_err());
        }
        let good = json!({"project_id":"p","source":{"kind":"inline","code":"println(1);"}});
        assert!(validate_arguments(&schema, good.as_object().unwrap()).is_ok());
    }

    fn flexible_schema_fixtures() -> (Value, Value) {
        let first = json!({"type":"object","properties":{
            "addresses":{},"registers":{"anyOf":[{"type":"string"},{"type":"object"}]}
        }});
        let second = json!({"type":"object","properties":{
            "addresses":{"type":"array","items":{"type":"string"}},
            "registers":{"type":"array"}
        }});
        (first, second)
    }

    #[test]
    fn published_union_does_not_invent_types_for_native_flexible_arguments() {
        let unconstrained = compact_property("addresses", &json!({}));
        assert_eq!(unconstrained, json!({}));
        let emulation = compact_property(
            "registers",
            &json!({
                "anyOf":[{"type":"string"},{"type":"object"},{"type":"array"}]
            }),
        );
        assert_eq!(emulation["anyOf"].as_array().unwrap().len(), 3);
        let (first, second) = flexible_schema_fixtures();
        let schema = public_schema(&["a".into(), "b".into()], &[&first, &second]).unwrap();
        assert!(schema["properties"]["addresses"]["anyOf"].is_array());
        assert!(schema["properties"]["registers"]["anyOf"].is_array());
    }

    fn union_catalog_fixtures() -> (Value, Value) {
        let a = json!({"type":"object","properties":{
            "project_id":{"type":"string"},"program":{"type":"string"},
            "offset":{"type":"integer","minimum":0}},"required":["project_id","program"]});
        let b = json!({"type":"object","properties":{
            "project_id":{"type":"string"},"program":{"type":"string"},
            "filter":{"type":"string"}}, "required":["project_id","program","filter"]});
        (a, b)
    }

    #[test]
    fn union_catalog_has_only_common_required_fields_and_no_legacy_passthrough() {
        let (a, b) = union_catalog_fixtures();
        let names = ["list", "search"].map(str::to_owned);
        let schema = public_schema(&names, &[&a, &b]).unwrap();
        assert_eq!(
            schema["required"],
            json!(["operation", "program", "project_id"])
        );
        let variants = schema["properties"]["operation"]["enum"]
            .as_array()
            .unwrap();
        assert!(variants.len() == 2);
        assert!(
            schema["properties"]
                .get("unreviewed_native_method")
                .is_none()
        );
    }

    #[test]
    fn unknown_variant_numeric_bounds_are_rejected_before_forwarding() {
        let schema = json!({"type":"object","required":["project_id","limit"],
            "properties":{"project_id":{"type":"string"},
                "limit":{"type":"integer","minimum":1,"maximum":1000}}});
        for limit in [json!(-1), json!(0), json!(1001), json!(1.5), json!("5")] {
            let input = json!({"project_id":"p","limit":limit});
            assert!(validate_arguments(&schema, input.as_object().unwrap()).is_err());
        }
        let good = json!({"project_id":"p","limit":1000});
        assert!(validate_arguments(&schema, good.as_object().unwrap()).is_ok());
    }

    #[test]
    fn native_pseudocode_requires_one_exact_function_selector() {
        let one = json!({"project_id":"p","program":"fw.elf","action":"mem:1000","timeout":60});
        assert!(refine_variant("decompile_function", one.as_object().unwrap()).is_ok());
        let none = json!({"project_id":"p","program":"fw.elf"});
        assert!(refine_variant("decompile_function", none.as_object().unwrap()).is_err());
        let both = json!({"action":"mem:1000","actions":"mem:1000,mem:2000"});
        assert!(refine_variant("decompile_function", both.as_object().unwrap()).is_err());
        let bad_batch = json!({"functions":format!("{},", "mem:1000")});
        assert!(refine_variant("decompile_function", bad_batch.as_object().unwrap()).is_err());
    }

    #[test]
    fn static_flow_and_call_graph_are_bounded_and_distinct() {
        let trace = json!({"address":"mem:1000","direction":"backward","max_steps":200});
        assert!(refine_variant("analyze_dataflow", trace.as_object().unwrap()).is_ok());
        let unlimited = json!({"address":"mem:1000","max_steps":201});
        assert!(refine_variant("analyze_dataflow", unlimited.as_object().unwrap()).is_err());
        let bad = json!({"name":"main","depth":13});
        assert!(refine_variant("get_function_call_graph", bad.as_object().unwrap()).is_err());
        let safe = json!({"action":"main","direction":"callees","depth":3});
        assert!(refine_variant("get_function_call_graph", safe.as_object().unwrap()).is_ok());
        let unbounded = json!({"format":"json_edges","limit":0});
        assert!(refine_variant("get_full_call_graph", unbounded.as_object().unwrap()).is_err());
    }

    #[test]
    fn unresolved_call_pages_are_bounded_and_only_resume_their_own_format() {
        let check = |args: Value| refine_variant("get_full_call_graph", args.as_object().unwrap());
        assert!(check(json!({"format":"unresolved_calls","limit":1000})).is_ok());
        assert!(check(json!({"format":"unresolved_calls","cursor":"page"})).is_ok());
        assert!(check(json!({"format":"json_edges","cursor":"page"})).is_err());
        assert!(check(json!({"format":"unresolved_calls","limit":1001})).is_err());
        assert!(check(json!({"format":"unresolved_calls","cursor":"x".repeat(257)})).is_err());
    }

    #[test]
    fn emulation_is_bounded_and_similarity_is_never_certainty() {
        let accepted = json!({"max_steps":10000,"registers":{"EAX":"0x1"},"memory":[]});
        assert!(refine_variant("emulate_function", accepted.as_object().unwrap()).is_ok());
        let denied = json!({"max_steps":10001});
        assert!(refine_variant("emulate_function", denied.as_object().unwrap()).is_err());
        let impossible = json!({"threshold":1.1});
        assert!(refine_variant("find_similar_functions", impossible.as_object().unwrap()).is_err());
        let fuzzy = json!({"threshold":0.8,"limit":20});
        assert!(refine_variant("find_similar_functions_fuzzy", fuzzy.as_object().unwrap()).is_ok());
    }

    #[test]
    fn native_hash_emulation_rejects_bad_candidate_json_before_dispatch() {
        let good = json!({"candidates":["VirtualAlloc","VirtualFree"],"target_hash":"0x1234"});
        assert!(refine_variant("emulate_hash_batch", good.as_object().unwrap()).is_ok());
        let serialized = json!({"candidates":"[\"VirtualAlloc\",\"VirtualFree\"]"});
        assert!(refine_variant("emulate_hash_batch", serialized.as_object().unwrap()).is_ok());
        for value in [json!([]), json!({}), json!("[1,2]"), json!("not json")] {
            let input = json!({"candidates":value});
            assert!(refine_variant("emulate_hash_batch", input.as_object().unwrap()).is_err());
        }
        let huge = json!({"candidates":vec!["a";10001]});
        assert!(refine_variant("emulate_hash_batch", huge.as_object().unwrap()).is_err());
    }
}
