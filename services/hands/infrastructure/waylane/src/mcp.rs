//! WayLane private MCP service and account administration.
//! Uses the shared private transport and Gateway discovery contract.
mod runtime;
use crate::api::{Account, Change, Diagnose, Find, Inspect, Inventory, Latency, Node, WayLaneApi};
use crate::policy::WayLaneDirectory;
use axum::{Router, routing::get};
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use briareus_hand_core::{HandError, ServiceIdentity, Telemetry};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use rmcp::{
    Json, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
pub use runtime::run;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{sync::Arc, time::Instant};
const STARTUP: &str = "Call get_help({}) for WayLane guidance. Select an explicit account_id. Use the configured test subscription only with explicit registration consent.";
#[cfg(test)]
#[path = "../tests/units/mcp.rs"]
mod tests;

fn outcome(result: Result<Value, HandError>) -> CallToolResult {
    match result {
        Ok(value) => CallToolResult::structured(value),
        Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
    }
}

pub struct WayLaneHand<D: WayLaneDirectory> {
    api: Arc<WayLaneApi<D>>,
    telemetry: Telemetry,
    tool_router: ToolRouter<Self>,
    user_guidance: Option<(GuidanceRepository, Authority)>,
}

impl<D: WayLaneDirectory> Clone for WayLaneHand<D> {
    fn clone(&self) -> Self {
        Self {
            api: Arc::clone(&self.api),
            telemetry: self.telemetry.clone(),
            tool_router: self.tool_router.clone(),
            user_guidance: self.user_guidance.clone(),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct HelpRequest {
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    operation: Option<String>,
}

fn resolve_waylane_help<D: WayLaneDirectory + 'static>(
    hand: &WayLaneHand<D>,
    args: serde_json::Map<String, Value>,
) -> Result<Json<Value>, String> {
    let guide = unified_help::Guide {
        uri: "skill://waylane/SKILL.md",
        markdown: include_str!("SKILL.md"),
    };
    guide
        .resolve(&args, |name, operation| {
            let tool = hand
                .tool_router
                .list_all()
                .into_iter()
                .find(|t| t.name.as_ref() == name)
                .ok_or_else(|| rmcp::ErrorData::invalid_params("Unknown published tool", None))?;
            unified_help::describe_tool(&tool, operation)
        })
        .map(Json)
        .map_err(|error| error.message.to_string())
}

#[tool_router(router = tool_router)]
impl<D: WayLaneDirectory + 'static> WayLaneHand<D> {
    #[tool(
        name = "get_help",
        description = "Read the built-in Hand guide or inspect a published tool. Never executes the selected tool.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = false
        )
    )]
    async fn get_help(
        &self,
        Parameters(request): Parameters<HelpRequest>,
    ) -> Result<Json<Value>, String> {
        let mut args = serde_json::Map::new();
        if let Some(name) = request.tool {
            args.insert("tool".into(), json!(name));
        }
        if let Some(op) = request.operation {
            args.insert("operation".into(), json!(op));
        }
        resolve_waylane_help(self, args)
    }
    fn guidance_tools(&self) -> Vec<briareus_guidance::instructions::ToolChoice> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(|tool| briareus_guidance::help::choice(&tool))
            .collect()
    }
    fn new(api: WayLaneApi<D>, telemetry: Telemetry) -> Self {
        Self {
            api: Arc::new(api),
            telemetry,
            tool_router: Self::tool_router(),
            user_guidance: None,
        }
    }
    #[tool(
        name = "waylane_accounts",
        description = "List enabled WayLane accounts without authentication data.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn accounts(&self) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let result = self.api.accounts().await;
        self.telemetry.record_outcome(
            "waylane",
            "waylane_accounts",
            started,
            result.as_ref().map(|_| ()),
        );
        Ok(outcome(result))
    }
    #[tool(
        name = "waylane_access",
        description = "Check live API access and effective scoped grants for this account.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn access(
        &self,
        Parameters(p): Parameters<Account>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let result = self.api.access(p).await;
        self.telemetry.record_outcome(
            "waylane",
            "waylane_access",
            started,
            result.as_ref().map(|_| ()),
        );
        Ok(outcome(result))
    }
    #[tool(
        name = "waylane_inventory",
        description = "List nodes, hosts, groups, numeric Xray profiles or saved blazecore documents. Use a compatible document UUID for assign_xray.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn inventory(
        &self,
        Parameters(p): Parameters<Inventory>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let result = self.api.inventory(p).await;
        self.telemetry.record_outcome(
            "waylane",
            "waylane_inventory",
            started,
            result.as_ref().map(|_| ()),
        );
        Ok(outcome(result))
    }
    #[tool(
        name = "waylane_node_status",
        description = "Check a node's registration, last deployment operation and observed Xray and BlazeCore generations.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn node_status(
        &self,
        Parameters(p): Parameters<Node>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let result = self.api.node_status(p).await;
        self.telemetry.record_outcome(
            "waylane",
            "waylane_node_status",
            started,
            result.as_ref().map(|_| ()),
        );
        Ok(outcome(result))
    }
    #[tool(
        name = "waylane_subscription_find",
        description = "Find by internal UUID prefix. Selecting another owner_id requires all scopes for both subscriptions.read and admins.read.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn subscription_find(
        &self,
        Parameters(p): Parameters<Find>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let result = self.api.subscription_find(p).await;
        self.telemetry.record_outcome(
            "waylane",
            "waylane_subscription_find",
            started,
            result.as_ref().map(|_| ()),
        );
        Ok(outcome(result))
    }
    #[tool(
        name = "waylane_subscription_inspect",
        description = "Inspect entitlement, quota and potential host access via groups. No device registration or traffic test.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn subscription_inspect(
        &self,
        Parameters(p): Parameters<Inspect>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let result = self.api.subscription_inspect(p).await;
        self.telemetry.record_outcome(
            "waylane",
            "waylane_subscription_inspect",
            started,
            result.as_ref().map(|_| ()),
        );
        Ok(outcome(result))
    }
    #[tool(
        name = "waylane_node_latency",
        description = "Measure up to four outbound tags on a deployed generation if supported. Requires nodes.stats, nodes.read and cores.read.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    async fn node_latency(
        &self,
        Parameters(p): Parameters<Latency>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let result = self.api.node_latency(p).await;
        self.telemetry.record_outcome(
            "waylane",
            "waylane_node_latency",
            started,
            result.as_ref().map(|_| ()),
        );
        Ok(outcome(result))
    }
    #[tool(
        name = "waylane_node_change",
        description = "Preview or apply a granted node operation. For assign_xray use the UUID and revision of a compatible blazecore document.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    async fn node_change(
        &self,
        Parameters(p): Parameters<Change>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let result = self.api.node_change(p).await;
        self.telemetry.record_outcome(
            "waylane",
            "waylane_node_change",
            started,
            result.as_ref().map(|_| ()),
        );
        Ok(outcome(result))
    }
    #[tool(
        name = "waylane_diagnose",
        description = "Fetch the designated test feed using a configured test device. May register a device. Requires operator opt-in and explicit confirmation.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    async fn diagnose(
        &self,
        Parameters(p): Parameters<Diagnose>,
    ) -> Result<CallToolResult, rmcp::ErrorData> {
        let started = Instant::now();
        let result = self.api.diagnose(p).await;
        self.telemetry.record_outcome(
            "waylane",
            "waylane_diagnose",
            started,
            result.as_ref().map(|_| ()),
        );
        Ok(outcome(result))
    }
}
async fn waylane_help<D: WayLaneDirectory + 'static>(
    hand: &WayLaneHand<D>,
    args: serde_json::Map<String, Value>,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
) -> Result<Value, rmcp::ErrorData> {
    unified_help::resolve_with_user(
        unified_help::Guide {
            uri: "skill://waylane/SKILL.md",
            markdown: include_str!("SKILL.md"),
        },
        args,
        context,
        hand.user_guidance
            .as_ref()
            .map(|(repo, authority)| (repo, authority)),
        &hand.tool_router.list_all(),
    )
    .await
}

#[tool_handler(router = self.tool_router)]
impl<D: WayLaneDirectory + 'static> ServerHandler for WayLaneHand<D> {
    async fn list_resources(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://waylane/SKILL.md",
            markdown: include_str!("SKILL.md"),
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
            uri: "skill://waylane/SKILL.md",
            markdown: include_str!("SKILL.md"),
        };
        Ok(rmcp::model::ReadResourceResult::new(vec![guide.read(&request.uri)?]).into())
    }

    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        if request.name.as_ref() == unified_help::TOOL {
            let response =
                match waylane_help(self, request.arguments.unwrap_or_default(), &context).await {
                    Ok(value) => CallToolResult::structured(value),
                    Err(error) => {
                        CallToolResult::error(vec![ContentBlock::text(error.message.into_owned())])
                    }
                };
            return Ok(rmcp::model::CallToolResponse::Complete(response));
        }
        let tool = request.name.to_string();
        let arguments = request.arguments.clone().unwrap_or_default();
        let call =
            rmcp::handler::server::tool::ToolCallContext::new(self, request, context.clone());
        let mut response = self.tool_router.call(call).await?;
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut response);
        Ok(response)
    }
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new("waylane", env!("CARGO_PKG_VERSION")))
        .with_instructions(STARTUP)
    }
}

fn router<D: WayLaneDirectory + 'static>(
    server: WayLaneHand<D>,
    settings: PrivateMcpSettings,
    environment: String,
) -> Router {
    // Provider-specific internal diagnostics are secret-safe. MCP transport and
    // readiness/identity routes belong to the shared runtime.
    let otel_enabled = server.telemetry.enabled();
    private_mcp_router(
        server,
        ServiceIdentity::new("waylane", "WayLane", "infrastructure")
            .expect("static WayLane identity is valid"),
        environment,
        settings,
    )
    .route(
        "/health/observability",
        get(move || async move {
            axum::Json(json!({"otel_enabled": otel_enabled, "audit_owner": "gateway", "enabled": false, "queued_events": 0, "accepted_events": 0, "accepted_batches": 0, "failed_batches": 0, "dropped_events": 0}))
        }),
    )
}
