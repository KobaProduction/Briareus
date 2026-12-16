//! MCP transport adapter; the upstream tool catalog and payload remain opaque.
use crate::{
    config::{self, Project, Rejected, Settings},
    projects::{INTERNAL_CATEGORY_KEY, INTERNAL_OUTCOME_KEY, INTERNAL_STAGE_KEY, Manager},
};
use anyhow::{Context, Result, ensure};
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
    sync::Arc,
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
fn local_catalog() -> Vec<Tool> {
    let schema = |properties: Value, required: &[&str]| {
        let mut schema =
            json!({"type":"object","properties":properties,"additionalProperties":false});
        if !required.is_empty() {
            schema["required"] = json!(required);
        }
        schema
    };
    let id = || json!({"type":"string"});
    [
        ("register_project","Register Project","Register an existing Server workspace folder; each project gets its own Serena process.",schema(json!({"project_id":id(),"folder":{"type":"string"}}),&["project_id","folder"]),Some(status_schema())),
        ("list_projects","List Projects","List registered Server projects, active operations and idle process state.",schema(json!({}),&[]),Some(json!({"type":"object","properties":{"result":{"type":"array","items":status_schema()}},"required":["result"],"x-fastmcp-wrap-result":true}))),
        ("stop_project","Stop Project","Stop one idle project process; source files and registration remain intact.",schema(json!({"project_id":id()}),&["project_id"]),None),
        ("unregister_project","Unregister Project","Stop and unregister one project without deleting its Server files.",schema(json!({"project_id":id()}),&["project_id"]),None),
    ].into_iter().map(|(name,title,description,input_schema,output_schema)| {
        let mut tool = json!({"name":name,"title":title,"description":description,"inputSchema":input_schema});
        if let Some(output_schema) = output_schema {
            tool["outputSchema"] = output_schema;
        }
        serde_json::from_value(tool).expect("local schema")
    }).collect()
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
fn expected_edit_rejection(name: &str, reply: &CallToolResult) -> bool {
    use std::sync::LazyLock;
    static AMBIGUOUS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^Expression matches [0-9]+ occurrences\. Please revise the expression to be more specific or enable allow_multiple_occurrences if this is expected\.$").expect("fixed rejection pattern")
    });
    static COUNT_MISMATCH: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"^expected_count=[0-9]+, but the pattern matches [0-9]+ occurrence\(s\) - NO changes were applied\. Review the prospective changes below; re-issue with the corrected expectation, a refined pattern, or occurrence_ids selecting the intended subset\.$").expect("fixed rejection pattern")
    });
    if reply.is_error != Some(true) {
        return false;
    }
    let prefix = match name {
        "replace_content" => "Error executing tool replace_content: ValueError: ",
        "replace_in_files" => "Error executing tool replace_in_files: ValueError: ",
        _ => return false,
    };
    reply.content.iter().any(|block| {
        let Some(text) = block.as_text().map(|text| text.text.as_str()) else {
            return false;
        };
        match name {
            "replace_content" => text
                .strip_prefix(prefix)
                .map(|reason| reason.strip_prefix("Error: ").unwrap_or(reason))
                .or_else(|| text.strip_prefix("Error calling tool 'replace_content': Error: "))
                .is_some_and(|reason| {
                    reason == "No matches of search expression found." || AMBIGUOUS.is_match(reason)
                }),
            // The upstream attaches a multiline preview after this exact header.
            "replace_in_files" => text
                .strip_prefix(prefix)
                .and_then(|reason| reason.lines().next())
                .is_some_and(|header| COUNT_MISMATCH.is_match(header)),
            _ => false,
        }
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

fn expected_symbol_rejection(name: &str, text: &str) -> bool {
    if !matches!(
        name,
        "insert_before_symbol"
            | "insert_after_symbol"
            | "replace_symbol_body"
            | "delete_symbol"
            | "rename_symbol"
    ) {
        return false;
    }
    let Some(body) = upstream_error_body(name, text) else {
        return false;
    };
    let Some(reason) = body.strip_prefix("ValueError: ") else {
        return false;
    };
    reason.starts_with("No symbol with name ")
        || reason.starts_with("Found multiple symbols with name ")
        || reason.starts_with("Cannot edit external file:")
        || (name == "rename_symbol"
            && (reason.contains("does not have a valid position in file for renaming")
                || reason.starts_with("Language server returned no rename edits for symbol ")
                || reason.starts_with("Renaming resulted in no changes being applied")))
}

fn expected_memory_rejection(name: &str, text: &str) -> bool {
    let Some(body) = upstream_error_body(name, text) else {
        return false;
    };
    match name {
        "read_file" => body.starts_with("FileNotFoundError:"),
        "read_memory" => {
            body.starts_with("FileNotFoundError: Memory named ")
                || body
                    .starts_with("ValueError: Memory name resolves outside the memories directory")
                || body.starts_with("ValueError: Memory name cannot contain")
                || body.starts_with("ValueError: Memory name cannot be absolute")
                || body.starts_with("ValueError: Memory name matches an ignored memory pattern")
        }
        "write_memory" => {
            (body.starts_with("ValueError: Content for ")
                && body.contains("is too long. Max length is "))
                || body.starts_with("PermissionError: Attempted to write to read_only memory:")
                || body
                    .starts_with("ValueError: Memory name resolves outside the memories directory")
                || body.starts_with("ValueError: Memory name cannot contain")
                || body.starts_with("ValueError: Memory name cannot be absolute")
                || body.starts_with("ValueError: Memory name matches an ignored memory pattern")
        }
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

fn tool_outcome(name: &str, result: &Result<CallToolResult, HandError>) -> Result<(), HandError> {
    match result {
        Ok(reply) if expected_edit_rejection(name, reply) => {
            Err(HandError::Invalid("replacement precondition failed".into()))
        }
        Ok(reply) if reply.is_error == Some(true) => {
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

fn failure_detail(
    safe_tool: &str,
    name: &str,
    result: &Result<CallToolResult, HandError>,
) -> Option<(&'static str, &'static str)> {
    match result {
        Ok(reply) if reply.is_error == Some(true) => {
            if private_meta_value(reply, INTERNAL_OUTCOME_KEY).is_some() {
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
                return Some((stage, category));
            }
            if expected_edit_rejection(name, reply) || expected_upstream_rejection(name, reply) {
                Some(("request", "caller_precondition"))
            } else {
                Some(("upstream", upstream_tool_category(name)))
            }
        }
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
#[derive(Clone)]
struct Hand {
    manager: Arc<Manager>,
    telemetry: Telemetry,
}
impl Hand {
    async fn dispatch(
        &self,
        name: &str,
        mut args: JsonObject,
    ) -> Result<CallToolResult, HandError> {
        let invalid = |message: &str| HandError::Invalid(message.to_owned());
        if name == "list_projects" {
            if !args.is_empty() {
                return Err(invalid("unexpected arguments"));
            }
            let entries = json!(self.manager.list().await);
            // Preserve the established list result: array in the text content,
            // object wrapper in structuredContent for MCP outputSchema clients.
            let mut reply = CallToolResult::success(vec![ContentBlock::text(entries.to_string())]);
            reply.structured_content = Some(json!({"result":entries}));
            return Ok(reply);
        }
        let id = args
            .remove("project_id")
            .and_then(|v| v.as_str().map(str::to_owned))
            .ok_or_else(|| invalid("A registered project_id is required"))?;
        config::validate_id(&id).map_err(|_| invalid("invalid project_id"))?;
        if MANAGEMENT.contains(&name) {
            if name == "register_project" {
                let folder = args
                    .remove("folder")
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .ok_or_else(|| invalid("folder is required"))?;
                if !args.is_empty() {
                    return Err(invalid("unexpected arguments"));
                }
                let status = self
                    .manager
                    .register(Project {
                        project_id: id,
                        folder: folder.into(),
                    })
                    .await
                    .map_err(public_error)?;
                return Ok(local_reply(json!(status)));
            }
            if !args.is_empty() {
                return Err(invalid("unexpected arguments"));
            }
            self.manager
                .stop(&id, name == "unregister_project")
                .await
                .map_err(public_error)?;
            return Ok(CallToolResult::success(vec![]));
        }
        let request = CallToolRequestParams::new(name.to_owned()).with_arguments(args);
        self.manager.call(id, request).await.map_err(public_error)
    }
}
impl Hand {
    async fn execute(&self, request: CallToolRequestParams) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let name = request.name.as_ref();
        // Direct calls cannot bypass the same filtered catalog exposed to clients.
        let admitted = if MANAGEMENT.contains(&name) {
            Ok(true)
        } else if BLOCKED.contains(&name) {
            Ok(false)
        } else {
            self.manager
                .catalog()
                .await
                .and_then(scoped_catalog)
                .map(|tools| tools.iter().any(|tool| tool.name == name))
        };
        let safe = match &admitted {
            Ok(true) => name,
            Ok(false) => "unknown_tool",
            Err(_) => "catalog",
        };
        let result = match admitted {
            Ok(true) if request.input_responses.is_none() && request.request_state.is_none() => {
                self.dispatch(name, request.arguments.unwrap_or_default())
                    .await
            }
            Ok(_) => Err(HandError::Invalid(
                "unknown tool or unsupported interactive arguments".into(),
            )),
            Err(_) => Err(HandError::Transport),
        };
        let outcome = tool_outcome(name, &result);
        let failure = failure_detail(safe, name, &result);
        // Preserve the upstream MCP error for the caller while separating
        // protocol rejection, tool execution, and transport failures in telemetry.
        self.telemetry.record_outcome_with_safe_details_typed(
            ToolOutcome::new("serena", safe, started, outcome.as_ref().map(|_| ())),
            failure,
        );
        let mut reply = result.unwrap_or_else(|error| tool_error(error.to_string()));
        strip_private_metadata(&mut reply);
        // Upstream may negotiate a pre-SEP-2322 protocol. The shared server
        // strips this discriminator for older HTTP peers as needed.
        reply.result_type = Some(ResultType::COMPLETE);
        Ok(CallToolResponse::Complete(reply))
    }
}
impl ServerHandler for Hand {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("serena", env!("CARGO_PKG_VERSION")))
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
        Ok(ListToolsResult::with_all_items(tools))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let hand = self.clone();
        tokio::spawn(async move { hand.execute(request).await })
            .await
            .map_err(|_| ErrorData::internal_error("Serena operation failed", None))?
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
) -> axum::Router {
    private_mcp_router(
        Hand { manager, telemetry },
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

pub async fn run() -> Result<()> {
    let manager = Arc::new(Manager::new(Settings::from_env()?)?);
    let environment = config::read("DEPLOYMENT_ENVIRONMENT", "");
    let telemetry = start_telemetry(&environment).await?;
    let identity = ServiceIdentity::new("serena", "Serena", "server")?;
    let discovery = discovery_registry(&environment, &identity)?;
    let app = build_router(manager.clone(), telemetry.clone(), identity, environment);
    let listener = tokio::net::TcpListener::bind(listen_address()?).await?;
    let discovery = announce_discovery(discovery).await?;
    let reaper = start_project_reaper(manager.clone());
    let shutdown_manager = manager.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            shutdown_manager.begin_shutdown();
        })
        .await?;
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
    fn filtered_catalog_and_routing_conflict() {
        let tools = scoped_catalog(vec![
            tool("marker", json!({})),
            tool("activate_project", json!({})),
            tool("execute_shell_command", json!({})),
        ])
        .unwrap();
        assert_eq!(tools.len(), 5);
        let marker = tools.iter().find(|t| t.name == "marker").unwrap();
        assert_eq!(marker.input_schema["required"], json!(["project_id"]));
        assert!(
            scoped_catalog(vec![tool(
                "marker",
                json!({"project_id":{"type":"string"}})
            )])
            .is_err()
        );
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

    #[test]
    fn unexpected_failures_are_not_hidden_as_edit_rejections() {
        for name in [
            "replace_content",
            "replace_in_files",
            "find_symbol",
            "get_diagnostics_for_file",
        ] {
            for message in [
                "backend process crashed",
                "Error executing tool replace_content: ValueError: I/O failed",
                "Error executing tool replace_in_files: ValueError: expected_count=3, but writing failed",
                "Error executing tool replace_content: ValueError: Error: No matches of search expression found. Backend disconnected.",
                "Error executing tool get_diagnostics_for_file: TimeoutError: language server request timed out",
            ] {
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
            assert!(matches!(
                tool_outcome(name, &Err(HandError::Invalid("bad argument".into()))),
                Err(HandError::Invalid(_))
            ));
        }

        let lsp = Ok(tool_error(
            "Error executing tool get_diagnostics_for_file: TimeoutError: language server request timed out",
        ));
        assert_eq!(
            failure_detail("get_diagnostics_for_file", "get_diagnostics_for_file", &lsp),
            Some(("upstream", "language_server_tool_error"))
        );
    }

    #[test]
    fn known_upstream_preconditions_are_caller_rejections() {
        for (name, message) in [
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
        ] {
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

    #[test]
    fn internal_protocol_outcomes_are_classified_and_removed_from_replies() {
        let mut reply = tool_error("upstream request rejected");
        let mut meta = MetaObject::new();
        meta.0
            .insert(INTERNAL_OUTCOME_KEY.into(), json!("caller_rejected"));
        meta.0.insert(INTERNAL_STAGE_KEY.into(), json!("protocol"));
        meta.0
            .insert(INTERNAL_CATEGORY_KEY.into(), json!("caller_rejected"));
        reply.meta = Some(meta);

        assert!(matches!(
            tool_outcome("find_symbol", &Ok(reply.clone())),
            Err(HandError::Invalid(_))
        ));
        assert_eq!(
            failure_detail("find_symbol", "find_symbol", &Ok(reply.clone())),
            Some(("protocol", "caller_rejected"))
        );
        strip_private_metadata(&mut reply);
        assert!(reply.meta.is_none());

        let mut runtime = tool_error("upstream runtime failure");
        let mut meta = MetaObject::new();
        meta.0
            .insert(INTERNAL_OUTCOME_KEY.into(), json!("runtime_error"));
        meta.0.insert(INTERNAL_STAGE_KEY.into(), json!("protocol"));
        meta.0
            .insert(INTERNAL_CATEGORY_KEY.into(), json!("protocol_error"));
        meta.0.insert("provider.key".into(), json!("preserved"));
        runtime.meta = Some(meta);
        assert!(matches!(
            tool_outcome("find_symbol", &Ok(runtime.clone())),
            Err(HandError::Runtime(_))
        ));
        assert_eq!(
            failure_detail("find_symbol", "find_symbol", &Ok(runtime.clone())),
            Some(("protocol", "protocol_error"))
        );
        strip_private_metadata(&mut runtime);
        assert_eq!(
            runtime
                .meta
                .as_ref()
                .and_then(|meta| meta.0.get("provider.key"))
                .and_then(Value::as_str),
            Some("preserved")
        );
        assert!(
            !runtime
                .meta
                .as_ref()
                .is_some_and(|meta| meta.0.contains_key(INTERNAL_OUTCOME_KEY))
        );
    }
}
