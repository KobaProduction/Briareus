//! Preserve the native catalog, error classification and Gateway-owned public audit.
use crate::backend::{Backend, Failure, OPEN_FILE_REQUIRED};
use axum::http::request::Parts;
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

impl ServerHandler for Radare2 {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("radare2", env!("CARGO_PKG_VERSION")))
    }
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.backend.tools().await.map_err(Failure::into_mcp)?,
        ))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let (tool, result) = self.forward(request).await;
        Ok(self.complete_response(&tool, started, result, context))
    }
}
