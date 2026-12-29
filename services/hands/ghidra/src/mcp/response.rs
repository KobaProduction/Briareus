use super::*;

fn analysis_g_proxy(context: &RequestContext<RoleServer>) -> bool {
    context
        .extensions
        .get::<Parts>()
        .and_then(|parts| parts.headers.get("x-koba-proxy-origin"))
        .and_then(|value| value.to_str().ok())
        .is_some_and(|origin| origin == "analysis-g")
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
                serde_json::json!({"error_code":error.code(),"retryable":error.retryable(),"message":error.to_string()}),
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
    ) -> (CallToolResult, Result<(), HandError>) {
        let known = self.catalog.snapshot().await.get(name).is_some();
        let metric = if known { name } else { "unknown_tool" };
        let result = self.invoke(name, args).await;
        let classification = match &result {
            Ok(value) if value["save_error"].is_string() => {
                Err(HandError::Runtime("batch save failed"))
            }
            other => other.as_ref().map(|_| ()).map_err(outcome),
        };
        self.telemetry.record_outcome(
            "ghidra",
            metric,
            started,
            classification.as_ref().map(|_| ()),
        );
        (tool_response(result), classification)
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
