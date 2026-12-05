//! MCP transport adapter; the upstream tool catalog and payload remain opaque.
use crate::{
    config::{self, Project, Rejected, Settings},
    projects::Manager,
};
use anyhow::{Context, Result, ensure};
use briareus_hand_core::{
    AuditReporter, AuditReporterConfig, DiscoveryConfig, DiscoveryRegistry, HandError,
    ServiceIdentity, Telemetry, TelemetryConfig,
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

fn tool_outcome(name: &str, result: &Result<CallToolResult, HandError>) -> Result<(), HandError> {
    match result {
        Ok(reply) if expected_edit_rejection(name, reply) => {
            Err(HandError::Invalid("replacement precondition failed".into()))
        }
        Ok(reply) if reply.is_error == Some(true) => Err(HandError::Transport),
        Ok(_) => Ok(()),
        Err(HandError::Invalid(_)) => Err(HandError::Invalid("caller rejected".into())),
        Err(_) => Err(HandError::Transport),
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
    audit: AuditReporter,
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
        let safe = if matches!(admitted, Ok(true)) {
            name
        } else {
            "unknown_tool"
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
        // Expected caller rejections remain MCP errors and increment the
        // rejection counter, without emitting an infrastructure-error span.
        self.telemetry.record_outcome_with_rejection_warning(
            "serena",
            safe,
            started,
            outcome.as_ref().map(|_| ()),
            false,
        );
        self.audit
            .record_outcome("serena", safe, "", started, &outcome);
        let mut reply = result.unwrap_or_else(|error| tool_error(error.to_string()));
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
pub async fn run() -> Result<()> {
    let manager = Arc::new(Manager::new(Settings::from_env()?)?);
    let environment = config::read("DEPLOYMENT_ENVIRONMENT", "");
    let panel = config::read("CONTROL_PANEL_URL", "http://control-panel-api:8000");
    let token = config::read("BRIAREUS_SERVICE_TOKEN", "");
    let audit = AuditReporter::start(
        &panel,
        &token,
        AuditReporterConfig {
            enabled: config::flag("RUST_MCP_AUDIT_ENABLED", false)?,
            queue_capacity: config::number("RUST_MCP_AUDIT_QUEUE_ENTRIES", 64, 1, 256)? as usize,
        },
    )?;
    let tc = TelemetryConfig {
        endpoint: config::read("OTEL_ENDPOINT", ""),
        bearer_token: config::read("OTEL_BEARER_TOKEN", ""),
        environment: environment.clone(),
        service_name: config::read("OTEL_SERVICE_NAME", "briareus-serena"),
        scope: "serena".into(),
        namespace: config::read("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(config::number(
            "OTEL_METRIC_EXPORT_INTERVAL_MS",
            30000,
            1,
            u64::MAX,
        )?),
    };
    let telemetry = tokio::task::spawn_blocking(move || Telemetry::start(tc)).await??;
    let identity = ServiceIdentity::new("serena", "Serena", "server")?;
    let discovery = DiscoveryRegistry::new(
        DiscoveryConfig {
            enabled: config::flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
            valkey_url: config::read("VALKEY_URL", "redis://valkey:6379/0"),
            username: config::read("VALKEY_USERNAME", "default"),
            password: config::read("VALKEY_PASSWORD", ""),
            namespace: config::read("VALKEY_NAMESPACE", "briareus:v1"),
            environment: environment.clone(),
        },
        &identity,
        &uuid::Uuid::new_v4().simple().to_string(),
    )?;
    let settings = PrivateMcpSettings::from_csv(
        std::env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        std::env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    let app = private_mcp_router(
        Hand {
            manager: manager.clone(),
            telemetry: telemetry.clone(),
            audit: audit.clone(),
        },
        identity,
        environment,
        settings,
    );
    let listen: SocketAddr = format!(
        "{}:{}",
        config::read("BIND_HOST", "127.0.0.1"),
        config::number("PORT", 8000, 1, 65535)?
    )
    .parse()?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    let reaper = tokio::spawn({
        let manager = manager.clone();
        async move {
            loop {
                tokio::time::sleep(manager.settings.sweep).await;
                manager.reap().await;
            }
        }
    });
    let shutdown_manager = manager.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            shutdown_manager.begin_shutdown();
        })
        .await?;
    reaper.abort();
    let _ = reaper.await;
    manager.close().await;
    let _ = stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    if !audit.flush(Duration::from_secs(3)).await {
        eprintln!("Serena audit flush incomplete");
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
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
            assert!(matches!(tool_outcome("other", &Ok(reply)), Err(HandError::Transport)));
            let success = CallToolResult::success(vec![ContentBlock::text(message)]);
            assert!(tool_outcome(name, &Ok(success)).is_ok());
        }
    }

    #[test]
    fn unexpected_failures_are_not_hidden_as_edit_rejections() {
        for name in ["replace_content", "replace_in_files", "find_symbol"] {
            for message in [
                "backend process crashed",
                "Error executing tool replace_content: ValueError: I/O failed",
                "Error executing tool replace_in_files: ValueError: expected_count=3, but writing failed",
                "Error executing tool replace_content: ValueError: Error: No matches of search expression found. Backend disconnected.",
            ] {
                assert!(
                    matches!(
                        tool_outcome(name, &Ok(tool_error(message))),
                        Err(HandError::Transport)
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
    }
}
