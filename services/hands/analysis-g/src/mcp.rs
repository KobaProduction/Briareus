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
    confidence,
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
        || entry.mode == VocabularyMode::Standard
    {
        Ok(result)
    } else {
        project_semantic_result(result)
    }
}

fn public_call_parts(
    catalog: &Catalog,
    request: CallToolRequestParams,
) -> Result<(&CatalogEntry, serde_json::Map<String, Value>), ErrorData> {
    let entry = catalog
        .get(request.name.as_ref())
        .ok_or_else(|| ErrorData::invalid_params("Unknown public tool", None))?;
    Ok((entry, request.arguments.unwrap_or_default()))
}

fn confidence_read_target(
    input: &confidence::WriteInput,
) -> Result<serde_json::Map<String, Value>, ErrorData> {
    let mut args = confidence::read_selector(&confidence::ReadInput {
        project_id: input.project_id.clone(),
        program: input.program.clone(),
        address: input.address.clone(),
    })?;
    if input.confidence == confidence::Confidence::Traced {
        args.insert(
            "trace_reference".into(),
            Value::String(input.evidence.reference.clone()),
        );
    }
    Ok(args)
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
        if entry.native_name == confidence::READ_ROUTE {
            return self.read_confidence(connection, args).await;
        }
        if entry.native_name == confidence::WRITE_ROUTE {
            return self.write_confidence(connection, args).await;
        }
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

    async fn read_documentation(
        &self,
        connection: &std::sync::Arc<Connection>,
        args: serde_json::Map<String, Value>,
    ) -> Result<CallToolResult, ErrorData> {
        let request = CallToolRequestParams::new("get_function_documentation").with_arguments(args);
        self.backend.call(connection, request).await
    }

    async fn read_confidence(
        &self,
        connection: &std::sync::Arc<Connection>,
        args: serde_json::Map<String, Value>,
    ) -> Result<CallToolResult, ErrorData> {
        let target = confidence::parse_read(args)?;
        let selector = confidence::read_selector(&target)?;
        let result = self
            .read_documentation(connection, selector.clone())
            .await?;
        if result.is_error == Some(true) {
            return Ok(result);
        }
        let data = result.structured_content.ok_or_else(|| {
            ErrorData::internal_error(
                "Native function documentation had no structured result",
                None,
            )
        })?;
        self.interpret_confidence(connection, selector, data).await
    }

    async fn interpret_confidence(
        &self,
        connection: &std::sync::Arc<Connection>,
        mut selector: serde_json::Map<String, Value>,
        data: Value,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(reference) = confidence::stored_trace_reference(&data) {
            selector.insert("trace_reference".into(), Value::String(reference));
            let checked = self.read_documentation(connection, selector).await?;
            if checked.is_error != Some(true)
                && let Some(proof) = checked.structured_content
            {
                return Ok(CallToolResult::structured(confidence::interpret(&proof)?));
            }
        }
        Ok(CallToolResult::structured(confidence::interpret(&data)?))
    }

    async fn write_confidence(
        &self,
        connection: &std::sync::Arc<Connection>,
        args: serde_json::Map<String, Value>,
    ) -> Result<CallToolResult, ErrorData> {
        let input = confidence::parse_write(args)?;
        let target = confidence_read_target(&input)?;
        let prior = self.read_documentation(connection, target.clone()).await?;
        if prior.is_error == Some(true) {
            return Ok(prior);
        }
        let before = prior.structured_content.as_ref().ok_or_else(|| {
            ErrorData::internal_error("Native evidence preflight incomplete", None)
        })?;
        let prepared = confidence::planned_write(&input, before)?;
        let mutation =
            CallToolRequestParams::new("apply_function_documentation").with_arguments(prepared);
        let result = self.backend.call(connection, mutation).await?;
        if result.is_error == Some(true) {
            return Ok(result);
        }
        self.confidence_readback(connection, target, &input).await
    }

    async fn confidence_readback(
        &self,
        connection: &std::sync::Arc<Connection>,
        target: serde_json::Map<String, Value>,
        input: &confidence::WriteInput,
    ) -> Result<CallToolResult, ErrorData> {
        let result = self.read_documentation(connection, target).await?;
        if result.is_error == Some(true) {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "Native annotation dispatched; readback failed. Outcome unknown; do not retry automatically.",
            )]));
        }
        let Some(read) = result.structured_content else {
            return Ok(CallToolResult::error(vec![ContentBlock::text(
                "Native annotation dispatched; readback lacked evidence. Outcome unknown; inspect before retry.",
            )]));
        };
        match confidence::verify_write(input, &read) {
            Ok(value) => Ok(CallToolResult::structured(value)),
            Err(_) => Ok(CallToolResult::error(vec![ContentBlock::text(
                "Native annotation readback mismatch: partial or concurrent change; inspect before retry.",
            )])),
        }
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
mod tests {
    mod guidance_wire;
    mod vocabulary_wire;

    use super::*;
    use crate::catalog::tests::native_tool;
    use briareus_hand_core::{ServiceIdentity, TelemetryConfig};
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use rmcp::{
        ServiceExt,
        model::Tool,
        service::{RoleClient, RunningService},
        transport::{
            StreamableHttpClientTransport,
            streamable_http_client::StreamableHttpClientTransportConfig,
        },
    };
    use serde_json::json;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };
    use tokio::task::JoinHandle;

    fn error_result(kind: &str, owner: bool) -> CallToolResult {
        let mut result = CallToolResult::error(vec![ContentBlock::text("opaque error")]);
        let mut meta = rmcp::model::MetaObject::default();
        meta.0.insert("briareus.outcome".into(), json!(kind));
        meta.0
            .insert("briareus.diagnostic_owner".into(), json!(owner));
        result.meta = Some(meta);
        result
    }

    #[test]
    fn forwarded_outcome_is_typed_and_diagnostic_ownership_is_explicit() {
        for (kind, owner, caller_rejected, backend_reported) in [
            ("caller_rejected", true, true, true),
            ("caller_rejected", false, true, false),
            ("runtime_error", true, false, true),
            ("runtime_error", false, false, false),
            ("unknown", true, false, false),
        ] {
            let expected = ForwardedFailure {
                caller_rejected,
                backend_reported,
            };
            assert_eq!(forwarded_error(&error_result(kind, owner)), expected);
        }
    }

    #[test]
    fn opaque_error_text_never_claims_native_diagnostic_ownership() {
        let result = CallToolResult::error(vec![ContentBlock::text("caller rejected")]);
        assert_eq!(
            forwarded_error(&result),
            ForwardedFailure {
                caller_rejected: false,
                backend_reported: false
            },
        );
    }

    #[test]
    fn lightweight_vocabulary_diagnostics_do_not_reprobe_native_ghidra() {
        for topic in ["mode", "vocabulary", "health", "connection"] {
            let args = json!({"topic":topic}).as_object().unwrap().clone();
            let request = CallToolRequestParams::new("diagnostics").with_arguments(args);
            assert!(!needs_catalog_refresh(&request), "{topic}");
        }
        for topic in ["capabilities", "help", "search", "check"] {
            let args = json!({"topic":topic}).as_object().unwrap().clone();
            let request = CallToolRequestParams::new("diagnostics").with_arguments(args);
            assert!(needs_catalog_refresh(&request), "{topic}");
        }
        assert!(!needs_catalog_refresh(&CallToolRequestParams::new(
            "action_behavior"
        )));
    }

    fn serialize_list_result(tools: Vec<rmcp::model::Tool>) -> Vec<u8> {
        serde_json::to_vec(&ListToolsResult::with_all_items(tools)).unwrap()
    }

    async fn empty_catalog_metrics(fixture: &WireFixture) -> (usize, usize, usize) {
        let client_tools = fixture.client.peer().list_all_tools().await.unwrap();
        let diagnostics = client_tools
            .iter()
            .find(|tool| tool.name == "diagnostics")
            .unwrap();
        let request = json!({"topic":"help","subject":"diagnostics"});
        let help = fixture.structured("diagnostics", request).await;
        assert_eq!(help["name"], "diagnostics");
        let schema = json!(diagnostics.input_schema.as_ref());
        assert_eq!(help["input_schema"], schema);
        let count = client_tools.len();
        let client_json = serialize_list_result(client_tools);
        let server_tools = fixture.backend.refresh_catalog().await.unwrap().tools();
        assert_eq!(client_json, serialize_list_result(server_tools));
        let help_bytes = serde_json::to_vec(&help).unwrap().len();
        (count, client_json.len(), help_bytes)
    }

    #[tokio::test]
    async fn help_resource_and_tool_share_guide_without_invoking_operations() {
        let fixture = WireFixture::start().await;
        assert_guide_resource(&fixture).await;
        assert_public_get_help_contract(&fixture).await;
        fixture.shutdown().await;
    }

    async fn assert_guide_resource(fixture: &WireFixture) {
        let peer = fixture.client.peer();
        assert_eq!(
            peer.list_all_resources().await.unwrap(),
            vec![GUIDE.resource()]
        );
        let resource = peer
            .read_resource(ReadResourceRequestParams::new(GUIDE.uri))
            .await
            .unwrap();
        let guide = fixture.structured("get_help", json!({})).await;
        assert_eq!(guide["guide"], json!(resource.contents)[0]["text"]);
        assert_eq!(guide["uri"], GUIDE.uri);
        assert_invalid_guide_resource(peer).await;
    }

    async fn assert_invalid_guide_resource(peer: &rmcp::service::Peer<RoleClient>) {
        assert!(
            peer.read_resource(ReadResourceRequestParams::new(
                "skill://analyzer-g/../private"
            ))
            .await
            .is_err()
        );
    }

    async fn assert_public_get_help_contract(fixture: &WireFixture) {
        let tools = fixture.client.peer().list_all_tools().await.unwrap();
        let advertised = tools.iter().find(|t| t.name == "get_help").unwrap();
        assert_eq!(json!(advertised)["annotations"]["readOnlyHint"], true);
        let info = fixture
            .structured("get_help", json!({"tool":"get_help"}))
            .await;
        assert_eq!(info["name"], "get_help");
        assert_eq!(info["annotations"]["readOnlyHint"], true);
        assert_eq!(info["inputSchema"], json!(advertised.input_schema));
        assert_eq!(fixture.native.calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn help_rejects_unpublished_and_invalid_selectors_without_dispatch() {
        let fixture = WireFixture::start().await;
        for args in invalid_help_selectors() {
            let response = fixture
                .client
                .peer()
                .call_tool(WireFixture::request("get_help", args))
                .await;
            assert!(response.is_err() || response.is_ok_and(|r| r.is_error == Some(true)));
        }
        assert_eq!(fixture.native.calls.load(Ordering::SeqCst), 0);
        fixture.shutdown().await;
    }

    fn invalid_help_selectors() -> Vec<Value> {
        vec![
            json!({"operation":"close_project"}),
            json!({"tool":"firmware_read"}),
            json!({"tool":"diagnostics","operation":"bogus"}),
            json!({"tool":"list_functions"}),
            json!({"tool":" "}),
            json!({"tool":2}),
            json!({"tool":"x".repeat(129)}),
            json!({"tool":"get_help","project_id":"other"}),
        ]
    }

    #[tokio::test]
    async fn empty_session_tool_list_and_help_never_dispatch_to_native() {
        let fixture = WireFixture::start().await;
        let (count, list_bytes, help_bytes) = empty_catalog_metrics(&fixture).await;
        assert_eq!(
            (count, list_bytes, help_bytes),
            empty_catalog_metrics(&fixture).await
        );
        assert_eq!(fixture.native.calls.load(Ordering::SeqCst), 0);
        println!(
            "fixture tools={count}; list JSON bytes={list_bytes}; help JSON bytes={help_bytes}"
        );
        fixture.shutdown().await;
    }

    #[derive(Clone)]
    struct Native {
        calls: Arc<AtomicUsize>,
        in_flight: Arc<AtomicUsize>,
        max_in_flight: Arc<AtomicUsize>,
        catalog_generation: Arc<AtomicUsize>,
    }

    impl Native {
        fn new() -> Self {
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
                in_flight: Arc::new(AtomicUsize::new(0)),
                max_in_flight: Arc::new(AtomicUsize::new(0)),
                catalog_generation: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn discovery_tool(name: &str, properties: Value, required: Value) -> Tool {
            Tool::new(
                name.to_owned(),
                "Read-only catalog discovery",
                json!({"type":"object","properties":properties,"required":required})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
        }

        fn base_tools() -> Vec<Tool> {
            let mut tools = Self::seed_tools();
            tools.extend(Self::query_tools());
            let names = [
                "get_function_callers",
                "get_function_callees",
                "get_xrefs_to",
                "get_xrefs_from",
            ];
            tools.extend(names.into_iter().map(Self::reference_tool));
            tools
        }

        fn seed_tools() -> Vec<Tool> {
            vec![
                native_tool(
                    "list_functions",
                    "function",
                    json!({"project_id":{"type":"string"},"program":{"type":"string"}}),
                    json!(["project_id", "program"]),
                ),
                Tool::new(
                    "job_status",
                    "Durable job state",
                    json!({"type":"object","properties":{"job_id":{"type":"string"}},
                        "required":["job_id"]})
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            ]
        }

        fn query_tools() -> impl Iterator<Item = Tool> {
            [
                "get_function_count",
                "list_functions_enhanced",
                "search_functions",
                "search_functions_enhanced",
            ]
            .into_iter()
            .map(|name| {
                native_tool(
                    name,
                    "function",
                    json!({
                        "project_id":{"type":"string"}, "program":{"type":"string"},
                        "offset":{"type":"integer"}, "limit":{"type":"integer"}
                    }),
                    json!(["project_id", "program"]),
                )
            })
        }

        fn reference_tool(name: &str) -> Tool {
            let category = if name.starts_with("get_function") {
                "function"
            } else {
                "reference"
            };
            native_tool(
                name,
                category,
                json!({
                    "project_id":{"type":"string"}, "program":{"type":"string"},
                    "name":{"type":"string"}, "address":{"type":"string"},
                    "offset":{"type":"integer"}, "limit":{"type":"integer"}
                }),
                json!(["project_id", "program"]),
            )
        }

        fn catalog_tools(&self) -> Vec<Tool> {
            let mut tools = Self::base_tools();
            tools.extend(Self::discovery_tools());
            if self.catalog_generation.load(Ordering::SeqCst) != 0 {
                tools.push(native_tool(
                    "get_firmware_guid_relations",
                    "analysis",
                    json!({"project_id":{"type":"string"},"program":{"type":"string"}}),
                    json!(["project_id", "program"]),
                ));
            }
            tools
        }

        fn discovery_tools() -> Vec<Tool> {
            vec![
                Self::discovery_tool(
                    "search_tools",
                    json!({"query":{"type":"string"},"limit":{"type":"integer"}}),
                    json!(["query"]),
                ),
                Self::discovery_tool(
                    "check_tools",
                    json!({"tools":{"type":"string"}}),
                    json!(["tools"]),
                ),
                Self::discovery_tool("list_tool_groups", json!({}), json!([])),
                Self::discovery_tool(
                    "load_tool_group",
                    json!({"group":{"type":"string"}}),
                    json!(["group"]),
                ),
            ]
        }

        async fn execute(&self, request: CallToolRequestParams) -> CallToolResponse {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let args = request.arguments.unwrap_or_default();
            if request.name == "job_status" {
                return CallToolResponse::Complete(CallToolResult::structured(
                    json!({"job_id":args["job_id"],"output":"{\"functions\": []}","state":"succeeded"}),
                ));
            }
            if let Some(result) = Self::reference_reply(request.name.as_ref(), &args) {
                return result;
            }
            if !Self::valid_listing(request.name.as_ref(), &args) {
                return CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text("native selector error"),
                ]));
            }
            self.concurrent_listing(&args).await
        }

        fn reference_reply(
            name: &str,
            args: &serde_json::Map<String, Value>,
        ) -> Option<CallToolResponse> {
            match name {
                "get_function_callers" | "get_function_callees" => Some(Self::call_reply(args)),
                "get_xrefs_to" | "get_xrefs_from" => Some(Self::xref_reply(args)),
                _ => None,
            }
        }

        fn call_reply(args: &serde_json::Map<String, Value>) -> CallToolResponse {
            if args.get("name").and_then(Value::as_str).is_none() {
                return CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text("missing selector"),
                ]));
            }
            CallToolResponse::Complete(CallToolResult::structured(json!({
                "functions":[{"function_name":"native_f", "address":"0x1000"}]
            })))
        }

        fn xref_reply(args: &serde_json::Map<String, Value>) -> CallToolResponse {
            if args.get("address").and_then(Value::as_str).is_none() {
                return CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text("missing address"),
                ]));
            }
            CallToolResponse::Complete(CallToolResult::structured(json!({"references":[]})))
        }

        fn valid_listing(name: &str, args: &serde_json::Map<String, Value>) -> bool {
            matches!(
                name,
                "list_functions_enhanced"
                    | "search_functions"
                    | "search_functions_enhanced"
                    | "list_functions"
                    | "get_function_count"
            ) && args.contains_key("program")
                && args.contains_key("project_id")
        }

        async fn concurrent_listing(
            &self,
            args: &serde_json::Map<String, Value>,
        ) -> CallToolResponse {
            let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(100)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            CallToolResponse::Complete(CallToolResult::structured(json!({
                "project":args["project_id"],
                "functions":[{"function_name":"native_f",
                    "decompiled_code":"int native_f(void) { return 1; }"}]
            })))
        }
    }

    impl ServerHandler for Native {
        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            Ok(ListToolsResult::with_all_items(self.catalog_tools()))
        }

        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            Ok(self.execute(request).await)
        }
    }

    fn service_identity(id: &str) -> ServiceIdentity {
        briareus_service_catalog::builtin_services()
            .unwrap()
            .into_iter()
            .find(|service| service.id == id)
            .unwrap()
    }

    fn fixture_telemetry() -> Telemetry {
        Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "analyzer-g-test".into(),
            scope: "analysis-g".into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(30),
        })
        .unwrap()
    }

    async fn serve_loopback(router: axum::Router) -> (String, JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (url, task)
    }

    async fn connect_public_client(url: String) -> RunningService<RoleClient, ()> {
        let transport = StreamableHttpClientTransport::with_client(
            reqwest::Client::new(),
            StreamableHttpClientTransportConfig::with_uri(url).reinit_on_expired_session(false),
        );
        ().serve(transport).await.unwrap()
    }

    async fn start_delayed_native(address: std::net::SocketAddr) -> JoinHandle<()> {
        let router = private_mcp_router(
            Native::new(),
            service_identity("ghidra"),
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let listener = tokio::net::TcpListener::bind(address).await.unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() })
    }

    #[tokio::test]
    async fn startup_retries_unavailable_catalog_until_upstream_ready() {
        let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = reservation.local_addr().unwrap();
        drop(reservation);
        let backend = Backend::new(format!("http://{address}/mcp")).unwrap();
        let probe = tokio::spawn({
            let backend = backend.clone();
            async move { crate::runtime::await_catalog(&backend, Duration::from_secs(8)).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let native = start_delayed_native(address).await;
        assert!(probe.await.unwrap().is_ok());
        backend.close().await;
        native.abort();
    }

    async fn start_upstream(native: Native) -> (Backend, JoinHandle<()>) {
        let router = private_mcp_router(
            native,
            service_identity("ghidra"),
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let (url, task) = serve_loopback(router).await;
        (Backend::new(url).unwrap(), task)
    }

    async fn start_public(backend: Backend) -> (RunningService<RoleClient, ()>, JoinHandle<()>) {
        let handler = Analyzer {
            backend,
            telemetry: fixture_telemetry(),
            guidance: Default::default(),
        };
        let router = private_mcp_router(
            handler,
            service_identity("analysis-g"),
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let (url, task) = serve_loopback(router).await;
        (connect_public_client(url).await, task)
    }

    struct WireFixture {
        native: Native,
        backend: Backend,
        client: RunningService<RoleClient, ()>,
        public_task: JoinHandle<()>,
        upstream_task: JoinHandle<()>,
    }

    impl WireFixture {
        async fn start() -> Self {
            let native = Native::new();
            let (backend, upstream_task) = start_upstream(native.clone()).await;
            let (client, public_task) = start_public(backend.clone()).await;
            Self {
                native,
                backend,
                client,
                public_task,
                upstream_task,
            }
        }

        fn request(name: &'static str, args: Value) -> CallToolRequestParams {
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone())
        }

        async fn invoke(&self, name: &'static str, args: Value) -> CallToolResult {
            self.client
                .peer()
                .call_tool(Self::request(name, args))
                .await
                .unwrap()
        }

        async fn structured(&self, name: &'static str, args: Value) -> Value {
            self.invoke(name, args).await.structured_content.unwrap()
        }

        async fn assert_initial_catalog(&self) {
            let tools = self.client.peer().list_all_tools().await.unwrap();
            assert!(tools.iter().any(|tool| tool.name == "query_actions"));
            assert!(tools.iter().any(|tool| tool.name == "diagnostics"));
            assert!(!tools.iter().any(|tool| tool.name == "list_functions"));
            assert!(tools.iter().any(|tool| tool.name == "job_query"));
            assert!(!tools.iter().any(|tool| tool.name == "job_status"));
            assert!(!tools.iter().any(|tool| tool.name == "load_tool_group"));
            let missing = self
                .structured(
                    "diagnostics",
                    json!({"topic":"check","subject":"firmware_read"}),
                )
                .await;
            assert_eq!(missing["results"]["firmware_read"]["status"], "not_found");
        }

        fn retired_requests() -> [(&'static str, Value); 7] {
            [
                ("load_tool_group", json!({"group":"analysis"})),
                ("list_tool_groups", json!({})),
                ("check_tools", json!({"tools":"list_actions"})),
                ("query_actions", json!({"kind":"list","project_id":"alpha"})),
                (
                    "list_actions",
                    json!({"project_id":"alpha","program":"a.elf"}),
                ),
                (
                    "get_inbound_action_links",
                    json!({"project_id":"alpha","program":"a.elf","action":"main"}),
                ),
                (
                    "get_xrefs_to",
                    json!({"project_id":"alpha","program":"a.elf","address":"mem:1000"}),
                ),
            ]
        }

        async fn assert_retired_and_incomplete_calls_never_reach_native(&self) {
            let count = self.native.calls.load(Ordering::SeqCst);
            for (name, args) in Self::retired_requests() {
                let response = self
                    .client
                    .peer()
                    .call_tool(Self::request(name, args))
                    .await;
                assert!(
                    response.is_err() || response.is_ok_and(|value| value.is_error == Some(true))
                );
            }
            assert_eq!(self.native.calls.load(Ordering::SeqCst), count);
        }

        async fn assert_catalog_added(&self) {
            self.native.catalog_generation.store(1, Ordering::SeqCst);
            let found = self
                .structured(
                    "diagnostics",
                    json!({"topic":"search","subject":"firmware_guid_relations"}),
                )
                .await;
            assert_eq!(found["matches"][0]["name"], "firmware_read");
        }

        async fn assert_group_views(&self) {
            let groups = self
                .structured("diagnostics", json!({"topic":"capabilities"}))
                .await;
            assert!(
                groups["groups"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(Self::contains_guid_tool)
            );
            self.assert_public_help().await;
        }

        async fn assert_public_help(&self) {
            let help = self
                .structured(
                    "diagnostics",
                    json!({
                        "topic":"help", "subject":"firmware_read",
                        "operation":"get_firmware_guid_relations"
                    }),
                )
                .await;
            assert_eq!(help["owner"], "ghidra");
            assert_eq!(help["family"], "firmware_read");
            assert_eq!(help["operation_id"], "get_firmware_guid_relations");
            self.assert_help_equivalence(&help).await;
        }

        async fn assert_help_equivalence(&self, help: &Value) {
            let calls = self.native.calls.load(Ordering::SeqCst);
            self.assert_help_family().await;
            let detail = self
                .structured(
                    "get_help",
                    json!({
                        "tool":"firmware_read", "operation":"get_firmware_guid_relations"
                    }),
                )
                .await;
            assert_eq!(&detail, help);
            assert_eq!(self.native.calls.load(Ordering::SeqCst), calls);
        }

        async fn assert_help_family(&self) {
            let family = self
                .structured("get_help", json!({"tool":"firmware_read"}))
                .await;
            assert!(
                family["operations"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("get_firmware_guid_relations"))
            );
        }

        fn contains_guid_tool(group: &Value) -> bool {
            group["tools"]
                .as_array()
                .is_some_and(|tools| tools.iter().any(|tool| tool == "firmware_read"))
        }

        async fn assert_catalog_removed_without_native_dispatch(&self) {
            self.native.catalog_generation.store(0, Ordering::SeqCst);
            let removed = self
                .structured(
                    "diagnostics",
                    json!({"topic":"check","subject":"firmware_read"}),
                )
                .await;
            assert_eq!(removed["results"]["firmware_read"]["status"], "not_found");
            assert_eq!(self.native.calls.load(Ordering::SeqCst), 0);
        }

        async fn assert_concurrent_native_forwarding(&self) {
            let (a, b) = tokio::join!(
                self.invoke(
                    "query_actions",
                    json!({"kind":"list","project_id":"alpha","program":"a.elf"})
                ),
                self.invoke(
                    "query_actions",
                    json!({"kind":"list","project_id":"beta","program":"b.elf"})
                ),
            );
            Self::assert_forwarded_actions(a, b);
            assert_eq!(self.native.max_in_flight.load(Ordering::SeqCst), 2);
        }

        fn assert_forwarded_actions(a: CallToolResult, b: CallToolResult) {
            let a = a.structured_content.unwrap();
            let b = b.structured_content.unwrap();
            assert_eq!(a["project"], "alpha");
            assert_eq!(b["project"], "beta");
            assert_eq!(a["actions"][0]["action_name"], "native_f");
            assert_eq!(
                a["actions"][0]["behavior"],
                "int native_f(void) { return 1; }"
            );
        }

        async fn assert_read_only_reference_families(&self) {
            let call = self.structured("query_action_links", json!({
                "project_id":"alpha", "program":"a.elf", "direction":"inbound", "action":"main"
            })).await;
            assert_eq!(call["actions"][0]["action_name"], "native_f");
            let refs = self
                .structured(
                    "query_references",
                    json!({
                        "project_id":"alpha", "program":"a.elf",
                        "direction":"outbound", "address":"mem:1000"
                    }),
                )
                .await;
            assert!(refs.is_object());
            self.assert_invalid_reference_never_reaches_native().await;
        }

        async fn assert_invalid_reference_never_reaches_native(&self) {
            let called = self.native.calls.load(Ordering::SeqCst);
            let invalid = self
                .client
                .peer()
                .call_tool(Self::request(
                    "query_action_links",
                    json!({
                        "project_id":"alpha","program":"a.elf","direction":"wrong","action":"main"
                    }),
                ))
                .await;
            assert!(invalid.is_err() || invalid.is_ok_and(|value| value.is_error == Some(true)));
            assert_eq!(self.native.calls.load(Ordering::SeqCst), called);
        }

        async fn assert_opaque_jobs_and_native_name_denial(&self) {
            let status = self
                .structured(
                    "job_query",
                    json!({"operation":"job_status","job_id":"test-job"}),
                )
                .await;
            assert_eq!(status["output"], "{\"functions\": []}");
            let denied = self
                .invoke(
                    "list_functions",
                    json!({"project_id":"alpha","program":"a.elf"}),
                )
                .await;
            assert_eq!(denied.is_error, Some(true));
            assert_eq!(self.native.calls.load(Ordering::SeqCst), 3);
        }

        async fn shutdown(mut self) {
            let _ = self.client.close_with_timeout(Duration::from_secs(2)).await;
            self.backend.close().await;
        }
    }

    impl Drop for WireFixture {
        fn drop(&mut self) {
            self.public_task.abort();
            self.upstream_task.abort();
        }
    }

    async fn start_vocabulary_backends() -> (Native, Backend, Backend, JoinHandle<()>) {
        let native = Native::new();
        let router = private_mcp_router(
            native.clone(),
            service_identity("ghidra"),
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let (url, native_task) = serve_loopback(router).await;
        let command = Backend::new(url.clone()).unwrap();
        let standard = Backend::with_mode(url, VocabularyMode::Standard).unwrap();
        (native, command, standard, native_task)
    }

    async fn assert_vocabulary_facade_names(
        client_a: &RunningService<RoleClient, ()>,
        client_b: &RunningService<RoleClient, ()>,
    ) {
        let names_a = client_a.peer().list_all_tools().await.unwrap();
        let names_b = client_b.peer().list_all_tools().await.unwrap();
        assert!(names_a.iter().any(|tool| tool.name == "query_actions"));
        assert!(!names_a.iter().any(|tool| tool.name == "query_functions"));
        assert!(names_b.iter().any(|tool| tool.name == "query_functions"));
        assert!(!names_b.iter().any(|tool| tool.name == "query_actions"));
    }

    fn vocabulary_fixture_requests() -> (CallToolRequestParams, CallToolRequestParams) {
        let args = json!({"kind":"list","project_id":"alpha","program":"a.elf"});
        let request_a = CallToolRequestParams::new("query_actions")
            .with_arguments(args.as_object().unwrap().clone());
        let request_b = CallToolRequestParams::new("query_functions")
            .with_arguments(args.as_object().unwrap().clone());
        (request_a, request_b)
    }

    async fn assert_vocabulary_facade_calls(
        client_a: &RunningService<RoleClient, ()>,
        client_b: &RunningService<RoleClient, ()>,
    ) {
        let (request_a, request_b) = vocabulary_fixture_requests();
        let (a, b) = tokio::join!(
            client_a.peer().call_tool(request_a),
            client_b.peer().call_tool(request_b)
        );
        assert_eq!(
            a.unwrap().structured_content.unwrap()["actions"][0]["action_name"],
            "native_f"
        );
        assert_eq!(
            b.unwrap().structured_content.unwrap()["functions"][0]["function_name"],
            "native_f"
        );
    }

    #[tokio::test]
    async fn command_and_standard_facades_use_same_native_owner_without_cross_talk() {
        let (native, command, standard, native_task) = start_vocabulary_backends().await;
        let (mut client_a, task_a) = start_public(command.clone()).await;
        let (mut client_b, task_b) = start_public(standard.clone()).await;
        assert_vocabulary_facade_names(&client_a, &client_b).await;
        assert_vocabulary_facade_calls(&client_a, &client_b).await;
        assert_eq!(native.calls.load(Ordering::SeqCst), 2);
        let _ = client_a.close_with_timeout(Duration::from_secs(2)).await;
        let _ = client_b.close_with_timeout(Duration::from_secs(2)).await;
        command.close().await;
        standard.close().await;
        task_a.abort();
        task_b.abort();
        native_task.abort();
    }

    #[tokio::test]
    async fn two_independent_mcp_services_forward_once_and_keep_concurrency() {
        let fixture = WireFixture::start().await;
        fixture.assert_initial_catalog().await;
        fixture
            .assert_retired_and_incomplete_calls_never_reach_native()
            .await;
        fixture.assert_catalog_added().await;
        fixture.assert_group_views().await;
        fixture
            .assert_catalog_removed_without_native_dispatch()
            .await;
        fixture.assert_concurrent_native_forwarding().await;
        fixture.assert_opaque_jobs_and_native_name_denial().await;
        fixture.assert_read_only_reference_families().await;
        fixture.shutdown().await;
    }
}
