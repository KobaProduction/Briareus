//! Typed public layout for the existing Ghidra-owned, durable project sweep.
//! All stages are forwarded to one native job; this facade keeps no job journal.

use rmcp::{ErrorData, model::Tool};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

pub type Arguments = Map<String, Value>;
pub const ROUTE_ID: &str = "typed_project_analysis_job";
pub const NATIVE_ID: &str = "start_project_analysis_job";

pub fn tool() -> Tool {
    Tool::new(
        NATIVE_ID,
        "Start one Ghidra-owned durable project sweep. For firmware, supply scope.firmware_workspace_path and scope.firmware_sha256 together. Ghidra defaults to supported UEFI typing, tables, GUID discovery and static linking before optional C export. Ordinary sweeps are unchanged.",
        schema().as_object().unwrap().clone(),
    )
}

fn schema() -> Value {
    json!({
        "type":"object", "additionalProperties":false,
        "required":["job_id","project_id"],
        "properties":{
            "job_id":{"type":"string","description":"Caller-retained UUID; identical retries read the existing job"},
            "project_id":{"type":"string","description":"Exact existing saved Ghidra project"},
            "scope":scope_schema(),
            "stages":stage_schema(),
            "output":{"type":"object","additionalProperties":false,"properties":{
                "export_c":{"type":"boolean"}}},
            "resume":{"type":"object","additionalProperties":false,"properties":{
                "resume_from":{"type":"string"}}},
            "timeout_seconds":{"type":"integer","minimum":1,"maximum":1800}
        }
    })
}

fn scope_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{
        "folder":{"type":"string"},"max_programs":{"type":"integer","minimum":1,"maximum":512},
        "program_paths":{"type":"array","items":{"type":"string"},"maxItems":512},
        "refresh_link_paths":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":512,"description":"Refresh only directed pairs touching these saved paths. Supply refresh_scope_sha256 from the earlier job, the same saved folder or inventory and stages.link_guid_candidates=true. No C export or reanalysis."},
        "refresh_scope_sha256":{"type":"string","description":"Original ordered path scope digest. Reject changed inventory before linking."},
        "dependency_job_id":{"type":"string"},
        "dependency_roots":{"type":"array","items":{"type":"string"},"maxItems":512},
        "include_conditional_dependencies":{"type":"boolean"},
        "firmware_workspace_path":{"type":"string"},"firmware_sha256":{"type":"string"},
        "firmware_existing_folder":{"type":"string"}}})
}

fn stage_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{
        "reanalyze":{"type":"boolean"},"recover_direct_calls":{"type":"boolean"},
        "recover_functions":{"type":"boolean"},"apply_uefi_types":{"type":"boolean"},
        "propagate_uefi_tables":{"type":"boolean"},"discover_uefi_guids":{"type":"boolean"},
        "link_guid_candidates":{"type":"boolean","description":"Defaults on for managed firmware when supported. Set false to skip both link stages."},
        "link_service_evidence":{"type":"boolean","description":"Defaults on with managed firmware linking when supported. Set false for GUID candidates only. Static dependencies do not prove runtime calls."},
        "repair_compact_pe_mappings":{"type":"boolean"}}})
}

fn reject() -> ErrorData {
    ErrorData::invalid_params("Invalid typed project analysis job; inspect help", None)
}

fn text(value: Value) -> Result<Value, ErrorData> {
    if value
        .as_str()
        .is_some_and(|text| !text.trim().is_empty() && text.len() <= 4096)
    {
        Ok(value)
    } else {
        Err(reject())
    }
}

fn digest(value: Value) -> Result<Value, ErrorData> {
    if value
        .as_str()
        .is_some_and(|text| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        Ok(value)
    } else {
        Err(reject())
    }
}

fn strings(value: Value) -> Result<Value, ErrorData> {
    let rows = value.as_array().ok_or_else(reject)?;
    if rows.is_empty() || rows.len() > 512 {
        return Err(reject());
    }
    let names: Vec<_> = rows.iter().map(|value| value.as_str()).collect();
    if names
        .iter()
        .any(|name| name.is_none_or(|name| name.trim().is_empty() || name.len() > 4096))
    {
        return Err(reject());
    }
    let unique: BTreeSet<_> = names.into_iter().flatten().collect();
    if unique.len() != rows.len() {
        return Err(reject());
    }
    Ok(value)
}

fn validate(key: &str, value: Value) -> Result<Value, ErrorData> {
    match key {
        "firmware_sha256" | "refresh_scope_sha256" => digest(value),
        "program_paths" | "dependency_roots" | "refresh_link_paths" => strings(value),
        "folder"
        | "dependency_job_id"
        | "firmware_workspace_path"
        | "firmware_existing_folder"
        | "resume_from" => text(value),
        "max_programs" if value.as_u64().is_some_and(|n| (1..=512).contains(&n)) => Ok(value),
        "timeout_seconds" if value.as_u64().is_some_and(|n| (1..=1800).contains(&n)) => Ok(value),
        _ if value.is_boolean() && is_boolean_key(key) => Ok(value),
        _ => Err(reject()),
    }
}

fn is_boolean_key(key: &str) -> bool {
    STAGE_KEYS.contains(&key) || matches!(key, "include_conditional_dependencies" | "export_c")
}

fn group(native: &mut Arguments, name: &str, value: Value) -> Result<(), ErrorData> {
    let object = value.as_object().ok_or_else(reject)?;
    for (key, value) in object {
        if !allowed_group_key(name, key) {
            return Err(reject());
        }
        let value = validate(key, value.clone())?;
        if native.insert(key.clone(), value).is_some() {
            return Err(reject());
        }
    }
    Ok(())
}

const SCOPE_KEYS: [&str; 11] = [
    "refresh_link_paths",
    "refresh_scope_sha256",
    "folder",
    "max_programs",
    "program_paths",
    "dependency_job_id",
    "dependency_roots",
    "include_conditional_dependencies",
    "firmware_workspace_path",
    "firmware_sha256",
    "firmware_existing_folder",
];

const STAGE_KEYS: [&str; 9] = [
    "reanalyze",
    "recover_direct_calls",
    "recover_functions",
    "apply_uefi_types",
    "propagate_uefi_tables",
    "discover_uefi_guids",
    "link_guid_candidates",
    "link_service_evidence",
    "repair_compact_pe_mappings",
];

fn allowed_group_key(group: &str, key: &str) -> bool {
    match group {
        "scope" => SCOPE_KEYS.contains(&key),
        "stages" => STAGE_KEYS.contains(&key),
        "output" => key == "export_c",
        "resume" => key == "resume_from",
        _ => false,
    }
}

fn bool_enabled(native: &Arguments, key: &str) -> bool {
    native.get(key).and_then(Value::as_bool) == Some(true)
}

fn has(native: &Arguments, key: &str) -> bool {
    native.contains_key(key)
}

fn scoped_consistency(native: &Arguments) -> Result<(), ErrorData> {
    let source = has(native, "firmware_workspace_path");
    check_firmware_source(native, source)?;
    if has(native, "dependency_job_id") != has(native, "dependency_roots") {
        return Err(reject());
    }
    if has(native, "dependency_roots") && (source || has(native, "program_paths")) {
        return Err(reject());
    }
    check_firmware_selectors(native, source)?;
    if bool_enabled(native, "include_conditional_dependencies") && !has(native, "dependency_job_id")
    {
        return Err(reject());
    }
    Ok(())
}

fn check_firmware_selectors(native: &Arguments, source: bool) -> Result<(), ErrorData> {
    if source && has(native, "program_paths") {
        return Err(reject());
    }
    if source && !has(native, "firmware_existing_folder") && has(native, "folder") {
        return Err(reject());
    }
    Ok(())
}

fn check_firmware_source(native: &Arguments, source: bool) -> Result<(), ErrorData> {
    if source != has(native, "firmware_sha256") {
        return Err(reject());
    }
    if has(native, "firmware_existing_folder") && !source {
        return Err(reject());
    }
    Ok(())
}

fn prerequisite(native: &Arguments, key: &str) -> bool {
    // Leave omitted fields absent. Only the owning Hand knows the live
    // capabilities and the frozen stage selection of a previous job.
    bool_enabled(native, key) || (has(native, "firmware_sha256") && !has(native, key))
}

fn stage_consistency(native: &Arguments) -> Result<(), ErrorData> {
    if has(native, "refresh_link_paths") != has(native, "refresh_scope_sha256") {
        return Err(reject());
    }
    if has(native, "refresh_link_paths")
        && (!bool_enabled(native, "link_guid_candidates")
            || has(native, "firmware_workspace_path")
            || has(native, "dependency_job_id")
            || [
                "export_c",
                "reanalyze",
                "recover_direct_calls",
                "recover_functions",
                "apply_uefi_types",
            ]
            .iter()
            .any(|key| bool_enabled(native, key)))
    {
        return Err(reject());
    }
    check_uefi_type_prerequisites(native)?;
    if bool_enabled(native, "link_service_evidence")
        && !prerequisite(native, "link_guid_candidates")
    {
        return Err(reject());
    }
    if bool_enabled(native, "repair_compact_pe_mappings")
        && !has(native, "firmware_existing_folder")
    {
        return Err(reject());
    }
    if has(native, "resume_from") && !bool_enabled(native, "export_c") {
        return Err(reject());
    }
    Ok(())
}

fn check_uefi_type_prerequisites(native: &Arguments) -> Result<(), ErrorData> {
    if bool_enabled(native, "discover_uefi_guids") && !prerequisite(native, "apply_uefi_types") {
        return Err(reject());
    }
    if bool_enabled(native, "propagate_uefi_tables") && !prerequisite(native, "apply_uefi_types") {
        return Err(reject());
    }
    Ok(())
}

/// One caller UUID, one Ghidra-owned job, no intermediate native operations.
pub fn route(mut arguments: Arguments) -> Result<(String, Arguments), ErrorData> {
    let mut native = Arguments::new();
    add_required_identity(&mut arguments, &mut native)?;
    add_optional_timeout(&mut arguments, &mut native)?;
    for group_name in ["scope", "stages", "output", "resume"] {
        if let Some(value) = arguments.remove(group_name) {
            group(&mut native, group_name, value)?;
        }
    }
    if !arguments.is_empty() {
        return Err(reject());
    }
    scoped_consistency(&native)?;
    stage_consistency(&native)?;
    Ok((NATIVE_ID.into(), native))
}

fn add_required_identity(
    arguments: &mut Arguments,
    native: &mut Arguments,
) -> Result<(), ErrorData> {
    for key in ["job_id", "project_id"] {
        let value = text(arguments.remove(key).ok_or_else(reject)?)?;
        if key == "job_id" && uuid::Uuid::parse_str(value.as_str().unwrap()).is_err() {
            return Err(reject());
        }
        native.insert(key.into(), value);
    }
    Ok(())
}

fn add_optional_timeout(
    arguments: &mut Arguments,
    native: &mut Arguments,
) -> Result<(), ErrorData> {
    if let Some(value) = arguments.remove("timeout_seconds") {
        native.insert(
            "timeout_seconds".into(),
            validate("timeout_seconds", value)?,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_requires_scope_hash_link_stage_and_no_export() {
        let mut args = json!({"job_id":uuid::Uuid::new_v4().to_string(),"project_id":"ghp_fixture",
            "scope":{"folder":"/app","refresh_link_paths":["/app/a"]},
            "stages":{"link_guid_candidates":true,"link_service_evidence":true}});
        let run = |value: &Value| route(value.as_object().unwrap().clone());
        assert!(run(&args).is_err());
        args["scope"]["refresh_scope_sha256"] = json!("c".repeat(64));
        assert_eq!(
            run(&args).unwrap().1["refresh_link_paths"],
            json!(["/app/a"])
        );
        args["output"] = json!({"export_c":true});
        assert!(run(&args).is_err());
    }

    #[test]
    fn firmware_omissions_reach_the_owner_and_false_is_preserved() {
        let request = json!({"job_id":uuid::Uuid::new_v4().to_string(),"project_id":"test-fixture",
            "scope":{"firmware_workspace_path":"image.fv","firmware_sha256":"a".repeat(64)}});
        let mut args = request.as_object().unwrap().clone();
        let (_, native) = route(args.clone()).unwrap();
        assert!(STAGE_KEYS.iter().all(|key| !native.contains_key(*key)));
        args.insert("stages".into(), json!({"link_guid_candidates":false}));
        assert_eq!(
            route(args.clone()).unwrap().1["link_guid_candidates"],
            false
        );
        args.insert(
            "stages".into(),
            json!({"link_service_evidence":true,"link_guid_candidates":false}),
        );
        assert!(route(args.clone()).is_err());
        args.insert(
            "stages".into(),
            json!({"link_service_evidence":true,"discover_uefi_guids":true}),
        );
        assert!(route(args.clone()).is_ok());
        args.remove("scope");
        assert!(route(args).is_err());
    }

    #[test]
    fn full_typed_firmware_job_retains_native_options_and_ids() {
        let id = uuid::Uuid::new_v4().to_string();
        let arguments = json!({"job_id":id,"project_id":"ghp_fixture",
            "scope":{"firmware_workspace_path":"source.fv","firmware_sha256":"a".repeat(64),
                "firmware_existing_folder":"/corpus"},
            "stages":{"apply_uefi_types":true,"discover_uefi_guids":true,
                "link_guid_candidates":true,"link_service_evidence":true,"repair_compact_pe_mappings":true},
            "output":{"export_c":true},"resume":{"resume_from":"earlier-uuid"}});
        let result = route(arguments.as_object().unwrap().clone()).unwrap();
        assert_eq!(result.0, NATIVE_ID);
        assert_eq!(result.1["firmware_existing_folder"], "/corpus");
        assert_eq!(result.1["link_service_evidence"], true);
        assert!(!result.1.contains_key("scope"));
    }
}
