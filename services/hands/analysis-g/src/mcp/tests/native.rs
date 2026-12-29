use super::*;

#[derive(Clone)]
pub(super) struct Native {
    pub(super) calls: Arc<AtomicUsize>,
    pub(super) in_flight: Arc<AtomicUsize>,
    pub(super) max_in_flight: Arc<AtomicUsize>,
    pub(super) catalog_generation: Arc<AtomicUsize>,
}

impl Native {
    pub(super) fn new() -> Self {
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
            return CallToolResponse::Complete(CallToolResult::error(vec![ContentBlock::text(
                "native selector error",
            )]));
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
            return CallToolResponse::Complete(CallToolResult::error(vec![ContentBlock::text(
                "missing selector",
            )]));
        }
        CallToolResponse::Complete(CallToolResult::structured(json!({
            "functions":[{"function_name":"native_f", "address":"0x1000"}]
        })))
    }

    fn xref_reply(args: &serde_json::Map<String, Value>) -> CallToolResponse {
        if args.get("address").and_then(Value::as_str).is_none() {
            return CallToolResponse::Complete(CallToolResult::error(vec![ContentBlock::text(
                "missing address",
            )]));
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

    async fn concurrent_listing(&self, args: &serde_json::Map<String, Value>) -> CallToolResponse {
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
