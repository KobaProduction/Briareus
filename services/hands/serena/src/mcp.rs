//! MCP transport adapter; the upstream tool catalog and payload remain opaque.
use crate::{
    config::{self, Project, Rejected, Settings},
    projects::{INTERNAL_CATEGORY_KEY, INTERNAL_OUTCOME_KEY, INTERNAL_STAGE_KEY, Manager},
};
use anyhow::{Context, Result, ensure};
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use briareus_hand_core::{
    DiscoveryConfig, DiscoveryRegistry, HandError, ServiceIdentity, Telemetry, TelemetryConfig,
    ToolOutcome,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    net::SocketAddr,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tokio::sync::watch;

const BLOCKED: &[&str] = &[
    "activate_project",
    "execute_shell_command",
    "switch_modes",
    "register_project",
    "list_projects",
    "stop_project",
    "unregister_project",
    "serena_repl",
    "remove_project",
    "open_dashboard",
];
const MANAGEMENT: &[&str] = &[
    "register_project",
    "list_projects",
    "stop_project",
    "unregister_project",
];

fn status_schema() -> Value {
    json!({
        "type":"object",
        "properties":{
            "project":{
                "type":"object","additionalProperties":false,
                "properties":{"project_id":{"type":"string","pattern":"^[a-z][a-z0-9_-]{0,62}$"},"folder":{"type":"string","minLength":1}},
                "required":["project_id","folder"]
            },
            "state":{"type":"string","enum":["stopped","running","busy"]},
            "active_calls":{"type":"integer","default":0},
            "idle_seconds":{"type":"number","default":0}
        },
        "required":["project","state"]
    })
}
fn input_schema(properties: Value, required: &[&str]) -> Value {
    let mut schema = json!({"type":"object","properties":properties,"additionalProperties":false});
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    schema
}

fn local_tool(
    name: &str,
    title: &str,
    description: &str,
    input_schema: Value,
    output_schema: Option<Value>,
) -> Tool {
    let mut tool =
        json!({"name":name,"title":title,"description":description,"inputSchema":input_schema});
    if let Some(output_schema) = output_schema {
        tool["outputSchema"] = output_schema;
    }
    serde_json::from_value(tool).expect("local schema")
}

fn local_catalog() -> Vec<Tool> {
    let id = || json!({"type":"string"});
    [
        ("register_project","Register Project","Register an existing Server workspace folder; each project gets its own Serena process.",input_schema(json!({"project_id":id(),"folder":{"type":"string"}}),&["project_id","folder"]),Some(status_schema())),
        ("list_projects","List Projects","List registered Server projects, active operations and idle process state.",input_schema(json!({}),&[]),Some(json!({"type":"object","properties":{"result":{"type":"array","items":status_schema()}},"required":["result"],"x-fastmcp-wrap-result":true}))),
        ("stop_project","Stop Project","Stop one idle project process; source files and registration remain intact.",input_schema(json!({"project_id":id()}),&["project_id"]),None),
        ("unregister_project","Unregister Project","Stop and unregister one project without deleting its Server files.",input_schema(json!({"project_id":id()}),&["project_id"]),None),
    ]
    .into_iter()
    .map(|(name, title, description, input, output)| local_tool(name, title, description, input, output))
    .collect()
}

fn add_project_property(schema: &mut JsonObject) -> Result<()> {
    let properties = schema
        .entry("properties")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("invalid upstream properties")?;
    ensure!(
        !properties.contains_key("project_id"),
        "upstream tool conflicts with project routing"
    );
    properties.insert("project_id".into(),json!({"type":"string","pattern":"^[a-z][a-z0-9_-]{0,62}$","description":"Registered Server project for this operation."}));
    Ok(())
}

fn require_project_property(schema: &mut JsonObject) -> Result<()> {
    let required = schema
        .entry("required")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("invalid upstream required fields")?;
    ensure!(
        !required.iter().any(|v| v == "project_id"),
        "upstream tool conflicts with project routing"
    );
    required.push(json!("project_id"));
    Ok(())
}

fn scoped_catalog(upstream: Vec<Tool>) -> Result<Vec<Tool>> {
    let mut result = local_catalog();
    let mut seen: HashSet<String> = MANAGEMENT.iter().map(|s| s.to_string()).collect();
    for mut tool in upstream {
        if BLOCKED.contains(&tool.name.as_ref()) {
            continue;
        }
        ensure!(seen.insert(tool.name.to_string()), "duplicate Serena tool");
        let schema = Arc::make_mut(&mut tool.input_schema);
        add_project_property(schema)?;
        require_project_property(schema)?;
        result.push(tool);
    }
    Ok(result)
}
fn local_reply(value: Value) -> CallToolResult {
    let mut reply = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
    reply.structured_content = Some(value);
    reply
}
fn tool_error(message: impl Into<String>) -> CallToolResult {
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

fn expected_upstream_rejection(name: &str, reply: &CallToolResult) -> bool {
    reply.is_error == Some(true)
        && upstream_error_text(reply).is_some_and(|text| {
            expected_symbol_rejection(name, text) || expected_memory_rejection(name, text)
        })
}

fn private_meta_value<'a>(reply: &'a CallToolResult, key: &str) -> Option<&'a str> {
    reply.meta.as_ref()?.0.get(key)?.as_str()
}

fn strip_private_metadata(reply: &mut CallToolResult) {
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

fn tool_outcome(name: &str, result: &Result<CallToolResult, HandError>) -> Result<(), HandError> {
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

fn failure_detail(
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

fn public_error(error: anyhow::Error) -> HandError {
    if let Some(rejection) = error.downcast_ref::<Rejected>() {
        HandError::Invalid(rejection.0.into())
    } else {
        HandError::Transport
    }
}
fn invalid(message: &str) -> HandError {
    HandError::Invalid(message.to_owned())
}

fn require_empty_arguments(args: &JsonObject) -> Result<(), HandError> {
    if !args.is_empty() {
        return Err(invalid("unexpected arguments"));
    }
    Ok(())
}

fn remove_string_argument(args: &mut JsonObject, key: &str) -> Option<String> {
    args.remove(key)
        .and_then(|value| value.as_str().map(str::to_owned))
}

#[derive(Clone)]
struct Hand {
    manager: Arc<Manager>,
    telemetry: Telemetry,
    user_guidance: Option<(GuidanceRepository, Authority)>,
}

impl Hand {
    async fn list_projects_reply(&self, args: &JsonObject) -> Result<CallToolResult, HandError> {
        require_empty_arguments(args)?;
        let entries = json!(self.manager.list().await);
        // Array in text content, object wrapper for MCP outputSchema clients.
        let mut reply = CallToolResult::success(vec![ContentBlock::text(entries.to_string())]);
        reply.structured_content = Some(json!({"result":entries}));
        Ok(reply)
    }

    async fn register_project_reply(
        &self,
        id: String,
        mut args: JsonObject,
    ) -> Result<CallToolResult, HandError> {
        let folder = remove_string_argument(&mut args, "folder")
            .ok_or_else(|| invalid("folder is required"))?;
        require_empty_arguments(&args)?;
        let status = self
            .manager
            .register(Project {
                project_id: id,
                folder: folder.into(),
            })
            .await
            .map_err(public_error)?;
        Ok(local_reply(json!(status)))
    }

    async fn stop_project_reply(
        &self,
        name: &str,
        id: &str,
        args: &JsonObject,
    ) -> Result<CallToolResult, HandError> {
        require_empty_arguments(args)?;
        self.manager
            .stop(id, name == "unregister_project")
            .await
            .map_err(public_error)?;
        Ok(CallToolResult::success(vec![]))
    }

    async fn dispatch(
        &self,
        name: &str,
        mut args: JsonObject,
    ) -> Result<CallToolResult, HandError> {
        if name == "list_projects" {
            return self.list_projects_reply(&args).await;
        }
        let id = remove_string_argument(&mut args, "project_id")
            .ok_or_else(|| invalid("A registered project_id is required"))?;
        config::validate_id(&id).map_err(|_| invalid("invalid project_id"))?;
        match name {
            "register_project" => self.register_project_reply(id, args).await,
            name if MANAGEMENT.contains(&name) => self.stop_project_reply(name, &id, &args).await,
            name => {
                let request = CallToolRequestParams::new(name.to_owned()).with_arguments(args);
                self.manager.call(id, request).await.map_err(public_error)
            }
        }
    }

    async fn is_admitted(&self, name: &str) -> Result<bool> {
        // Direct calls cannot bypass the same filtered catalog exposed to clients.
        if MANAGEMENT.contains(&name) {
            return Ok(true);
        }
        if BLOCKED.contains(&name) {
            return Ok(false);
        }
        self.manager
            .catalog()
            .await
            .and_then(scoped_catalog)
            .map(|tools| tools.iter().any(|tool| tool.name == name))
    }

    async fn call_admitted(
        &self,
        name: &str,
        request: CallToolRequestParams,
        admitted: Result<bool>,
    ) -> Result<CallToolResult, HandError> {
        match admitted {
            Ok(true) if request.input_responses.is_none() && request.request_state.is_none() => {
                self.dispatch(name, request.arguments.unwrap_or_default())
                    .await
            }
            Ok(_) => Err(invalid("unknown tool or unsupported interactive arguments")),
            Err(_) => Err(HandError::Transport),
        }
    }

    fn finish_reply(
        &self,
        name: &str,
        safe: &str,
        started: Instant,
        result: Result<CallToolResult, HandError>,
    ) -> CallToolResponse {
        let outcome = tool_outcome(name, &result);
        let failure = failure_detail(safe, name, &result);
        // Preserve the upstream MCP error while keeping telemetry typed and safe.
        self.telemetry.record_outcome_with_safe_details_typed(
            ToolOutcome::new("serena", safe, started, outcome.as_ref().map(|_| ())),
            failure,
        );
        let mut reply = result.unwrap_or_else(|error| tool_error(error.to_string()));
        strip_private_metadata(&mut reply);
        // The shared server strips this discriminator for older HTTP peers as needed.
        reply.result_type = Some(ResultType::COMPLETE);
        CallToolResponse::Complete(reply)
    }

    async fn execute(&self, request: CallToolRequestParams) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let name = request.name.clone();
        let admitted = self.is_admitted(name.as_ref()).await;
        let safe = match &admitted {
            Ok(true) => name.as_ref(),
            Ok(false) => "unknown_tool",
            Err(_) => "catalog",
        };
        let result = self.call_admitted(name.as_ref(), request, admitted).await;
        Ok(self.finish_reply(name.as_ref(), safe, started, result))
    }
}
async fn help_tools(hand: &Hand, empty: bool) -> Result<Vec<rmcp::model::Tool>, ErrorData> {
    let tools = if empty {
        Vec::new()
    } else {
        hand.manager
            .catalog()
            .await
            .and_then(scoped_catalog)
            .map_err(|_| ErrorData::internal_error("Serena catalog unavailable", None))?
    };
    Ok(tools)
}

async fn get_help(
    hand: &Hand,
    args: serde_json::Map<String, serde_json::Value>,
    context: &RequestContext<RoleServer>,
) -> Result<serde_json::Value, ErrorData> {
    let tools = help_tools(hand, args.is_empty()).await?;
    unified_help::resolve_with_user(
        unified_help::Guide {
            uri: "skill://serena/SKILL.md",
            markdown: include_str!("../README.md"),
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

impl ServerHandler for Hand {
    async fn list_resources(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://serena/SKILL.md",
            markdown: include_str!("../README.md"),
        };
        Ok(rmcp::model::ListResourcesResult::with_all_items(vec![
            guide.resource(),
        ]))
    }
    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://serena/SKILL.md",
            markdown: include_str!("../README.md"),
        };
        Ok(rmcp::model::ReadResourceResult::new(vec![guide.read(&request.uri)?]).into())
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().build())
            .with_server_info(Implementation::new("serena", env!("CARGO_PKG_VERSION")))
            .with_instructions("Call get_help without arguments for the bundled Hand guide; use get_help with a published tool name for its schema. Developer guidance is read-only. User guidance is available only to verified callers when supported.")
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let tools = self
            .manager
            .catalog()
            .await
            .and_then(scoped_catalog)
            .map_err(|_| ErrorData::internal_error("Serena catalog unavailable", None))?;
        Ok(ListToolsResult::with_all_items(
            tools
                .into_iter()
                .chain(std::iter::once(unified_help::tool()))
                .collect(),
        ))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name.as_ref() == unified_help::TOOL {
            let response = get_help(self, request.arguments.unwrap_or_default(), &context).await?;
            return Ok(CallToolResponse::Complete(CallToolResult::structured(
                response,
            )));
        }

        let tool = request.name.to_string();
        let arguments = request.arguments.clone().unwrap_or_default();
        let hand = self.clone();
        let mut response = tokio::spawn(async move { hand.execute(request).await })
            .await
            .map_err(|_| ErrorData::internal_error("Serena operation failed", None))??;
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut response);
        Ok(response)
    }
}
fn telemetry_config(environment: &str) -> Result<TelemetryConfig> {
    Ok(TelemetryConfig {
        endpoint: config::read("OTEL_ENDPOINT", ""),
        bearer_token: config::read("OTEL_BEARER_TOKEN", ""),
        environment: environment.to_owned(),
        service_name: config::read("OTEL_SERVICE_NAME", "briareus-serena"),
        scope: "serena".into(),
        namespace: config::read("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(config::number(
            "OTEL_METRIC_EXPORT_INTERVAL_MS",
            30000,
            1,
            u64::MAX,
        )?),
    })
}

async fn start_telemetry(environment: &str) -> Result<Telemetry> {
    let settings = telemetry_config(environment)?;
    Ok(tokio::task::spawn_blocking(move || Telemetry::start(settings)).await??)
}

fn discovery_registry(
    environment: &str,
    identity: &ServiceIdentity,
) -> Result<Option<DiscoveryRegistry>> {
    Ok(DiscoveryRegistry::new(
        DiscoveryConfig {
            enabled: config::flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
            valkey_url: config::read("VALKEY_URL", "redis://valkey:6379/0"),
            username: config::read("VALKEY_USERNAME", "default"),
            password: config::read("VALKEY_PASSWORD", ""),
            namespace: config::read("VALKEY_NAMESPACE", "briareus:v1"),
            environment: environment.to_owned(),
        },
        identity,
        &uuid::Uuid::new_v4().simple().to_string(),
    )?)
}

fn private_mcp_settings() -> PrivateMcpSettings {
    PrivateMcpSettings::from_csv(
        std::env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        std::env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    )
}

fn listen_address() -> Result<SocketAddr> {
    Ok(format!(
        "{}:{}",
        config::read("BIND_HOST", "127.0.0.1"),
        config::number("PORT", 8000, 1, 65535)?
    )
    .parse()?)
}

fn build_router(
    manager: Arc<Manager>,
    telemetry: Telemetry,
    identity: ServiceIdentity,
    environment: String,
    user_guidance: Option<(GuidanceRepository, Authority)>,
) -> axum::Router {
    private_mcp_router(
        Hand {
            manager,
            telemetry,
            user_guidance,
        },
        identity,
        environment,
        private_mcp_settings(),
    )
}

struct DiscoveryRuntime {
    stop: watch::Sender<bool>,
    registration: Option<tokio::task::JoinHandle<()>>,
}

async fn announce_discovery(discovery: Option<DiscoveryRegistry>) -> Result<DiscoveryRuntime> {
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    Ok(DiscoveryRuntime { stop, registration })
}

async fn stop_discovery(runtime: DiscoveryRuntime) {
    let _ = runtime.stop.send(true);
    if let Some(registration) = runtime.registration {
        let _ = registration.await;
    }
}

fn start_project_reaper(manager: Arc<Manager>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(manager.settings.sweep).await;
            manager.reap().await;
        }
    })
}

async fn stop_project_reaper(reaper: tokio::task::JoinHandle<()>) {
    reaper.abort();
    let _ = reaper.await;
}

async fn stop_telemetry(telemetry: Telemetry) {
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
}

async fn serve_until_shutdown(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    manager: Arc<Manager>,
) -> Result<()> {
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            manager.begin_shutdown();
        })
        .await?;
    Ok(())
}

fn serena_catalog_provider(manager: Arc<Manager>) -> briareus_guidance::admin::CatalogProvider {
    let manager = manager.clone();
    Arc::new(move || {
        let manager = manager.clone();
        Box::pin(async move {
            let tools = manager
                .catalog()
                .await
                .and_then(scoped_catalog)
                .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?;
            Ok(tools
                .iter()
                .map(|tool| briareus_guidance::help::choice(tool))
                .collect())
        })
    })
}

async fn serena_guidance(
    manager: &Arc<Manager>,
    token: &str,
) -> Result<Option<briareus_guidance::admin::GuidanceAdmin>> {
    let mut guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        "serena",
        &token,
        "Call get_help for Serena guidance.",
        include_str!("../README.md"),
        Vec::new(),
    )
    .await?;
    if let Some(admin) = &mut guidance {
        admin.catalog = Some(serena_catalog_provider(manager.clone()));
    }
    Ok(guidance)
}

fn compose_serena_app(
    manager: Arc<Manager>,
    telemetry: Telemetry,
    identity: ServiceIdentity,
    environment: String,
    guidance: (
        Option<(GuidanceRepository, Authority)>,
        Option<briareus_guidance::admin::GuidanceAdmin>,
    ),
) -> axum::Router {
    let (user_guidance, guidance) = guidance;
    let app = build_router(
        manager.clone(),
        telemetry.clone(),
        identity,
        environment,
        user_guidance,
    );
    let app = if let Some(admin) = guidance {
        app.merge(admin.router("/internal/serena/v1/guidance"))
    } else {
        app
    };
    app
}

async fn serena_app(
    manager: Arc<Manager>,
    telemetry: Telemetry,
    identity: ServiceIdentity,
    environment: String,
) -> Result<axum::Router> {
    let token = config::read("BRIAREUS_SERVICE_TOKEN", "");
    let guidance = serena_guidance(&manager, &token).await?;
    let user_guidance = guidance.as_ref().and_then(|admin| {
        Authority::new(&token, &environment, "serena")
            .map(|authority| (admin.repository.clone(), authority))
    });
    Ok(compose_serena_app(
        manager,
        telemetry,
        identity,
        environment,
        (user_guidance, guidance),
    ))
}

pub async fn run() -> Result<()> {
    let manager = Arc::new(Manager::new(Settings::from_env()?)?);
    let environment = config::read("DEPLOYMENT_ENVIRONMENT", "");
    let telemetry = start_telemetry(&environment).await?;
    let identity = ServiceIdentity::new("serena", "Serena", "server")?;
    let discovery = discovery_registry(&environment, &identity)?;
    let app = serena_app(manager.clone(), telemetry.clone(), identity, environment).await?;
    let listener = tokio::net::TcpListener::bind(listen_address()?).await?;
    let discovery = announce_discovery(discovery).await?;
    let reaper = start_project_reaper(manager.clone());
    serve_until_shutdown(listener, app, manager.clone()).await?;
    stop_project_reaper(reaper).await;
    manager.close().await;
    stop_discovery(discovery).await;
    stop_telemetry(telemetry).await;
    Ok(())
}
async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    fn tool(name: &str, properties: Value) -> Tool {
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
        assert!(
            scoped_catalog(vec![tool("marker", json!({})), tool("marker", json!({}))]).is_err()
        );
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
}
