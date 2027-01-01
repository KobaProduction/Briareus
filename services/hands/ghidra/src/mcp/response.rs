use super::*;

fn analysis_g_proxy(context: &RequestContext<RoleServer>) -> bool {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.headers.get("x-koba-proxy-origin"))
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| origin == "analysis-g")
}

const REQUEST_PROBLEMS: &[(&str, &str)] = &[
    ("No function found", "function_not_found"),
    ("No function at ", "function_not_found"),
    ("No function contains address:", "function_not_found"),
    ("Function not found:", "function_not_found"),
    ("Program not found in project:", "program_not_found"),
    (
        "Program not found in open programs or project:",
        "program_not_found",
    ),
    ("Program not found:", "program_not_open"),
    ("No program loaded", "program_not_open"),
    ("No program currently loaded", "program_not_open"),
    ("No program is open", "program_not_open"),
    ("No program is currently open", "program_not_open"),
    ("No program available.", "program_not_open"),
    ("No current program open;", "program_not_open"),
    ("No project open.", "project_not_open"),
    ("No project is currently open", "project_not_open"),
    ("No project currently open", "project_not_open"),
    ("Project is not open", "project_not_open"),
    ("Unknown project_id", "project_not_found"),
    ("Ambiguous program name.", "invalid_parameter"),
    ("No programs are currently open", "program_not_open"),
    ("Project is busy", "project_busy"),
    ("Project is closing", "project_closing"),
    ("Project routing is busy", "routing_busy"),
    ("Project session changed", "session_changed"),
    ("Semantic relation changed", "annotation_conflict"),
    ("Invalid typed ", "invalid_parameter"),
];

pub(super) fn request_problem(message: &str) -> Option<&'static str> {
    if message == "Function not found" {
        return Some("function_not_found");
    }
    REQUEST_PROBLEMS
        .iter()
        .copied()
        .find_map(|(prefix, kind)| message.starts_with(prefix).then_some(kind))
}

const SAVE_FAILURES: &[&str] = &[
    "Native save did not succeed",
    "Project remains open: program save failed",
    "Program is not attached to a writable project",
    "Program still modified after save",
    "Cannot save detached program before close",
];

pub(crate) fn failure_category(error: &EngineError) -> &'static str {
    let (EngineError::Rejected(message) | EngineError::CallerRejected(message)) = error else {
        return error.code();
    };
    let message = message
        .strip_prefix("Failed to close program: ")
        .unwrap_or(message);
    if message.starts_with("File is read-only") {
        "read_only"
    } else if SAVE_FAILURES
        .iter()
        .any(|prefix| message.starts_with(prefix))
    {
        "save_failed"
    } else if message.starts_with("Project is locked") {
        "project_locked"
    } else {
        request_problem(message).unwrap_or_else(|| error.code())
    }
}

fn tool_response(result: Result<Value, EngineError>) -> CallToolResult {
    match result {
        Ok(value) if value["save_error"].is_string() => CallToolResult::structured_error(value),
        Ok(value) if value.is_object() => CallToolResult::structured(value),
        Ok(value) => CallToolResult::success(vec![ContentBlock::text(match value {
            Value::String(text) => text,
            other => other.to_string(),
        })]),
        Err(error) => {
            let mut response = CallToolResult::error(vec![ContentBlock::text(error.to_string())]);
            response.structured_content = Some(
                serde_json::json!({"error_code":error.code(),"failure_category":failure_category(&error),"retryable":error.retryable(),"message":error.to_string()}),
            );
            response
        }
    }
}

fn proxy_outcome_marker(error: &HandError) -> &'static str {
    if error.is_caller_rejection() {
        "caller_rejected"
    } else {
        "runtime_error"
    }
}

fn annotate_proxy_outcome(
    response: &mut CallToolResult,
    classification: &Result<(), HandError>,
    forwarded: bool,
    telemetry: &Telemetry,
) {
    if !forwarded {
        return;
    }
    let Err(error) = classification else {
        return;
    };
    let mut meta = response.meta.take().unwrap_or_default();
    meta.0.insert(
        "briareus.outcome".into(),
        serde_json::json!(proxy_outcome_marker(error)),
    );
    meta.0.insert(
        "briareus.diagnostic_owner".into(),
        serde_json::json!(telemetry.enabled()),
    );
    response.meta = Some(meta);
}

impl Ghidra {
    pub(super) async fn recorded_tool(
        &self,
        name: &str,
        args: Arguments,
        started: Instant,
        context: &RequestContext<RoleServer>,
    ) -> (CallToolResult, Result<(), HandError>) {
        let known = self.catalog.snapshot().await.get(name).is_some();
        let metric = if known { name } else { "unknown_tool" };
        let parent = analysis_g_proxy(context)
            .then(|| context.meta.get("traceparent").and_then(Value::as_str))
            .flatten();
        self.telemetry
            .in_tool_span(("ghidra", metric), started, parent, async {
                let result = self.invoke(name, args).await;
                self.record_result(metric, started, result)
            })
            .await
    }

    fn record_result(
        &self,
        metric: &str,
        started: Instant,
        result: Result<Value, EngineError>,
    ) -> (CallToolResult, Result<(), HandError>) {
        let classification = match &result {
            Ok(value) if value["save_error"].is_string() => {
                Err(HandError::Runtime("batch save failed"))
            }
            other => other.as_ref().map(|_| ()).map_err(outcome),
        };
        let category = result
            .as_ref()
            .err()
            .map(failure_category)
            .unwrap_or("save_failed");
        self.emit_result(metric, started, &classification, category);
        (tool_response(result), classification)
    }

    fn emit_result(
        &self,
        metric: &str,
        started: Instant,
        classification: &Result<(), HandError>,
        category: &'static str,
    ) {
        self.telemetry.record_outcome_core(
            briareus_hand_core::ToolOutcome::new(
                "ghidra",
                metric,
                started,
                classification.as_ref().map(|_| ()),
            ),
            briareus_hand_core::DiagnosticPolicy::All,
            Some(("ghidra", category)),
        );
    }
}
async fn help_tools(hand: &Ghidra, empty: bool) -> Result<Vec<rmcp::model::Tool>, ErrorData> {
    let tools = if empty {
        Vec::new()
    } else {
        hand.catalog
            .refresh(&hand.projects)
            .await
            .map_err(|_| ErrorData::internal_error("Native catalog unavailable", None))?
            .tools()
    };
    Ok(tools)
}

pub(super) async fn get_help(
    hand: &Ghidra,
    args: serde_json::Map<String, serde_json::Value>,
    context: &RequestContext<RoleServer>,
) -> Result<serde_json::Value, ErrorData> {
    let tools = help_tools(hand, args.is_empty()).await?;
    unified_help::resolve_with_user(
        unified_help::Guide {
            uri: "skill://ghidra/SKILL.md",
            markdown: include_str!("../SKILL.md"),
        },
        args,
        context,
        hand.user_guidance
            .as_ref()
            .map(|(repo, authority)| (repo, authority)),
        &tools,
    )
    .await
}

pub(super) fn annotate_ghidra(
    hand: &Ghidra,
    response: &mut CallToolResult,
    classification: &Result<(), HandError>,
    context: &RequestContext<RoleServer>,
) {
    annotate_proxy_outcome(
        response,
        classification,
        analysis_g_proxy(context),
        &hand.telemetry,
    );
}

#[cfg(test)]
mod classification_tests {
    use super::*;
    const CASES: &[(&str, &str, bool)] = &[
        ("No function found for 0x1234", "function_not_found", true),
        ("Program not found: /fixture", "program_not_open", true),
        (
            "Program not found in project: /fixture",
            "program_not_found",
            true,
        ),
        ("No program currently loaded.", "program_not_open", true),
        ("No project is currently open", "project_not_open", true),
        (
            "No project open. Call /open_project first.",
            "project_not_open",
            true,
        ),
        ("Function not found: main", "function_not_found", true),
        ("No function at exact address", "function_not_found", true),
        (
            "No function contains address: 12",
            "function_not_found",
            true,
        ),
        (
            "No function found at address 12",
            "function_not_found",
            true,
        ),
        ("Database cannot be opened", "engine_rejected", false),
        (
            "Project is locked by another session",
            "project_locked",
            false,
        ),
        (
            "File is read-only. Modified program remains open.",
            "read_only",
            false,
        ),
        (
            "Project remains open: program save failed",
            "save_failed",
            false,
        ),
        (
            "Program is not attached to a writable project",
            "save_failed",
            false,
        ),
        ("Native save did not succeed", "save_failed", false),
        (
            "Failed to close program: File is read-only.",
            "read_only",
            false,
        ),
        (
            "Failed to close program: Program still modified after save",
            "save_failed",
            false,
        ),
    ];

    #[test]
    fn separate_selection_misses_from_save_lock_and_queue_failures() {
        for &(message, category, caller) in CASES {
            let error = EngineError::Rejected(message.into());
            assert_eq!(outcome(&error).is_caller_rejection(), caller);
            let result = tool_response(Err(error)).structured_content.unwrap();
            assert_eq!(result["failure_category"], category);
        }
        for kind in ["queue_full", "queue_timeout"] {
            let error = EngineError::Queue(kind);
            assert!(!outcome(&error).is_caller_rejection());
            assert_eq!(failure_category(&error), kind);
            assert!(error.retryable());
        }
    }
}
