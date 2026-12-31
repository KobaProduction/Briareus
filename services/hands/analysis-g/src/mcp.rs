//! Analyzer-G decorates the public MCP contract of the independent Ghidra Hand.
use std::time::Instant;

use briareus_guidance::help;
use briareus_hand_core::{DiagnosticPolicy, HandError, Telemetry, ToolOutcome};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
        ReadResourceResponse, ReadResourceResult, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::Value;

use crate::{
    backend::{Backend, Connection},
    catalog::{Catalog, CatalogEntry, adapt_result},
    vocabulary::VocabularyMode,
};

pub(crate) const INSTRUCTIONS: &str = "Call get_help() first. Pass tool and optional operation for inputs and hints. Personal guidance is advisory.";
pub(crate) const GUIDE: help::Guide = help::Guide {
    uri: "skill://analyzer-g/SKILL.md",
    markdown: include_str!("guidance/SKILL.md"),
};

#[derive(Clone)]
pub struct Analyzer {
    pub backend: Backend,
    pub telemetry: Telemetry,
    pub guidance: crate::guidance::Guidance,
}

fn needs_catalog_refresh(request: &CallToolRequestParams) -> bool {
    if request.name == help::TOOL {
        return request
            .arguments
            .as_ref()
            .is_some_and(|args| args.contains_key("tool"));
    }
    request.name == "diagnostics"
        && matches!(
            request
                .arguments
                .as_ref()
                .and_then(|arguments| arguments.get("topic"))
                .and_then(Value::as_str),
            Some("capabilities" | "help" | "search" | "check")
        )
}

fn project_text_content(content: &mut ContentBlock) -> Result<(), ErrorData> {
    if let Some(text) = content.as_text()
        && let Ok(value @ (Value::Object(_) | Value::Array(_))) =
            serde_json::from_str::<Value>(&text.text)
    {
        *content = ContentBlock::text(adapt_result(value)?.to_string());
    }
    Ok(())
}

fn project_semantic_result(mut result: CallToolResult) -> Result<CallToolResult, ErrorData> {
    if let Some(value) = result.structured_content.take() {
        return Ok(CallToolResult::structured(adapt_result(value)?));
    }
    for content in &mut result.content {
        project_text_content(content)?;
    }
    Ok(result)
}

fn append_program_hint(result: &mut CallToolResult, mode: VocabularyMode) {
    if result.is_error != Some(true)
        || !result
            .structured_content
            .as_ref()
            .is_some_and(|v| v["failure_category"] == "program_not_open")
    {
        return;
    }
    let family = crate::families::name("program_session", mode);
    let operation = crate::families::operation("open_program", mode);
    result.content.push(ContentBlock::text(format!(
        "Check the current project session. Open its exact saved path using {family} (operation={operation}, auto_analyze=false)."
    )));
}

fn project_result_for_entry(
    entry: &CatalogEntry,
    result: CallToolResult,
) -> Result<CallToolResult, ErrorData> {
    if result.is_error == Some(true)
        || entry.group.is_none()
        || entry.group.as_deref() == Some("evidence")
        || entry.mode == VocabularyMode::Standard
    {
        Ok(result)
    } else {
        project_semantic_result(result)
    }
}

type PublicCall<'a> = (&'a CatalogEntry, serde_json::Map<String, Value>);

fn public_call_parts(
    catalog: &Catalog,
    request: CallToolRequestParams,
) -> Result<PublicCall<'_>, ErrorData> {
    let entry = catalog
        .get(request.name.as_ref())
        .ok_or_else(|| ErrorData::invalid_params("Unknown public tool", None))?;
    Ok((entry, request.arguments.unwrap_or_default()))
}

impl Analyzer {
    // Discovery refresh may recover a newer Ghidra catalog after rollout.
    // Never replay an already dispatched native mutation.
    async fn prepare_call(
        &self,
        request: &CallToolRequestParams,
    ) -> Result<(std::sync::Arc<Connection>, Catalog), ErrorData> {
        if needs_catalog_refresh(request) {
            self.backend.refresh_catalog().await?;
        }
        self.backend.current_connection_catalog().await
    }

    async fn invoke(
        &self,
        request: CallToolRequestParams,
        ctx: &RequestContext<RoleServer>,
        connection: &std::sync::Arc<Connection>,
        catalog: &Catalog,
    ) -> Result<CallToolResult, ErrorData> {
        let (entry, args) = public_call_parts(catalog, request)?;
        if let Some(result) = self.resolve_guidance(catalog, entry, &args, ctx).await? {
            return Ok(result);
        }
        self.dispatch_entry(connection, catalog, entry, args).await
    }

    async fn dispatch_entry(
        &self,
        connection: &std::sync::Arc<Connection>,
        catalog: &Catalog,
        entry: &CatalogEntry,
        args: serde_json::Map<String, Value>,
    ) -> Result<CallToolResult, ErrorData> {
        let (native_name, native_args) = entry.route(args.clone())?;
        if let Some(result) = catalog.local(entry.tool.name.as_ref(), &args) {
            return Ok(CallToolResult::structured(result?));
        }
        let native_call = CallToolRequestParams::new(native_name).with_arguments(native_args);
        let mut result = self.backend.call(connection, native_call).await?;
        append_program_hint(&mut result, entry.mode);
        project_result_for_entry(entry, result)
    }

    async fn resolve_guidance(
        &self,
        catalog: &Catalog,
        entry: &CatalogEntry,
        args: &serde_json::Map<String, Value>,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<Option<CallToolResult>, ErrorData> {
        let name = entry.tool.name.as_ref();
        if name != help::TOOL
            && !(name == "diagnostics" && args.get("topic").and_then(Value::as_str) == Some("help"))
        {
            return Ok(None);
        }
        let actor = self.guidance.actor(ctx)?;
        let query = crate::guidance::Query::parse(catalog, name, args.clone())?;
        let result = GUIDE.resolve(&query.selectors, |tool, op| catalog.help_for(tool, op))?;
        let result = match actor.as_ref() {
            Some(actor) => self.guidance.apply(actor, query.clone(), result).await?,
            None => result,
        };
        let result = self
            .guidance
            .combine_help(actor.as_ref(), &query, result)
            .await?;
        Ok(Some(CallToolResult::structured(result)))
    }

    fn record_invocation(
        &self,
        metric: &str,
        started: Instant,
        result: &mut CallToolResult,
        outcome: Result<(), HandError>,
    ) {
        let forwarded = forwarded_error(result);
        let stage = if forwarded_failure_kind(result).is_some() {
            "ghidra"
        } else {
            "analysis-g"
        };
        let category = failure_category(result, &outcome);
        remove_internal_outcome_metadata(result);
        // Keep a facade diagnostic for failed invocations. A caller rejection
        // already logged by its owner needs only the correlated facade span.
        self.telemetry.record_outcome_core(
            ToolOutcome::new("analysis-g", metric, started, outcome.as_ref().map(|_| ())),
            DiagnosticPolicy::from_backend_reported(
                forwarded.backend_reported && forwarded.caller_rejected,
            ),
            Some((stage, category)),
        );
    }
}

const FAILURE_CATEGORIES: &[&str] = &[
    "function_not_found",
    "program_not_open",
    "program_not_found",
    "journal_unavailable",
    "shutting_down",
    "request_too_large",
    "cancelled",
    "transfer_incomplete",
    "configuration",
    "invalid_argument",
    "project_not_open",
    "project_not_found",
    "project_busy",
    "project_closing",
    "routing_busy",
    "session_changed",
    "annotation_conflict",
    "invalid_parameter",
    "queue_timeout",
    "queue_full",
    "save_failed",
    "read_only",
    "engine_rejected",
    "project_locked",
    "outcome_unknown",
    "ghidra_unavailable",
    "invalid_response",
];

fn fallback_category(outcome: &Result<(), HandError>) -> &'static str {
    match outcome {
        Err(HandError::Invalid(_)) => "caller_rejected",
        Err(HandError::Transport) => "transport",
        _ => "native_failure",
    }
}

fn failure_category(result: &CallToolResult, outcome: &Result<(), HandError>) -> &'static str {
    if result.is_error == Some(true)
        && result
            .structured_content
            .as_ref()
            .is_some_and(|v| v["save_error"].is_string())
    {
        return "save_failed";
    }
    let code = result
        .structured_content
        .as_ref()
        .and_then(|v| v["failure_category"].as_str());
    // Treat all upstream text as untrusted, even on the private network.
    FAILURE_CATEGORIES
        .iter()
        .copied()
        .find(|&label| Some(label) == code)
        .unwrap_or_else(|| fallback_category(outcome))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ForwardedFailure {
    caller_rejected: bool,
    backend_reported: bool,
}

fn forwarded_error(result: &CallToolResult) -> ForwardedFailure {
    if result.is_error != Some(true) {
        return ForwardedFailure {
            caller_rejected: false,
            backend_reported: false,
        };
    }
    let kind = forwarded_failure_kind(result);
    ForwardedFailure {
        caller_rejected: kind == Some("caller_rejected"),
        backend_reported: forwarded_diagnostic_owner(result)
            && matches!(kind, Some("caller_rejected" | "runtime_error")),
    }
}

fn forwarded_failure_kind(result: &CallToolResult) -> Option<&str> {
    result
        .meta
        .as_ref()
        .and_then(|meta| meta.0.get("briareus.outcome"))
        .and_then(Value::as_str)
}

fn forwarded_diagnostic_owner(result: &CallToolResult) -> bool {
    result
        .meta
        .as_ref()
        .and_then(|meta| meta.0.get("briareus.diagnostic_owner"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn classify_native_result(result: &CallToolResult) -> Result<(), HandError> {
    if result.is_error != Some(true) {
        return Ok(());
    }
    if forwarded_error(result).caller_rejected {
        Err(HandError::Invalid("Ghidra rejected request".into()))
    } else {
        Err(HandError::Runtime("Ghidra operation failed"))
    }
}

fn invocation_error(error: ErrorData) -> CallToolResult {
    let mut result = CallToolResult::error(vec![ContentBlock::text(error.message.clone())]);
    let transport = match (error.code.0, error.message.as_ref()) {
        (-32603, crate::backend::UNKNOWN_OUTCOME) => Some(("outcome_unknown", false)),
        (-32603, crate::backend::UNAVAILABLE) => Some(("ghidra_unavailable", true)),
        _ => None,
    };
    if let Some((category, retryable)) = transport {
        result.structured_content = Some(serde_json::json!({
            "failure_category":category, "retryable":retryable, "message":error.message
        }));
    }
    result
}

fn classify_invocation(
    result: Result<CallToolResult, ErrorData>,
) -> (CallToolResult, Result<(), HandError>) {
    match result {
        Ok(value) => {
            let outcome = classify_native_result(&value);
            (value, outcome)
        }
        Err(error) => {
            let outcome = if error.code.0 == -32602 {
                HandError::Invalid("invalid request".into())
            } else {
                HandError::Transport
            };
            (invocation_error(error), Err(outcome))
        }
    }
}

fn remove_internal_outcome_metadata(result: &mut CallToolResult) {
    if let Some(meta) = &mut result.meta {
        meta.0.remove("briareus.outcome");
        meta.0.remove("briareus.diagnostic_owner");
        if meta.0.is_empty() {
            result.meta = None;
        }
    }
}

type Route = Result<(std::sync::Arc<Connection>, Catalog), ErrorData>;

impl Analyzer {
    async fn recorded_call(
        &self,
        route: &Route,
        request: CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        trace: (&str, Instant),
    ) -> CallToolResult {
        let (metric, started) = trace;
        self.telemetry
            .in_tool_span(("analysis-g", metric), started, None, async {
                let response = match route {
                    Ok((connection, catalog)) => {
                        self.invoke(request, context, connection, catalog).await
                    }
                    Err(error) => Err(error.clone()),
                };
                let (mut result, outcome) = classify_invocation(response);
                self.record_invocation(metric, started, &mut result, outcome);
                result
            })
            .await
    }

    fn metric<'a>(&self, route: &Route, name: &'a str) -> &'a str {
        let known = match route {
            Ok((_, catalog)) => catalog.get(name).is_some(),
            Err(_) => self.backend.known_metric(name),
        };
        if known { name } else { "unknown_tool" }
    }

    async fn annotate_hints(
        &self,
        route: &Route,
        request: &CallToolRequestParams,
        context: &RequestContext<RoleServer>,
        result: &mut CallToolResult,
    ) {
        let Ok((_, catalog)) = route else { return };
        let name = request.name.as_ref();
        if name == help::TOOL || catalog.get(name).is_none() {
            return;
        }
        let empty = serde_json::Map::new();
        let hints = crate::guidance::CallHintRequest {
            catalog,
            tool: name,
            args: request.arguments.as_ref().unwrap_or(&empty),
            context,
        };
        let _ = self.guidance.attach_call_hints(hints, result).await;
    }

    async fn dispatch_with_hints(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let route = self.prepare_call(&request).await;
        let metric = self.metric(&route, request.name.as_ref());
        let mut result = self
            .recorded_call(&route, request.clone(), &context, (metric, started))
            .await;
        self.annotate_hints(&route, &request, &context, &mut result)
            .await;
        Ok(CallToolResponse::Complete(result))
    }
}

impl ServerHandler for Analyzer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new("analysis-g", env!("CARGO_PKG_VERSION")))
        .with_instructions(INSTRUCTIONS)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(vec![GUIDE.resource()]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        Ok(ReadResourceResult::new(vec![GUIDE.read(&request.uri)?]).into())
    }
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.backend.refresh_catalog().await?.tools(),
        ))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.dispatch_with_hints(request, _context).await
    }
}

#[cfg(test)]
mod tests;
