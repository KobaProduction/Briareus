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

fn missing_program(result: &CallToolResult) -> bool {
    result.is_error == Some(true)
        && result.content.iter().any(|content| {
            content
                .as_text()
                .is_some_and(|text| text.text.contains("Program not found:"))
        })
}

fn append_program_state(result: &mut CallToolResult, state: Value, mode: VocabularyMode) {
    let family = crate::families::name("program_session", mode);
    let operation = crate::families::operation("open_program", mode);
    result.content.push(ContentBlock::text(format!(
        "Program not open. Active programs: {}. Open a saved path using {} (operation={}).",
        state, family, operation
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
    async fn invoke(
        &self,
        request: CallToolRequestParams,
        ctx: &RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        if needs_catalog_refresh(&request) {
            self.backend.refresh_catalog().await?;
        }
        let (connection, catalog) = self.backend.current_connection_catalog().await?;
        let (entry, args) = public_call_parts(&catalog, request)?;
        if let Some(result) = self.resolve_guidance(&catalog, entry, &args, ctx).await? {
            return Ok(result);
        }
        self.dispatch_entry(&connection, &catalog, entry, args)
            .await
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
        self.enrich_program_error(connection, &mut result, entry.mode)
            .await;
        project_result_for_entry(entry, result)
    }

    async fn enrich_program_error(
        &self,
        connection: &std::sync::Arc<Connection>,
        result: &mut CallToolResult,
        mode: VocabularyMode,
    ) {
        if !missing_program(result) {
            return;
        }
        let call = CallToolRequestParams::new("list_open_programs");
        match self.backend.call(connection, call).await {
            Ok(state) if state.is_error != Some(true) => {
                if let Some(data) = state.structured_content {
                    append_program_state(result, data, mode);
                }
            }
            _ => result
                .content
                .push(ContentBlock::text("Active program state unavailable")),
        }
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
        let backend_reported = forwarded_error(result).backend_reported;
        remove_internal_outcome_metadata(result);
        self.telemetry.record_outcome_with_policy(
            ToolOutcome::new("analysis-g", metric, started, outcome.as_ref().map(|_| ())),
            DiagnosticPolicy::from_backend_reported(backend_reported),
        );
    }
}

/// A native failure only suppresses this Hand's diagnostic when the upstream
/// provides a recognized outcome and explicitly claims diagnostic ownership.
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
            (
                CallToolResult::error(vec![ContentBlock::text(error.message)]),
                Err(outcome),
            )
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

impl Analyzer {
    async fn annotate_hints(
        &self,
        name: &str,
        arguments: &serde_json::Map<String, Value>,
        context: &RequestContext<RoleServer>,
        result: &mut CallToolResult,
    ) {
        if let Ok(catalog) = self.backend.catalog().await {
            let _ = self
                .guidance
                .attach_call_hints(
                    crate::guidance::CallHintRequest {
                        catalog: &catalog,
                        tool: name,
                        args: arguments,
                        context,
                    },
                    result,
                )
                .await;
        }
    }

    async fn dispatch_with_hints(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let name = request.name.to_string();
        let known = self
            .backend
            .catalog()
            .await
            .is_ok_and(|c| c.get(&name).is_some());
        let metric = if known { name.as_str() } else { "unknown_tool" };
        let arguments = request.arguments.clone().unwrap_or_default();
        let (mut result, outcome) = classify_invocation(self.invoke(request, &_context).await);
        self.record_invocation(metric, started, &mut result, outcome);
        if known && name != help::TOOL {
            self.annotate_hints(&name, &arguments, &_context, &mut result)
                .await;
        }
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
