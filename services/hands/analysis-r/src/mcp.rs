//! MCP facade preserving the existing Analyzer-R tool catalog and payloads.
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use std::time::Instant;

use briareus_hand_core::{DiagnosticPolicy, HandError, Telemetry, ToolOutcome};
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
    pub telemetry: Telemetry,
    pub user_guidance: Option<(GuidanceRepository, Authority)>,
}

impl Analyzer {
    async fn forward(
        &self,
        request: CallToolRequestParams,
    ) -> (String, Result<CallToolResult, Failure>) {
        let name = request.name.to_string();
        // Keep unknown client names out of telemetry dimensions.
        let catalog = self.backend.tools().await;
        let known = catalog
            .as_ref()
            .is_ok_and(|tools| tools.iter().any(|tool| tool.name == name));
        let tool = if known {
            name
        } else {
            "unknown_tool".to_owned()
        };
        let result = match catalog {
            Ok(_) if known => self.backend.call(request).await,
            Ok(_) => Err(Failure::UnknownTool),
            Err(error) => Err(error),
        };
        (tool, result)
    }

    fn local_rejection(result: &Result<CallToolResult, Failure>) -> bool {
        matches!(result, Err(Failure::UnknownTool))
            || matches!(result, Err(Failure::Protocol(error)) if error.code.0 == -32602)
    }

    fn outcome_metadata(result: &CallToolResult) -> (Option<&str>, bool) {
        let kind = result
            .meta
            .as_ref()
            .and_then(|meta| meta.0.get("briareus.outcome"))
            .and_then(serde_json::Value::as_str);
        let classified = matches!(kind, Some("caller_rejected" | "runtime_error"));
        let reported = result.is_error == Some(true)
            && classified
            && result
                .meta
                .as_ref()
                .and_then(|meta| meta.0.get("briareus.diagnostic_owner"))
                .and_then(serde_json::Value::as_bool)
                == Some(true);
        (kind, reported)
    }

    fn legacy_open_required(result: &CallToolResult, tool: &str, classified: bool) -> bool {
        !classified
            && tool == "list_files"
            && result.is_error == Some(true)
            && result.content.iter().any(|block| {
                block
                    .as_text()
                    .is_some_and(|text| text.text == OPEN_FILE_REQUIRED)
            })
    }

    fn classify_result(result: &CallToolResult, rejected: bool) -> Result<(), HandError> {
        if rejected {
            Err(HandError::Invalid("native caller rejected".into()))
        } else if result.is_error == Some(true) {
            Err(HandError::Runtime("radare2 operation failed"))
        } else {
            Ok(())
        }
    }

    fn record_call(
        &self,
        tool: &str,
        started: Instant,
        outcome: &Result<(), HandError>,
        backend_reported: bool,
    ) {
        self.telemetry.record_outcome_with_policy(
            ToolOutcome::new("analysis-r", tool, started, outcome.as_ref().map(|_| ())),
            DiagnosticPolicy::from_backend_reported(backend_reported),
        );
    }

    fn complete_response(
        &self,
        tool: &str,
        started: Instant,
        mut result: CallToolResult,
        local_rejected: bool,
    ) -> CallToolResponse {
        let (kind, reported) = Self::outcome_metadata(&result);
        let classified = matches!(kind, Some("caller_rejected" | "runtime_error"));
        let legacy = Self::legacy_open_required(&result, tool, classified);
        let rejected = result.is_error == Some(true)
            && (kind == Some("caller_rejected") || local_rejected || legacy);
        let outcome = Self::classify_result(&result, rejected);
        if legacy {
            result = CallToolResult::error(vec![ContentBlock::text(OPEN_FILE_REQUIRED)]);
        }
        // Public payload must never include private diagnostic ownership.
        result.result_type = Some(ResultType::COMPLETE);
        result.meta = None;
        self.record_call(tool, started, &outcome, reported);
        CallToolResponse::Complete(result)
    }
}

async fn help_tools(hand: &Analyzer, empty: bool) -> Result<Vec<rmcp::model::Tool>, ErrorData> {
    let tools = if empty {
        Vec::new()
    } else {
        hand.backend
            .tools()
            .await
            .map_err(Failure::into_mcp)?
            .to_vec()
    };
    Ok(tools)
}

async fn get_help(
    hand: &Analyzer,
    args: serde_json::Map<String, serde_json::Value>,
    context: &RequestContext<RoleServer>,
) -> Result<serde_json::Value, ErrorData> {
    let tools = help_tools(hand, args.is_empty()).await?;
    unified_help::resolve_with_user(
        unified_help::Guide {
            uri: "skill://analysis-r/SKILL.md",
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

impl ServerHandler for Analyzer {
    async fn list_resources(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://analysis-r/SKILL.md",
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
            uri: "skill://analysis-r/SKILL.md",
            markdown: include_str!("../README.md"),
        };
        Ok(rmcp::model::ReadResourceResult::new(vec![guide.read(&request.uri)?]).into())
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().build())
            .with_server_info(Implementation::new("analysis-r", env!("CARGO_PKG_VERSION")))
            .with_instructions("Call get_help without arguments for the bundled Hand guide; use get_help with a published tool name for its schema. Developer guidance is read-only. User guidance is available only to verified callers when supported.")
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
                .iter()
                .cloned()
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

        let arguments = request.arguments.clone().unwrap_or_default();
        let started = Instant::now();
        let (tool, result) = self.forward(request).await;
        let local_rejected = Self::local_rejection(&result);
        let result = match result {
            Ok(result) => result,
            Err(error) => error.into_tool_result(),
        };
        let mut response = self.complete_response(&tool, started, result, local_rejected);
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut response);
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::MetaObject;
    use serde_json::json;

    #[test]
    fn legacy_open_file_prerequisite_is_exact_and_scoped() {
        let result = CallToolResult::error(vec![ContentBlock::text(OPEN_FILE_REQUIRED)]);
        assert!(Analyzer::legacy_open_required(&result, "list_files", false));
        assert!(!Analyzer::legacy_open_required(&result, "list_files", true));
        assert!(!Analyzer::legacy_open_required(
            &result,
            "list_tools",
            false
        ));
    }

    #[test]
    fn rejected_calls_remain_distinct_from_runtime_failures() {
        let result = CallToolResult::error(vec![ContentBlock::text("failure")]);
        assert!(matches!(
            Analyzer::classify_result(&result, true),
            Err(HandError::Invalid(_))
        ));
        assert!(matches!(
            Analyzer::classify_result(&result, false),
            Err(HandError::Runtime(_))
        ));
    }

    fn reported_error() -> CallToolResult {
        let mut result = CallToolResult::error(vec![ContentBlock::text("failure")]);
        let mut meta = MetaObject::new();
        meta.0
            .insert("briareus.outcome".into(), json!("caller_rejected"));
        meta.0
            .insert("briareus.diagnostic_owner".into(), json!(true));
        result.meta = Some(meta);
        result
    }

    #[test]
    fn backend_diagnostics_are_only_suppressed_for_explicit_ownership() {
        let mut result = reported_error();
        assert_eq!(
            Analyzer::outcome_metadata(&result),
            (Some("caller_rejected"), true)
        );
        result
            .meta
            .as_mut()
            .unwrap()
            .0
            .remove("briareus.diagnostic_owner");
        assert_eq!(
            Analyzer::outcome_metadata(&result),
            (Some("caller_rejected"), false)
        );
    }
}
