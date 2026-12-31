use super::*;

fn exact_open_program(entries: &[Value], selector: &str) -> bool {
    entries
        .iter()
        .filter(|item| {
            item["name"].as_str() == Some(selector) || item["path"].as_str() == Some(selector)
        })
        .count()
        == 1
}

fn valid_project_path(path: &str) -> bool {
    path.starts_with('/')
        && path != "/"
        && !path.ends_with('/')
        && !path
            .split('/')
            .skip(1)
            .any(|part| part.is_empty() || part == "." || part == ".." || part.contains('\\'))
}

pub(super) fn require_function_selector(
    native: &crate::engine::NativeTool,
    args: &Arguments,
) -> Result<(), EngineError> {
    if matches!(
        native.path.as_str(),
        "/get_function_callers"
            | "/get_function_callees"
            | "/get_function_call_graph"
            | "/get_function_xrefs"
    ) && !["name", "address"].iter().any(|key| {
        args.get(*key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    }) {
        return Err(EngineError::Invalid("name or address is required"));
    }
    Ok(())
}

fn selected_program_name<'a>(entries: &'a [Value], selector: &str) -> Result<&'a str, EngineError> {
    if selector.trim().is_empty() {
        return Err(EngineError::Invalid("program is required"));
    }
    let mut matching = entries.iter().filter(|item| {
        item["name"].as_str() == Some(selector) || item["path"].as_str() == Some(selector)
    });
    let item = matching.next().ok_or_else(|| {
        EngineError::CallerRejected("Program not found: no matching open program".into())
    })?;
    if matching.next().is_some() {
        return Err(EngineError::Invalid("select exactly one open program"));
    }
    item["name"].as_str().ok_or(EngineError::InvalidResponse)
}

#[test]
fn switch_distinguishes_closed_from_ambiguous_programs() {
    let entries = [
        serde_json::json!({"name":"main","path":"/A/main"}),
        serde_json::json!({"name":"main","path":"/B/main"}),
    ];
    assert!(matches!(
        selected_program_name(&entries, "/C/main"),
        Err(EngineError::CallerRejected(_))
    ));
    for selector in ["main", ""] {
        assert!(matches!(
            selected_program_name(&entries, selector),
            Err(EngineError::Invalid(_))
        ));
    }
    assert_eq!(selected_program_name(&entries, "/B/main").unwrap(), "main");
}

fn unique_program_name(entries: &[Value], name: &str) -> bool {
    entries
        .iter()
        .filter(|item| {
            item["name"]
                .as_str()
                .is_some_and(|value| value.eq_ignore_ascii_case(name))
        })
        .count()
        == 1
}

fn native_project_path(request: &crate::dispatch::NativeRequest) -> Result<&str, EngineError> {
    let key = if request.path == "/delete_file" {
        "filePath"
    } else {
        "sourcePath"
    };
    request
        .body
        .as_ref()
        .and_then(|body| body.get(key))
        .and_then(Value::as_str)
        .ok_or(EngineError::Invalid("project path required"))
}

fn normalize_native_switch(
    entries: &[Value],
    request: &mut crate::dispatch::NativeRequest,
) -> Result<(), EngineError> {
    let selector = request
        .query
        .get("program")
        .ok_or(EngineError::Invalid("program is required"))?;
    let name = selected_program_name(entries, selector)?;
    if !unique_program_name(entries, name) {
        return Err(EngineError::Invalid(
            "program name is ambiguous in native worker",
        ));
    }
    request.query.insert("program".into(), name.into());
    Ok(())
}

fn exact_merge_selection(entries: &[Value], body: Option<&serde_json::Map<String, Value>>) -> bool {
    ["source", "target"].iter().all(|key| {
        body.and_then(|value| value.get(*key))
            .and_then(Value::as_str)
            .is_some_and(|value| exact_open_program(entries, value))
    })
}

fn path_affects_open_program(
    request: &crate::dispatch::NativeRequest,
    entries: &[Value],
    path: &str,
) -> bool {
    entries.iter().any(|entry| {
        entry["path"].as_str().is_some_and(|open| {
            open.eq_ignore_ascii_case(path)
                || (request.path == "/move_folder"
                    && open
                        .to_ascii_lowercase()
                        .starts_with(&format!("{}/", path.to_ascii_lowercase())))
        })
    })
}

fn validate_destructive_native_path(
    entries: &[Value],
    request: &crate::dispatch::NativeRequest,
) -> Result<(), EngineError> {
    let path = native_project_path(request)?;
    if !valid_project_path(path) {
        return Err(EngineError::Invalid("canonical project path required"));
    }
    if path_affects_open_program(request, entries, path) {
        return Err(EngineError::CallerRejected(
            "Close affected open programs before deleting or moving their folder".into(),
        ));
    }
    Ok(())
}

pub(super) fn checked_native_context(
    entries: &[Value],
    request: &mut crate::dispatch::NativeRequest,
) -> Result<(), EngineError> {
    match request.path.as_str() {
        "/switch_program" => normalize_native_switch(entries, request),
        "/merge_program_documentation"
            if !exact_merge_selection(entries, request.body.as_ref()) =>
        {
            Err(EngineError::Invalid("select two exact open programs"))
        }
        "/delete_file" | "/move_folder" => validate_destructive_native_path(entries, request),
        _ => Ok(()),
    }
}

pub(super) fn context_requires_open_inventory(path: &str) -> bool {
    matches!(
        path,
        "/switch_program" | "/merge_program_documentation" | "/delete_file" | "/move_folder"
    )
}

// The native import route remains available for regular documentation.
// Reserved semantic metadata can only enter through a checked Ghidra operation.
pub(super) fn guard_public_documentation(
    native: &crate::engine::NativeTool,
    args: &Arguments,
) -> Result<(), EngineError> {
    if native.path != "/apply_function_documentation" {
        return Ok(());
    }
    check_documentation_body(args)
}

fn check_documentation_body(args: &Arguments) -> Result<(), EngineError> {
    let body = args
        .get("json_body")
        .and_then(Value::as_str)
        .ok_or(EngineError::Invalid("json_body"))?;
    let payload: Value =
        serde_json::from_str(body).map_err(|_| EngineError::Invalid("json_body"))?;
    if payload.get("expected_native_name").is_some()
        || payload.get("previous").is_some()
        || payload["plate_comment"]
            .as_str()
            .is_some_and(|s| s.starts_with(crate::confidence::MARKER))
    {
        return Err(EngineError::Invalid(
            "Use annotate_function for managed evidence",
        ));
    }
    Ok(())
}

#[test]
fn raw_import_cannot_write_managed_comments() {
    use serde_json::json;
    let native =
        serde_json::from_value(json!({"path":"/apply_function_documentation","method":"POST"}))
            .unwrap();
    let allow = |body: Value| {
        guard_public_documentation(
            &native,
            &Arguments::from_iter([("json_body".into(), json!(body.to_string()))]),
        )
        .is_ok()
    };
    assert!(allow(json!({"plate_comment":"Ordinary documentation"})));
    assert!(!allow(json!({"plate_comment":"BRIAREUS_EVIDENCE_V1:00"})));
    assert!(!allow(
        json!({"expected_native_name":"FUN_abc","previous":null})
    ));
}
