//! Preserve the native catalog, error classification and single audit owner.
use crate::backend::{Backend, Failure, OPEN_FILE_REQUIRED};
use axum::http::request::Parts;
use briareus_hand_core::{AuditReporter, HandError, Telemetry};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult,
        PaginatedRequestParams, ResultType, ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, RoleServer},
};
use std::time::Instant;

#[derive(Clone)]
pub struct Radare2 {
    pub backend: Backend,
    pub audit: AuditReporter,
    pub telemetry: Telemetry,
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
        let name = request.name.to_string();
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
        let outcome = match &result {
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
        };
        let mut response = match result {
            Ok(result) => result,
            Err(error) => error.into_result(tool),
        };
        response.result_type = Some(ResultType::COMPLETE);
        response.meta = None;
        // Preserve the established private Analyzer-R proxy convention.
        let forwarded = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.headers.get("x-koba-proxy-origin"))
            .and_then(|value| value.to_str().ok())
            .is_some_and(|origin| {
                let origin = origin.trim();
                origin.eq_ignore_ascii_case("analysis-r")
                    || briareus_service_catalog::is_retired_service_id(&origin.to_ascii_lowercase())
            });
        if !forwarded {
            self.audit
                .record_outcome("radare2", tool, "", started, &outcome);
        }
        self.telemetry
            .record_outcome("radare2", tool, started, outcome.as_ref().map(|_| ()));
        if forwarded && let Err(error) = &outcome {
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
            response.meta = Some(meta);
        }
        Ok(CallToolResponse::Complete(response))
    }
}
