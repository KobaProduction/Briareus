//! Analyzer-G decorates the public MCP contract of the independent Ghidra Hand.
use std::time::Instant;

use briareus_hand_core::{AuditReporter, HandError, Telemetry};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::Value;

use crate::{backend::Backend, catalog::adapt_result};

#[derive(Clone)]
pub struct Analyzer {
    pub backend: Backend,
    pub audit: AuditReporter,
    pub telemetry: Telemetry,
}

impl Analyzer {
    async fn invoke(&self, request: CallToolRequestParams) -> Result<CallToolResult, ErrorData> {
        // Discovery is an explicit read-only refresh boundary. Analyzer-G
        // can start before a newer Ghidra Hand during a rolling deployment;
        // a client holding an existing tools/list snapshot must still be
        // able to discover additions and removals without restarting either
        // owner. Never replay a native operation to refresh the catalog.
        if matches!(
            request.name.as_ref(),
            "search_tools" | "check_tools" | "list_tool_groups" | "load_tool_group"
        ) {
            self.backend.refresh_catalog().await?;
        }
        let connection = self.backend.connection().await?;
        let catalog = connection.catalog().await;
        let entry = catalog
            .get(request.name.as_ref())
            .ok_or_else(|| ErrorData::invalid_params("Unknown public tool", None))?;
        let args = request.arguments.unwrap_or_default();
        let native_args = entry.translate(args.clone())?;
        if let Some(result) = catalog.local(entry.tool.name.as_ref(), &args) {
            return Ok(CallToolResult::structured(result?));
        }
        let mut result = self
            .backend
            .call(
                &connection,
                CallToolRequestParams::new(entry.native_name.clone()).with_arguments(native_args),
            )
            .await?;
        if result.is_error == Some(true) || entry.group.is_none() {
            return Ok(result);
        }
        // Structured payload is the native contract. Textual JSON is used by
        // Ghidra for arrays; do not rewrite opaque C/script output.
        if let Some(value) = result.structured_content.take() {
            let mapped = adapt_result(value)?;
            return Ok(CallToolResult::structured(mapped));
        }
        for content in &mut result.content {
            if let Some(text) = content.as_text()
                && let Ok(value @ (Value::Object(_) | Value::Array(_))) =
                    serde_json::from_str::<Value>(&text.text)
            {
                *content = ContentBlock::text(adapt_result(value)?.to_string());
            }
        }
        Ok(result)
    }
}

/// Only the private backend's typed outcome can classify an opaque failure.
/// An absent owner marker never suppresses this Hand's diagnostic.
fn forwarded_error(result: &CallToolResult) -> (bool, bool) {
    if result.is_error != Some(true) {
        return (false, false);
    }
    let kind = result
        .meta
        .as_ref()
        .and_then(|meta| meta.0.get("briareus.outcome"))
        .and_then(serde_json::Value::as_str);
    let owner = result
        .meta
        .as_ref()
        .and_then(|meta| meta.0.get("briareus.diagnostic_owner"))
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    (
        kind == Some("caller_rejected"),
        owner && matches!(kind, Some("caller_rejected" | "runtime_error")),
    )
}

impl ServerHandler for Analyzer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("analysis-g", env!("CARGO_PKG_VERSION")))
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
        let started = Instant::now();
        let name = request.name.to_string();
        let known = self
            .backend
            .catalog()
            .await
            .is_ok_and(|c| c.get(&name).is_some());
        let metric = if known { name.as_str() } else { "unknown_tool" };
        let (mut result, outcome) = match self.invoke(request).await {
            Ok(result) if result.is_error == Some(true) => {
                let (rejected, _) = forwarded_error(&result);
                let error = if rejected {
                    HandError::Invalid("Ghidra rejected request".into())
                } else {
                    HandError::Runtime("Ghidra operation failed")
                };
                (result, Err(error))
            }
            Ok(result) => (result, Ok(())),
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
        };
        let (_, backend_reported) = forwarded_error(&result);
        if let Some(meta) = &mut result.meta {
            meta.0.remove("briareus.outcome");
            meta.0.remove("briareus.diagnostic_owner");
            if meta.0.is_empty() {
                result.meta = None;
            }
        }
        self.audit
            .record_outcome("analysis-g", metric, "", started, &outcome);
        self.telemetry.record_outcome_with_diagnostics(
            "analysis-g",
            metric,
            started,
            outcome.as_ref().map(|_| ()),
            !backend_reported,
            !backend_reported,
        );
        Ok(CallToolResponse::Complete(result))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::tests::native_tool;
    use briareus_hand_core::{AuditReporterConfig, TelemetryConfig};
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use rmcp::{
        ServiceExt,
        model::Tool,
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

    #[test]
    fn forwarded_outcome_is_typed_and_diagnostic_ownership_is_explicit() {
        for (kind, owner, expected) in [
            ("caller_rejected", true, (true, true)),
            ("caller_rejected", false, (true, false)),
            ("runtime_error", true, (false, true)),
            ("runtime_error", false, (false, false)),
            ("unknown", true, (false, false)),
        ] {
            let mut result = CallToolResult::error(vec![ContentBlock::text("opaque error")]);
            let mut meta = rmcp::model::MetaObject::default();
            meta.0.insert("briareus.outcome".into(), json!(kind));
            meta.0
                .insert("briareus.diagnostic_owner".into(), json!(owner));
            result.meta = Some(meta);
            assert_eq!(forwarded_error(&result), expected);
        }
        assert_eq!(
            forwarded_error(&CallToolResult::error(vec![ContentBlock::text(
                "caller rejected"
            )])),
            (false, false)
        );
    }

    #[derive(Clone)]
    struct Native {
        calls: Arc<AtomicUsize>,
        in_flight: Arc<AtomicUsize>,
        max_in_flight: Arc<AtomicUsize>,
        catalog_generation: Arc<AtomicUsize>,
    }
    impl ServerHandler for Native {
        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            let list = native_tool(
                "list_functions",
                "function",
                json!({"project_id":{"type":"string"},"program":{"type":"string"}}),
                json!(["project_id", "program"]),
            );
            let job=Tool::new("job_status","Durable job state",json!({"type":"object","properties":{"job_id":{"type":"string"}},"required":["job_id"]}).as_object().unwrap().clone());
            let mut tools = vec![list, job];
            for (name, properties, required) in [
                (
                    "search_tools",
                    json!({"query":{"type":"string"},"limit":{"type":"integer"}}),
                    json!(["query"]),
                ),
                (
                    "check_tools",
                    json!({"tools":{"type":"string"}}),
                    json!(["tools"]),
                ),
                ("list_tool_groups", json!({}), json!([])),
                (
                    "load_tool_group",
                    json!({"group":{"type":"string"}}),
                    json!(["group"]),
                ),
            ] {
                tools.push(Tool::new(
                    name,
                    "Read-only catalog discovery",
                    json!({"type":"object","properties":properties,"required":required})
                        .as_object()
                        .unwrap()
                        .clone(),
                ));
            }
            if self.catalog_generation.load(Ordering::SeqCst) != 0 {
                tools.push(native_tool(
                    "get_firmware_guid_relations",
                    "analysis",
                    json!({"project_id":{"type":"string"},"program":{"type":"string"}}),
                    json!(["project_id", "program"]),
                ));
            }
            Ok(ListToolsResult::with_all_items(tools))
        }
        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let args = request.arguments.unwrap_or_default();
            if request.name == "job_status" {
                return Ok(CallToolResponse::Complete(CallToolResult::structured(
                    json!({"job_id":args["job_id"],"output":"{\"functions\": []}","state":"succeeded"}),
                )));
            }
            if request.name != "list_functions"
                || !args.contains_key("program")
                || !args.contains_key("project_id")
            {
                return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text("native selector error"),
                ])));
            }
            let active = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(active, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(100)).await;
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            Ok(CallToolResponse::Complete(CallToolResult::structured(
                json!({"project":args["project_id"],"functions":[{"function_name":"native_f","decompiled_code":"int native_f(void) { return 1; }"}]}),
            )))
        }
    }

    #[tokio::test]
    async fn two_independent_mcp_services_forward_once_and_keep_concurrency() {
        let native = Native {
            calls: Arc::new(AtomicUsize::new(0)),
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_in_flight: Arc::new(AtomicUsize::new(0)),
            catalog_generation: Arc::new(AtomicUsize::new(0)),
        };
        let identity = |id: &str| {
            briareus_service_catalog::builtin_services()
                .unwrap()
                .into_iter()
                .find(|s| s.id == id)
                .unwrap()
        };
        let settings = || PrivateMcpSettings::from_csv(None, None);
        let upstream = private_mcp_router(
            native.clone(),
            identity("ghidra"),
            "test".into(),
            settings(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let upstream_task =
            tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
        let backend = Backend::new(upstream_url).unwrap();
        let audit =
            AuditReporter::start("http://127.0.0.1:1", "", AuditReporterConfig::default()).unwrap();
        let telemetry = Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "analyzer-g-test".into(),
            scope: "analysis-g".into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(30),
        })
        .unwrap();
        let handler = Analyzer {
            backend: backend.clone(),
            audit,
            telemetry,
        };
        let public = private_mcp_router(handler, identity("analysis-g"), "test".into(), settings());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let public_task = tokio::spawn(async move { axum::serve(listener, public).await.unwrap() });
        let transport = StreamableHttpClientTransport::with_client(
            reqwest::Client::new(),
            StreamableHttpClientTransportConfig::with_uri(url).reinit_on_expired_session(false),
        );
        let mut client = ().serve(transport).await.unwrap();
        let tools = client.peer().list_all_tools().await.unwrap();
        assert!(tools.iter().any(|t| t.name == "list_actions"));
        assert!(!tools.iter().any(|t| t.name == "list_functions"));
        let call = |name: &'static str, args: Value| {
            CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone())
        };
        // The MCP client does not issue another tools/list. A later
        // discovery request must nevertheless see the changed upstream.
        let missing = client
            .peer()
            .call_tool(call(
                "check_tools",
                json!({"tools":"get_firmware_guid_relations"}),
            ))
            .await
            .unwrap();
        assert_eq!(
            missing.structured_content.unwrap()["results"]["get_firmware_guid_relations"]["status"],
            "not_found"
        );
        native.catalog_generation.store(1, Ordering::SeqCst);
        let found = client
            .peer()
            .call_tool(call(
                "search_tools",
                json!({"query":"firmware_guid_relations"}),
            ))
            .await
            .unwrap();
        assert_eq!(
            found.structured_content.unwrap()["matches"][0]["name"],
            "get_firmware_guid_relations"
        );
        let groups = client
            .peer()
            .call_tool(call("list_tool_groups", json!({})))
            .await
            .unwrap();
        assert!(
            groups.structured_content.unwrap()["groups"]
                .as_array()
                .unwrap()
                .iter()
                .any(|g| g["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t == "get_firmware_guid_relations"))
        );
        let group = client
            .peer()
            .call_tool(call("load_tool_group", json!({"group":"analysis"})))
            .await
            .unwrap();
        assert!(
            group.structured_content.unwrap()["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "get_firmware_guid_relations")
        );
        native.catalog_generation.store(0, Ordering::SeqCst);
        let removed = client
            .peer()
            .call_tool(call(
                "check_tools",
                json!({"tools":"get_firmware_guid_relations"}),
            ))
            .await
            .unwrap();
        assert_eq!(
            removed.structured_content.unwrap()["results"]["get_firmware_guid_relations"]["status"],
            "not_found"
        );
        // No native tool dispatch for discovery, even across a catalog change.
        assert_eq!(native.calls.load(Ordering::SeqCst), 0);
        let (a, b) = tokio::join!(
            client.peer().call_tool(call(
                "list_actions",
                json!({"project_id":"alpha","program":"a.elf"})
            )),
            client.peer().call_tool(call(
                "list_actions",
                json!({"project_id":"beta","program":"b.elf"})
            ))
        );
        let a = a.unwrap().structured_content.unwrap();
        let b = b.unwrap().structured_content.unwrap();
        assert_eq!(a["project"], "alpha");
        assert_eq!(b["project"], "beta");
        assert_eq!(a["actions"][0]["action_name"], "native_f");
        assert_eq!(
            a["actions"][0]["behavior"],
            "int native_f(void) { return 1; }"
        );
        assert_eq!(native.max_in_flight.load(Ordering::SeqCst), 2);
        let status = client
            .peer()
            .call_tool(call("job_status", json!({"job_id":"test-job"})))
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(status["output"], "{\"functions\": []}");
        let denied = client
            .peer()
            .call_tool(call(
                "list_functions",
                json!({"project_id":"alpha","program":"a.elf"}),
            ))
            .await
            .unwrap();
        assert_eq!(denied.is_error, Some(true));
        assert_eq!(native.calls.load(Ordering::SeqCst), 3);
        let _ = client.close_with_timeout(Duration::from_secs(2)).await;
        backend.close().await;
        public_task.abort();
        upstream_task.abort();
    }
}
