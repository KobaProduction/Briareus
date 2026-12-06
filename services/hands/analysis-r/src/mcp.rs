//! MCP facade preserving the existing Analyzer-R tool catalog and payloads.
use std::time::Instant;

use briareus_hand_core::{AuditReporter, HandError, Telemetry};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ResultType, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleServer},
};

use crate::backend::{Backend, Failure, OPEN_FILE_REQUIRED};

#[derive(Clone)]
pub struct Analyzer {
    pub backend: Backend,
    pub audit: AuditReporter,
    pub telemetry: Telemetry,
}

impl ServerHandler for Analyzer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("analysis-r", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.backend
                .tools()
                .await
                .map_err(Failure::into_mcp)?
                .to_vec(),
        ))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let name = request.name.to_string();
        let account_id = request
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("account_id"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        // Do not turn arbitrary client-supplied names into audit/metric dimensions.
        let catalog = self.backend.tools().await;
        let known = catalog
            .as_ref()
            .is_ok_and(|tools| tools.iter().any(|tool| tool.name == name));
        let tool = if known { name.as_str() } else { "unknown_tool" };
        let result = match catalog {
            Ok(_) if known => self.backend.call(request).await,
            Ok(_) => Err(Failure::UnknownTool),
            Err(error) => Err(error),
        };
        let unknown = matches!(&result, Err(Failure::UnknownTool));
        let result = match result {
            Ok(result) => result,
            Err(error) => error.into_tool_result(),
        };
        let rejected = tool == "list_files"
            && result.is_error == Some(true)
            && result.content.iter().any(|block| {
                block
                    .as_text()
                    .is_some_and(|text| text.text.contains(OPEN_FILE_REQUIRED))
            });
        let mut result = if rejected {
            CallToolResult::error(vec![ContentBlock::text(OPEN_FILE_REQUIRED)])
        } else {
            result
        };
        // Upstream may negotiate an older MCP version with no resultType.
        // rmcp removes this discriminator for older downstream peers.
        result.result_type = Some(ResultType::COMPLETE);
        // The former ToolResult projection did not relay backend metadata.
        result.meta = None;
        let outcome = if rejected {
            Err(HandError::Invalid(OPEN_FILE_REQUIRED.into()))
        } else if unknown {
            Err(HandError::Invalid("Unknown tool".into()))
        } else if result.is_error == Some(true) {
            Err(HandError::Transport)
        } else {
            Ok(())
        };
        self.audit
            .record_outcome("analysis-r", tool, &account_id, started, &outcome);
        self.telemetry.record_outcome_with_rejection_warning(
            "analysis-r",
            tool,
            started,
            outcome.as_ref().map(|_| ()),
            !rejected,
        );
        Ok(CallToolResponse::Complete(result))
    }
}
