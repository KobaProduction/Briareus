use super::responses::expected_upstream_rejection;
use super::*;

pub(super) fn tool(name: &str, properties: Value) -> Tool {
    serde_json::from_value(
        json!({"name":name,"inputSchema":{"type":"object","properties":properties}}),
    )
    .unwrap()
}
#[test]
fn catalog_retains_only_scoped_upstream_tools() {
    let tools = scoped_catalog(vec![
        tool("marker", json!({})),
        tool("activate_project", json!({})),
        tool("execute_shell_command", json!({})),
    ])
    .unwrap();
    assert_eq!(tools.len(), 5);
    let marker = tools.iter().find(|t| t.name == "marker").unwrap();
    assert_eq!(marker.input_schema["required"], json!(["project_id"]));
}

#[test]
fn catalog_rejects_routing_conflicts_and_duplicates() {
    let conflict = tool("marker", json!({"project_id":{"type":"string"}}));
    assert!(scoped_catalog(vec![conflict]).is_err());
    assert!(scoped_catalog(vec![tool("marker", json!({})), tool("marker", json!({}))]).is_err());
}

#[test]
fn observed_edit_rejections_are_caller_errors() {
    let ambiguous = "Expression matches 2 occurrences. Please revise the expression to be more specific or enable allow_multiple_occurrences if this is expected.";
    for (name, message) in [
        ("replace_content", "Error executing tool replace_content: ValueError: Error: No matches of search expression found.".into()),
        ("replace_content", format!("Error calling tool 'replace_content': Error: {ambiguous}")),
        ("replace_content", format!("Error executing tool replace_content: ValueError: {ambiguous}")),
        ("replace_in_files", "Error executing tool replace_in_files: ValueError: expected_count=3, but the pattern matches 2 occurrence(s) - NO changes were applied. Review the prospective changes below; re-issue with the corrected expectation, a refined pattern, or occurrence_ids selecting the intended subset.\nFound 2 occurrence(s) in 1 file(s).\n\nscratch.txt (2 occurrence(s)):\n  - verified\n  + unexpected".into()),
    ] {
        let reply = tool_error(message.clone());
        assert!(matches!(tool_outcome(name, &Ok(reply.clone())), Err(HandError::Invalid(_))), "{message}");
        assert!(matches!(tool_outcome("other", &Ok(reply)), Err(HandError::Runtime(_))));
        let success = CallToolResult::success(vec![ContentBlock::text(message)]);
        assert!(tool_outcome(name, &Ok(success)).is_ok());
    }
}

fn backend_error_messages() -> [&'static str; 5] {
    [
        "backend process crashed",
        "Error executing tool replace_content: ValueError: I/O failed",
        "Error executing tool replace_in_files: ValueError: expected_count=3, but writing failed",
        "Error executing tool replace_content: ValueError: Error: No matches of search expression found. Backend disconnected.",
        "Error executing tool get_diagnostics_for_file: TimeoutError: language server request timed out",
    ]
}

fn assert_backend_failures(name: &str) {
    for message in backend_error_messages() {
        assert!(
            matches!(
                tool_outcome(name, &Ok(tool_error(message))),
                Err(HandError::Runtime(_))
            ),
            "{name}: {message}"
        );
    }
    assert!(matches!(
        tool_outcome(name, &Err(HandError::Transport)),
        Err(HandError::Transport)
    ));
    let invalid = Err(HandError::Invalid("bad argument".into()));
    assert!(matches!(
        tool_outcome(name, &invalid),
        Err(HandError::Invalid(_))
    ));
}

#[test]
fn unexpected_failures_are_not_hidden_as_edit_rejections() {
    for name in [
        "replace_content",
        "replace_in_files",
        "find_symbol",
        "get_diagnostics_for_file",
    ] {
        assert_backend_failures(name);
    }
    let name = "get_diagnostics_for_file";
    let lsp = Ok(tool_error(
        "Error executing tool get_diagnostics_for_file: TimeoutError: language server request timed out",
    ));
    assert_eq!(
        failure_detail(name, name, &lsp),
        Some(("upstream", "language_server_tool_error"))
    );
}

fn caller_precondition_examples() -> [(&'static str, &'static str); 4] {
    [
        (
            "read_file",
            "Error executing tool read_file: FileNotFoundError: [Errno 2] No such file or directory: 'missing.rs'",
        ),
        (
            "read_memory",
            "Error executing tool read_memory: FileNotFoundError: Memory named missing was not found",
        ),
        (
            "write_memory",
            "Error executing tool write_memory: ValueError: Content for notes is too long. Max length is 100000 characters. Please make the content shorter.",
        ),
        (
            "insert_before_symbol",
            "Error executing tool insert_before_symbol: ValueError: No symbol with name missing was found in file src/lib.rs",
        ),
    ]
}

#[test]
fn known_upstream_preconditions_are_caller_rejections() {
    for (name, message) in caller_precondition_examples() {
        let reply = tool_error(message);
        assert!(
            expected_upstream_rejection(name, &reply),
            "{name}: {message}"
        );
        assert!(matches!(
            tool_outcome(name, &Ok(reply)),
            Err(HandError::Invalid(_))
        ));
    }
}

fn protocol_error_reply(message: &str, outcome: &str, category: &str) -> CallToolResult {
    let mut reply = tool_error(message);
    let mut meta = MetaObject::new();
    meta.0.insert(INTERNAL_OUTCOME_KEY.into(), json!(outcome));
    meta.0.insert(INTERNAL_STAGE_KEY.into(), json!("protocol"));
    meta.0.insert(INTERNAL_CATEGORY_KEY.into(), json!(category));
    reply.meta = Some(meta);
    reply
}

#[test]
fn caller_protocol_rejection_is_classified_and_stripped() {
    let mut reply = protocol_error_reply(
        "upstream request rejected",
        "caller_rejected",
        "caller_rejected",
    );
    let name = "find_symbol";
    assert!(matches!(
        tool_outcome(name, &Ok(reply.clone())),
        Err(HandError::Invalid(_))
    ));
    assert_eq!(
        failure_detail(name, name, &Ok(reply.clone())),
        Some(("protocol", "caller_rejected"))
    );
    strip_private_metadata(&mut reply);
    assert!(reply.meta.is_none());
}

fn assert_runtime_metadata_stripped(runtime: &CallToolResult) {
    let metadata = runtime.meta.as_ref().unwrap();
    assert_eq!(
        metadata.0.get("provider.key").and_then(Value::as_str),
        Some("preserved")
    );
    assert!(!metadata.0.contains_key(INTERNAL_OUTCOME_KEY));
}

#[test]
fn runtime_protocol_failure_is_classified_without_stripping_provider_metadata() {
    let mut reply = protocol_error_reply(
        "upstream runtime failure",
        "runtime_error",
        "protocol_error",
    );
    let metadata = reply.meta.as_mut().unwrap();
    metadata.0.insert("provider.key".into(), json!("preserved"));
    let name = "find_symbol";
    assert!(matches!(
        tool_outcome(name, &Ok(reply.clone())),
        Err(HandError::Runtime(_))
    ));
    assert_eq!(
        failure_detail(name, name, &Ok(reply.clone())),
        Some(("protocol", "protocol_error"))
    );
    strip_private_metadata(&mut reply);
    assert_runtime_metadata_stripped(&reply);
}
