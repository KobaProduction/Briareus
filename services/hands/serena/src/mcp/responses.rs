use super::*;

pub(super) fn local_reply(value: Value) -> CallToolResult {
    let mut reply = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
    reply.structured_content = Some(value);
    reply
}
pub(super) fn tool_error(message: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(message.into())])
}
// Match the pinned upstream's editing precondition failures, not arbitrary
// ValueErrors or transport loss. Keep the actual upstream reply untouched.
static AMBIGUOUS: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^Expression matches [0-9]+ occurrences\. Please revise the expression to be more specific or enable allow_multiple_occurrences if this is expected\.$").expect("fixed rejection pattern")
});
static COUNT_MISMATCH: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^expected_count=[0-9]+, but the pattern matches [0-9]+ occurrence\(s\) - NO changes were applied\. Review the prospective changes below; re-issue with the corrected expectation, a refined pattern, or occurrence_ids selecting the intended subset\.$").expect("fixed rejection pattern")
});

fn expected_replace_content_error(text: &str) -> bool {
    text.strip_prefix("Error executing tool replace_content: ValueError: ")
        .map(|reason| reason.strip_prefix("Error: ").unwrap_or(reason))
        .or_else(|| text.strip_prefix("Error calling tool 'replace_content': Error: "))
        .is_some_and(|reason| {
            reason == "No matches of search expression found." || AMBIGUOUS.is_match(reason)
        })
}

fn expected_replace_files_error(text: &str) -> bool {
    // The upstream attaches a multiline preview after this exact header.
    text.strip_prefix("Error executing tool replace_in_files: ValueError: ")
        .and_then(|reason| reason.lines().next())
        .is_some_and(|header| COUNT_MISMATCH.is_match(header))
}

fn expected_edit_rejection(name: &str, reply: &CallToolResult) -> bool {
    if reply.is_error != Some(true) {
        return false;
    }
    let expected: fn(&str) -> bool = match name {
        "replace_content" => expected_replace_content_error,
        "replace_in_files" => expected_replace_files_error,
        _ => return false,
    };
    reply.content.iter().any(|block| {
        block
            .as_text()
            .is_some_and(|text| expected(text.text.as_str()))
    })
}

fn upstream_error_text(reply: &CallToolResult) -> Option<&str> {
    reply
        .content
        .iter()
        .find_map(|block| block.as_text().map(|text| text.text.as_str()))
}

fn upstream_error_body<'a>(name: &str, text: &'a str) -> Option<&'a str> {
    let prefix = format!("Error executing tool {name}: ");
    text.strip_prefix(&prefix)
}

fn symbol_edit(name: &str) -> bool {
    matches!(
        name,
        "insert_before_symbol"
            | "insert_after_symbol"
            | "replace_symbol_body"
            | "delete_symbol"
            | "rename_symbol"
    )
}

fn expected_rename_error(reason: &str) -> bool {
    reason.contains("does not have a valid position in file for renaming")
        || reason.starts_with("Language server returned no rename edits for symbol ")
        || reason.starts_with("Renaming resulted in no changes being applied")
}

fn expected_symbol_rejection(name: &str, text: &str) -> bool {
    if !symbol_edit(name) {
        return false;
    }
    let Some(reason) =
        upstream_error_body(name, text).and_then(|body| body.strip_prefix("ValueError: "))
    else {
        return false;
    };
    reason.starts_with("No symbol with name ")
        || reason.starts_with("Found multiple symbols with name ")
        || reason.starts_with("Cannot edit external file:")
        || (name == "rename_symbol" && expected_rename_error(reason))
}

fn rejected_memory_name(body: &str) -> bool {
    [
        "ValueError: Memory name resolves outside the memories directory",
        "ValueError: Memory name cannot contain",
        "ValueError: Memory name cannot be absolute",
        "ValueError: Memory name matches an ignored memory pattern",
    ]
    .iter()
    .any(|prefix| body.starts_with(*prefix))
}

fn rejected_memory_write(body: &str) -> bool {
    (body.starts_with("ValueError: Content for ") && body.contains("is too long. Max length is "))
        || body.starts_with("PermissionError: Attempted to write to read_only memory:")
        || rejected_memory_name(body)
}

fn expected_memory_rejection(name: &str, text: &str) -> bool {
    let Some(body) = upstream_error_body(name, text) else {
        return false;
    };
    match name {
        "read_file" => body.starts_with("FileNotFoundError:"),
        "read_memory" => {
            body.starts_with("FileNotFoundError: Memory named ") || rejected_memory_name(body)
        }
        "write_memory" => rejected_memory_write(body),
        _ => false,
    }
}

pub(super) fn expected_upstream_rejection(name: &str, reply: &CallToolResult) -> bool {
    reply.is_error == Some(true)
        && upstream_error_text(reply).is_some_and(|text| {
            expected_symbol_rejection(name, text) || expected_memory_rejection(name, text)
        })
}

fn private_meta_value<'a>(reply: &'a CallToolResult, key: &str) -> Option<&'a str> {
    reply.meta.as_ref()?.0.get(key)?.as_str()
}

pub(super) fn strip_private_metadata(reply: &mut CallToolResult) {
    let empty = if let Some(meta) = reply.meta.as_mut() {
        meta.0.remove(INTERNAL_OUTCOME_KEY);
        meta.0.remove(INTERNAL_STAGE_KEY);
        meta.0.remove(INTERNAL_CATEGORY_KEY);
        meta.0.is_empty()
    } else {
        false
    };
    if empty {
        reply.meta = None;
    }
}

fn upstream_tool_outcome(name: &str, reply: &CallToolResult) -> Result<(), HandError> {
    match private_meta_value(reply, INTERNAL_OUTCOME_KEY) {
        Some("caller_rejected") => Err(HandError::Invalid(
            "Serena upstream request rejected".into(),
        )),
        Some("transport_error") => Err(HandError::Transport),
        Some("runtime_error") => Err(HandError::Runtime("Serena upstream protocol failed")),
        _ if expected_upstream_rejection(name, reply) => Err(HandError::Invalid(
            "Serena operation precondition failed".into(),
        )),
        _ => Err(HandError::Runtime("Serena upstream tool failed")),
    }
}

pub(super) fn tool_outcome(
    name: &str,
    result: &Result<CallToolResult, HandError>,
) -> Result<(), HandError> {
    match result {
        Ok(reply) if expected_edit_rejection(name, reply) => {
            Err(HandError::Invalid("replacement precondition failed".into()))
        }
        Ok(reply) if reply.is_error == Some(true) => upstream_tool_outcome(name, reply),
        Ok(_) => Ok(()),
        Err(error) => Err(error.clone()),
    }
}

fn upstream_tool_category(name: &str) -> &'static str {
    match name {
        "find_symbol"
        | "get_symbols_overview"
        | "find_referencing_symbols"
        | "search_for_pattern"
        | "get_diagnostics_for_file" => "language_server_tool_error",
        "read_file" | "list_dir" | "create_text_file" => "workspace_file_tool_error",
        "read_memory" | "write_memory" => "memory_tool_error",
        _ => "upstream_tool_error",
    }
}

fn private_failure_detail(reply: &CallToolResult) -> (&'static str, &'static str) {
    let stage = match private_meta_value(reply, INTERNAL_STAGE_KEY) {
        Some("protocol") => "protocol",
        Some("operation") => "operation",
        _ => "upstream",
    };
    let category = match private_meta_value(reply, INTERNAL_CATEGORY_KEY) {
        Some("caller_rejected") => "caller_rejected",
        Some("protocol_error") => "protocol_error",
        Some("operation_interrupted") => "operation_interrupted",
        Some("child_cleanup_failed") => "child_cleanup_failed",
        _ => "upstream_tool_error",
    };
    (stage, category)
}

fn upstream_failure_detail(name: &str, reply: &CallToolResult) -> (&'static str, &'static str) {
    if private_meta_value(reply, INTERNAL_OUTCOME_KEY).is_some() {
        return private_failure_detail(reply);
    }
    if expected_edit_rejection(name, reply) || expected_upstream_rejection(name, reply) {
        ("request", "caller_precondition")
    } else {
        ("upstream", upstream_tool_category(name))
    }
}

pub(super) fn failure_detail(
    safe_tool: &str,
    name: &str,
    result: &Result<CallToolResult, HandError>,
) -> Option<(&'static str, &'static str)> {
    match result {
        Ok(reply) if reply.is_error == Some(true) => Some(upstream_failure_detail(name, reply)),
        Err(HandError::Transport) if safe_tool == "catalog" => Some(("catalog", "discovery")),
        Err(HandError::Transport) => Some(("operation", "transport")),
        Err(HandError::Runtime(_)) => Some(("operation", "runtime")),
        Err(HandError::Invalid(_)) => Some(("request", "caller_rejected")),
        Err(HandError::Forbidden) => Some(("request", "access_denied")),
        _ => None,
    }
}

pub(super) fn public_error(error: anyhow::Error) -> HandError {
    if let Some(rejection) = error.downcast_ref::<Rejected>() {
        HandError::Invalid(rejection.0.into())
    } else {
        HandError::Transport
    }
}
pub(super) fn invalid(message: &str) -> HandError {
    HandError::Invalid(message.to_owned())
}

pub(super) fn require_empty_arguments(args: &JsonObject) -> Result<(), HandError> {
    if !args.is_empty() {
        return Err(invalid("unexpected arguments"));
    }
    Ok(())
}

pub(super) fn remove_string_argument(args: &mut JsonObject, key: &str) -> Option<String> {
    args.remove(key)
        .and_then(|value| value.as_str().map(str::to_owned))
}
