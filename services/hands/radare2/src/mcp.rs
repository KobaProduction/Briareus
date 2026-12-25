//! Preserve the native catalog, error classification and Gateway-owned public audit.
use crate::backend::{Backend, Failure, OPEN_FILE_REQUIRED};
use axum::http::request::Parts;
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use briareus_hand_core::{HandError, Telemetry};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ResultType, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleServer},
};
use std::time::Instant;

#[derive(Clone)]
pub struct Radare2 {
    pub backend: Backend,
    pub telemetry: Telemetry,
    pub user_guidance: Option<(GuidanceRepository, Authority)>,
}

impl Radare2 {
    async fn forward(
        &self,
        request: CallToolRequestParams,
    ) -> (String, Result<CallToolResult, Failure>) {
        let name = request.name.to_string();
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

    fn outcome(tool: &str, result: &Result<CallToolResult, Failure>) -> Result<(), HandError> {
        match result {
            Ok(reply) if reply.is_error == Some(true) => {
                Err(HandError::Runtime("Native radare2 operation failed"))
            }
            Ok(_) => Ok(()),
            Err(error) if error.caller_rejected(tool) => {
                Err(HandError::Invalid(OPEN_FILE_REQUIRED.into()))
            }
            Err(Failure::UnknownTool | Failure::Protocol { code: -32602, .. }) => {
                Err(HandError::Invalid("invalid native request".into()))
            }
            Err(Failure::Selection) => Err(HandError::Runtime("Native radare2 selection failed")),
            Err(Failure::Protocol { .. }) => {
                Err(HandError::Runtime("Native radare2 protocol error"))
            }
            Err(Failure::Unavailable | Failure::OutcomeUnknown) => Err(HandError::Transport),
        }
    }

    fn forwarded(context: &RequestContext<RoleServer>) -> bool {
        context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.headers.get("x-koba-proxy-origin"))
            .and_then(|value| value.to_str().ok())
            .is_some_and(|origin| {
                let origin = origin.trim();
                origin.eq_ignore_ascii_case("analysis-r")
                    || briareus_service_catalog::is_retired_service_id(&origin.to_ascii_lowercase())
            })
    }

    fn mark_forwarded_error(&self, result: &mut CallToolResult, error: &HandError) {
        let mut meta = rmcp::model::MetaObject::default();
        meta.0.insert(
            "briareus.outcome".into(),
            serde_json::json!(if error.is_caller_rejection() {
                "caller_rejected"
            } else {
                "runtime_error"
            }),
        );
        meta.0.insert(
            "briareus.diagnostic_owner".into(),
            serde_json::json!(self.telemetry.enabled()),
        );
        result.meta = Some(meta);
    }

    fn complete_response(
        &self,
        tool: &str,
        started: Instant,
        result: Result<CallToolResult, Failure>,
        context: RequestContext<RoleServer>,
    ) -> CallToolResponse {
        let outcome = Self::outcome(tool, &result);
        let mut response = match result {
            Ok(result) => result,
            Err(error) => error.into_result(tool),
        };
        response.result_type = Some(ResultType::COMPLETE);
        response.meta = None;
        self.telemetry
            .record_outcome("radare2", tool, started, outcome.as_ref().map(|_| ()));
        if Self::forwarded(&context)
            && let Err(error) = &outcome
        {
            self.mark_forwarded_error(&mut response, error);
        }
        CallToolResponse::Complete(response)
    }
}

async fn help_tools(hand: &Radare2, empty: bool) -> Result<Vec<rmcp::model::Tool>, ErrorData> {
    let tools = if empty {
        Vec::new()
    } else {
        hand.backend.tools().await.map_err(Failure::into_mcp)?
    };
    Ok(tools)
}

async fn get_help(
    hand: &Radare2,
    args: serde_json::Map<String, serde_json::Value>,
    context: &RequestContext<RoleServer>,
) -> Result<serde_json::Value, ErrorData> {
    let tools = help_tools(hand, args.is_empty()).await?;
    unified_help::resolve_with_user(
        unified_help::Guide {
            uri: "skill://radare2/SKILL.md",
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

impl ServerHandler for Radare2 {
    async fn list_resources(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://radare2/SKILL.md",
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
            uri: "skill://radare2/SKILL.md",
            markdown: include_str!("../README.md"),
        };
        Ok(rmcp::model::ReadResourceResult::new(vec![guide.read(&request.uri)?]).into())
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().build())
            .with_server_info(Implementation::new("radare2", env!("CARGO_PKG_VERSION")))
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

        let arguments = request.arguments.clone().unwrap_or_default();
        let started = Instant::now();
        let (tool, result) = self.forward(request).await;
        let mut response = self.complete_response(&tool, started, result, context.clone());
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut response);
        Ok(response)
    }
}
