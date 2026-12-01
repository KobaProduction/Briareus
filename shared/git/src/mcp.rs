//! Shared MCP presentation boundary. Only implemented operations are advertised.
//! The existing private HTTP runtime hosts this handler; no new OAuth authority.
use std::{sync::Arc, time::Instant};

use briareus_hand_core::{AccountDirectory, AuditReporter, HandError, Telemetry};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};

use crate::{
    application::{ForkProvider, SourceControl},
    domain::{ForkInput, Provider},
};

const FORK: &str = "fork_repository";

fn fork_tool(provider: Provider) -> Tool {
    let name = match provider {
        Provider::GitHub => "GitHub",
        Provider::GitLab => "GitLab",
    };
    // Freeze the existing FastMCP wire schema rather than advertise different
    // generated property titles or nullable fields during implementation migration.
    serde_json::from_value(json!({
        "name": FORK,
        "title": format!("{name} fork repository"),
        "description": "Request a native fork under an explicit destination namespace and name.\n\nGitHub inherits provider fork visibility; GitLab requests private visibility.\nProvider permissions and fork restrictions remain authoritative.\nForking is asynchronous. Verify the destination and import readiness before\ncheckout. After an uncertain failure, inspect the destination before retrying.",
        "inputSchema": {
            "type": "object", "additionalProperties": false,
            "properties": {
                "account_id": {"type":"string"}, "repository": {"type":"string"},
                "namespace": {"type":"string"}, "name": {"type":"string"},
            },
            "required": ["account_id","repository","namespace","name"],
        },
        "outputSchema": {"additionalProperties": {}, "type":"object"},
        "annotations": {
            "readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":true
        },
        "_meta": {"fastmcp":{"tags":[]}},
    })).expect("static fork schema is valid")
}

pub struct SourceControlMcp<D, P> {
    application: Arc<SourceControl<D, P>>,
    audit: AuditReporter,
    telemetry: Telemetry,
}

impl<D, P> Clone for SourceControlMcp<D, P> {
    fn clone(&self) -> Self {
        Self {
            application: self.application.clone(),
            audit: self.audit.clone(),
            telemetry: self.telemetry.clone(),
        }
    }
}

impl<D: AccountDirectory, P: ForkProvider> SourceControlMcp<D, P> {
    pub fn new(
        application: SourceControl<D, P>,
        audit: AuditReporter,
        telemetry: Telemetry,
    ) -> Self {
        Self {
            application: Arc::new(application),
            audit,
            telemetry,
        }
    }

    async fn dispatch(&self, name: &str, arguments: Value) -> Result<Value, HandError> {
        if name != FORK {
            return Err(HandError::Invalid("unknown tool".into()));
        }
        let input: ForkInput = serde_json::from_value(arguments)
            .map_err(|_| HandError::Invalid("invalid fork arguments".into()))?;
        let result = self.application.fork_repository(input).await?;
        serde_json::to_value(result).map_err(|_| HandError::InvalidResponse)
    }
}

impl<D: AccountDirectory + 'static, P: ForkProvider + 'static> ServerHandler
    for SourceControlMcp<D, P>
{
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new(self.application.provider().id(), env!("CARGO_PKG_VERSION")),
        )
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(vec![fork_tool(
            self.application.provider(),
        )]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let name = if request.name == FORK {
            FORK
        } else {
            "unknown_tool"
        };
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let account_id = arguments
            .get("account_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let result = self.dispatch(name, arguments.clone()).await;
        let scope = self.application.provider().id();
        self.audit
            .record_outcome(scope, name, account_id, started, &result);
        self.telemetry
            .record_outcome(scope, name, started, result.as_ref().map(|_| ()));
        let reply = match result {
            Ok(value) => {
                let mut reply =
                    CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
                reply.structured_content = Some(value);
                reply
            }
            Err(error) => {
                let mut message = error.to_string();
                if matches!(
                    error,
                    HandError::Transport
                        | HandError::InvalidResponse
                        | HandError::UpstreamStatus(500..=599)
                ) {
                    message.push_str("; inspect the exact fork destination before retrying");
                }
                CallToolResult::error(vec![ContentBlock::text(message)])
            }
        };
        Ok(CallToolResponse::Complete(reply))
    }
}
