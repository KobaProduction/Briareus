use super::*;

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

pub(super) fn scoped_catalog(upstream: Vec<Tool>) -> Result<Vec<Tool>> {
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
#[derive(Clone)]
pub(super) struct Hand {
    pub(super) manager: Arc<Manager>,
    pub(super) telemetry: Telemetry,
    pub(super) user_guidance: Option<(GuidanceRepository, Authority)>,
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

impl ServerHandler for Hand {
    async fn list_resources(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://serena/SKILL.md",
            markdown: include_str!("../SKILL.md"),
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
            markdown: include_str!("../SKILL.md"),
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
