//! MCP transport surface. Keep SigNoz semantics in signoz.rs and the
//! reusable Hand contracts in shared/hand-required/hand-core.
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Instant,
};

use axum::{Router, routing::get};
use briareus_hand_core::{
    AccountDirectory, DiscoveryConfig, DiscoveryRegistry, HandError, ServiceIdentity, Telemetry,
    TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_provider_accounts::{ProviderAccountStore, ProviderHand, provider_accounts_router};
use rmcp::{
    Json, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::signoz::{
    FieldLookup, HistoryWindow, NotificationRequest, RuleSelection, SigNozApi, TelemetrySearch,
};

const DEFAULT_PORT: u16 = 18081;
const DEFAULT_PROVIDER_HTTP_CACHE_ENTRIES: usize = 32;
const MAX_PROVIDER_HTTP_CACHE_ENTRIES: usize = 256;

fn configured_http_cache_capacity(value: Option<&str>) -> anyhow::Result<usize> {
    let capacity = value
        .map(str::parse::<usize>)
        .transpose()?
        .unwrap_or(DEFAULT_PROVIDER_HTTP_CACHE_ENTRIES);
    anyhow::ensure!(
        capacity <= MAX_PROVIDER_HTTP_CACHE_ENTRIES,
        "RUST_PROVIDER_HTTP_CACHE_ENTRIES must be between 0 and 256"
    );
    Ok(capacity)
}

#[derive(Debug, Deserialize, JsonSchema)]
struct AccountSelector {
    account_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct LogSearch {
    account_id: String,
    start_ms: i64,
    end_ms: i64,
    #[serde(default)]
    filter_expression: String,
    #[serde(default = "default_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

fn default_limit() -> i64 {
    100
}

#[derive(Debug, Deserialize, JsonSchema)]
struct QueryTelemetry {
    account_id: String,
    query: Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct ServiceWindow {
    account_id: String,
    start: String,
    end: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FieldKeys {
    account_id: String,
    signal: String,
    #[serde(default)]
    search_text: String,
    #[serde(default)]
    metric_name: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FieldValues {
    account_id: String,
    signal: String,
    name: String,
    #[serde(default)]
    search_text: String,
    #[serde(default)]
    metric_name: String,
}

fn alert_limit() -> i64 {
    50
}
#[derive(Debug, Deserialize, JsonSchema)]
struct AlertList {
    account_id: String,
    #[serde(default = "alert_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct AlertId {
    account_id: String,
    rule_id: String,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct AlertHistory {
    account_id: String,
    rule_id: String,
    start_ms: i64,
    end_ms: i64,
    #[serde(default = "alert_limit")]
    limit: i64,
    #[serde(default)]
    cursor: String,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct AlertPreview {
    account_id: String,
    rule: Value,
    start_ms: i64,
    end_ms: i64,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct AlertCreate {
    account_id: String,
    rule: Value,
    #[serde(default)]
    confirm: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct AlertPatch {
    account_id: String,
    rule_id: String,
    expected_updated_at: String,
    patch: Value,
    #[serde(default)]
    confirm: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct AlertEnable {
    account_id: String,
    rule_id: String,
    expected_updated_at: String,
    enabled: bool,
    #[serde(default)]
    confirm: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct AlertDelete {
    account_id: String,
    rule_id: String,
    expected_updated_at: String,
    #[serde(default)]
    confirm: bool,
}
#[derive(Debug, Deserialize, JsonSchema)]
struct AlertTest {
    account_id: String,
    rule_id: String,
    expected_updated_at: String,
    channel: String,
    request_id: String,
    #[serde(default)]
    confirm: bool,
}

fn output(result: Result<Value, HandError>) -> Result<Json<Value>, String> {
    result.map(Json).map_err(|error| error.to_string())
}

fn provider_output(result: Result<Value, HandError>) -> Result<CallToolResult, String> {
    // JsonValue tools expose their payload inside structuredContent.result,
    // but return the raw provider JSON in the text fallback. The two views must
    // remain intentionally distinct for existing MCP clients.
    result
        .map(|value| {
            let mut reply = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
            reply.structured_content = Some(json!({"result": value}));
            reply
        })
        .map_err(|error| error.to_string())
}

const WRAPPED_SIGNOZ_TOOLS: &[&str] = &[
    "signoz_search_logs",
    "signoz_search_traces",
    "signoz_query_telemetry",
    "signoz_list_services",
    "signoz_field_keys",
    "signoz_field_values",
    "signoz_list_alert_rules",
    "signoz_get_alert_rule",
    "signoz_list_triggered_alerts",
    "signoz_get_alert_history",
    "signoz_list_notification_channels",
    "signoz_preview_alert",
    "signoz_create_alert",
    "signoz_update_alert",
    "signoz_set_alert_enabled",
    "signoz_delete_alert",
    "signoz_test_alert_notification",
];

impl AlertTest {
    fn request(&self) -> NotificationRequest<'_> {
        NotificationRequest {
            rule: RuleSelection {
                id: &self.rule_id,
                revision: &self.expected_updated_at,
                confirm: self.confirm,
            },
            channel: &self.channel,
            request_id: &self.request_id,
        }
    }
}

pub struct SigNozHand<D: AccountDirectory> {
    api: Arc<SigNozApi<D>>,
    telemetry: Telemetry,
    tool_router: ToolRouter<Self>,
    user_guidance: Option<(GuidanceRepository, Authority)>,
}

impl<D: AccountDirectory> Clone for SigNozHand<D> {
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

fn resolve_signoz_help<D: AccountDirectory + 'static>(
    hand: &SigNozHand<D>,
    args: serde_json::Map<String, Value>,
) -> Result<Json<Value>, String> {
    let guide = unified_help::Guide {
        uri: "skill://signoz/SKILL.md",
        markdown: include_str!("../README.md"),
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
impl<D: AccountDirectory + 'static> SigNozHand<D> {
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
        resolve_signoz_help(self, args)
    }

    fn assign_output_schema(
        tools: &mut ToolRouter<Self>,
        names: &[&str],
        schema: Arc<serde_json::Map<String, Value>>,
    ) {
        for name in names {
            tools
                .map
                .get_mut(*name)
                .expect("registered SigNoz tool")
                .attr
                .output_schema = Some(Arc::clone(&schema));
        }
    }

    fn set_output_schemas(tools: &mut ToolRouter<Self>) {
        let object = Arc::new(serde_json::Map::from_iter([
            ("additionalProperties".into(), json!({})),
            ("type".into(), json!("object")),
        ]));
        let wrapped = Arc::new(serde_json::Map::from_iter([
            ("properties".into(), json!({"result": {}})),
            ("required".into(), json!(["result"])),
            ("type".into(), json!("object")),
            ("x-fastmcp-wrap-result".into(), json!(true)),
        ]));
        Self::assign_output_schema(tools, &["signoz_sources", "signoz_connection"], object);
        Self::assign_output_schema(tools, WRAPPED_SIGNOZ_TOOLS, wrapped);
    }

    fn guidance_tools(&self) -> Vec<briareus_guidance::instructions::ToolChoice> {
        self.tool_router
            .list_all()
            .into_iter()
            .map(|tool| briareus_guidance::help::choice(&tool))
            .collect()
    }
    fn new(api: SigNozApi<D>, telemetry: Telemetry) -> Self {
        let mut tool_router = Self::tool_router();
        // Preserve the FastMCP result-wrapper distinction for existing clients.
        Self::set_output_schemas(&mut tool_router);
        Self {
            api: Arc::new(api),
            telemetry,
            tool_router,
            user_guidance: None,
        }
    }

    fn record_outcome(
        &self,
        tool: &'static str,
        _account: &str,
        started: Instant,
        result: &Result<Value, HandError>,
    ) {
        self.telemetry
            .record_outcome("signoz", tool, started, result.as_ref().map(|_| ()));
    }

    #[tool(
        name = "signoz_sources",
        description = "List configured SigNoz sources without exposing credentials.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn sources(&self) -> Result<Json<Value>, String> {
        let started = Instant::now();
        let result = self.api.sources().await;
        self.record_outcome("signoz_sources", "", started, &result);
        output(result)
    }

    #[tool(
        name = "signoz_connection",
        description = "Show safe metadata for one configured SigNoz source.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn connection(
        &self,
        Parameters(p): Parameters<AccountSelector>,
    ) -> Result<Json<Value>, String> {
        let started = Instant::now();
        let result = self.api.connection(&p.account_id).await;
        self.record_outcome("signoz_connection", &p.account_id, started, &result);
        output(result)
    }

    #[tool(
        name = "signoz_search_logs",
        description = "Search runtime logs in a selected SigNoz source.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_logs(
        &self,
        Parameters(p): Parameters<LogSearch>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .search_logs(
                &p.account_id,
                TelemetrySearch::new(
                    p.start_ms,
                    p.end_ms,
                    &p.filter_expression,
                    p.limit,
                    p.offset,
                ),
            )
            .await;
        self.record_outcome("signoz_search_logs", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_search_traces",
        description = "Search traces in a selected SigNoz source.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_traces(
        &self,
        Parameters(p): Parameters<LogSearch>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .search_traces(
                &p.account_id,
                TelemetrySearch::new(
                    p.start_ms,
                    p.end_ms,
                    &p.filter_expression,
                    p.limit,
                    p.offset,
                ),
            )
            .await;
        self.record_outcome("signoz_search_traces", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_query_telemetry",
        description = "Run a read-only SigNoz Query Builder v5 query for logs, traces or metrics.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn query_telemetry(
        &self,
        Parameters(p): Parameters<QueryTelemetry>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self.api.query_range(&p.account_id, &p.query).await;
        self.record_outcome("signoz_query_telemetry", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_list_services",
        description = "List services observed in an ISO 8601 or Unix timestamp window.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_services(
        &self,
        Parameters(p): Parameters<ServiceWindow>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .list_services(&p.account_id, &p.start, &p.end)
            .await;
        self.record_outcome("signoz_list_services", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_field_keys",
        description = "Discover available SigNoz field keys for logs, traces or metrics.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn field_keys(
        &self,
        Parameters(p): Parameters<FieldKeys>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .field_keys(
                &p.account_id,
                FieldLookup {
                    signal: &p.signal,
                    name: None,
                    search_text: &p.search_text,
                    metric_name: &p.metric_name,
                },
            )
            .await;
        self.record_outcome("signoz_field_keys", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_field_values",
        description = "Discover values for one field in a selected SigNoz source.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn field_values(
        &self,
        Parameters(p): Parameters<FieldValues>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .field_values(
                &p.account_id,
                FieldLookup {
                    signal: &p.signal,
                    name: Some(&p.name),
                    search_text: &p.search_text,
                    metric_name: &p.metric_name,
                },
            )
            .await;
        self.record_outcome("signoz_field_values", &p.account_id, started, &result);
        provider_output(result)
    }
    #[tool(
        name = "signoz_list_alert_rules",
        description = "List configured SigNoz alert rules with bounded pagination; obtain exact rule IDs.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_alert_rules(
        &self,
        Parameters(p): Parameters<AlertList>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .list_alert_rules(&p.account_id, p.limit, p.offset)
            .await;
        self.record_outcome("signoz_list_alert_rules", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_get_alert_rule",
        description = "Get one rule definition, condition and evaluation settings.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_alert_rule(
        &self,
        Parameters(p): Parameters<AlertId>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self.api.get_alert_rule(&p.account_id, &p.rule_id).await;
        self.record_outcome("signoz_get_alert_rule", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_list_triggered_alerts",
        description = "List currently triggered alert instances, not historical notification deliveries.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_triggered_alerts(
        &self,
        Parameters(p): Parameters<AccountSelector>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self.api.triggered_alerts(&p.account_id).await;
        self.record_outcome(
            "signoz_list_triggered_alerts",
            &p.account_id,
            started,
            &result,
        );
        provider_output(result)
    }

    #[tool(
        name = "signoz_get_alert_history",
        description = "Read alert state transitions over a bounded time window; repeat filters with the returned cursor. Not delivery history.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_alert_history(
        &self,
        Parameters(p): Parameters<AlertHistory>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .alert_history(
                &p.account_id,
                HistoryWindow {
                    id: &p.rule_id,
                    start: p.start_ms,
                    end: p.end_ms,
                    limit: p.limit,
                    cursor: &p.cursor,
                },
            )
            .await;
        self.record_outcome("signoz_get_alert_history", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_list_notification_channels",
        description = "List safe notification channel metadata; never returns channel credentials or configuration.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_notification_channels(
        &self,
        Parameters(p): Parameters<AlertList>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .notification_channels(&p.account_id, p.limit, p.offset)
            .await;
        self.record_outcome(
            "signoz_list_notification_channels",
            &p.account_id,
            started,
            &result,
        );
        provider_output(result)
    }

    #[tool(
        name = "signoz_preview_alert",
        description = "Read-only query preview for alert expressions. Does not create rules, evaluate threshold state or send notifications.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn preview_alert(
        &self,
        Parameters(p): Parameters<AlertPreview>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .preview_alert(&p.account_id, &p.rule, p.start_ms, p.end_ms)
            .await;
        self.record_outcome("signoz_preview_alert", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_create_alert",
        description = "Create a disabled rule only, with explicit confirmation and owner-managed account write permission. Enable separately after preview.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn create_alert(
        &self,
        Parameters(p): Parameters<AlertCreate>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .create_alert(&p.account_id, &p.rule, p.confirm)
            .await;
        self.record_outcome("signoz_create_alert", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_update_alert",
        description = "Patch selected rule fields with expected updatedAt/updateAt from a fresh read. Requires confirm and write permission. No automatic replay.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn update_alert(
        &self,
        Parameters(p): Parameters<AlertPatch>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .patch_alert(
                &p.account_id,
                RuleSelection {
                    id: &p.rule_id,
                    revision: &p.expected_updated_at,
                    confirm: p.confirm,
                },
                &p.patch,
            )
            .await;
        self.record_outcome("signoz_update_alert", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_set_alert_enabled",
        description = "Enable or disable exactly one rule with expected revision, explicit confirmation and account write permission.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn set_alert_enabled(
        &self,
        Parameters(p): Parameters<AlertEnable>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .set_alert_enabled(
                &p.account_id,
                RuleSelection {
                    id: &p.rule_id,
                    revision: &p.expected_updated_at,
                    confirm: p.confirm,
                },
                p.enabled,
            )
            .await;
        self.record_outcome("signoz_set_alert_enabled", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_delete_alert",
        description = "Permanently delete the explicitly selected rule. Requires fresh revision, confirmation and account write permission.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn delete_alert(
        &self,
        Parameters(p): Parameters<AlertDelete>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .delete_alert(
                &p.account_id,
                RuleSelection {
                    id: &p.rule_id,
                    revision: &p.expected_updated_at,
                    confirm: p.confirm,
                },
            )
            .await;
        self.record_outcome("signoz_delete_alert", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_test_alert_notification",
        description = "Send an actual test notification to one exact channel display name. Requires separate delivery permission, confirmation, fresh rule revision and one-use UUIDv4 request ID. Not a dry-run.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn test_alert_notification(
        &self,
        Parameters(p): Parameters<AlertTest>,
    ) -> Result<CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .api
            .test_alert_notification(&p.account_id, p.request())
            .await;
        self.record_outcome(
            "signoz_test_alert_notification",
            &p.account_id,
            started,
            &result,
        );
        provider_output(result)
    }
}

async fn signoz_help<D: AccountDirectory + 'static>(
    hand: &SigNozHand<D>,
    args: serde_json::Map<String, Value>,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
) -> Result<Value, rmcp::ErrorData> {
    unified_help::resolve_with_user(
        unified_help::Guide {
            uri: "skill://signoz/SKILL.md",
            markdown: include_str!("../README.md"),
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
impl<D: AccountDirectory + 'static> ServerHandler for SigNozHand<D> {
    async fn list_resources(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://signoz/SKILL.md",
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
            uri: "skill://signoz/SKILL.md",
            markdown: include_str!("../README.md"),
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
                signoz_help(self, request.arguments.unwrap_or_default(), &context).await?;
            return Ok(rmcp::model::CallToolResponse::Complete(
                rmcp::model::CallToolResult::structured(response),
            ));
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
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().build())
            .with_server_info(Implementation::new("signoz", env!("CARGO_PKG_VERSION")))
            .with_instructions("Call get_help({}) for SigNoz guidance. Select an explicit account_id. Alert mutations require owner-managed permission and confirmation; delivery tests send real notifications.")
    }
}

fn router<D: AccountDirectory + 'static>(
    server: SigNozHand<D>,
    settings: PrivateMcpSettings,
    environment: String,
) -> Router {
    // Provider-specific internal diagnostics are secret-safe. MCP transport and
    // readiness/identity routes belong to the shared runtime.
    let otel_enabled = server.telemetry.enabled();
    private_mcp_router(
        server,
        ServiceIdentity::new("signoz", "SigNoz", "observability")
            .expect("static SigNoz identity is valid"),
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

fn telemetry_config() -> anyhow::Result<TelemetryConfig> {
    let metric_interval = env::var("OTEL_METRIC_EXPORT_INTERVAL_MS")
        .ok()
        .map(|value| value.parse::<u64>())
        .transpose()?
        .unwrap_or(30_000);
    Ok(TelemetryConfig {
        endpoint: env::var("OTEL_ENDPOINT").unwrap_or_default(),
        bearer_token: env::var("OTEL_BEARER_TOKEN").unwrap_or_default(),
        environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
        service_name: env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "briareus-signoz".into()),
        scope: "signoz".into(),
        namespace: env::var("OTEL_NAMESPACE").unwrap_or_else(|_| "briareus".into()),
        metric_interval: std::time::Duration::from_millis(metric_interval),
    })
}

async fn owner_api() -> anyhow::Result<(SigNozApi<ProviderAccountStore>, Router)> {
    let token = env::var("BRIAREUS_SERVICE_TOKEN").unwrap_or_default();
    let directory = ProviderAccountStore::from_env(ProviderHand::Signoz).await?;
    let management = provider_accounts_router(directory.clone(), &token)?;
    let capacity = env::var("RUST_PROVIDER_HTTP_CACHE_ENTRIES").ok();
    let entries = configured_http_cache_capacity(capacity.as_deref())?;
    let api = SigNozApi::with_http_cache_capacity(directory.clone(), entries)
        .with_owner_policy(directory);
    Ok((api, management))
}

async fn attach_signoz_guidance(
    server: &mut SigNozHand<ProviderAccountStore>,
    token: &str,
) -> anyhow::Result<Option<briareus_guidance::admin::GuidanceAdmin>> {
    let guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        "signoz_hand",
        &token,
        "Call get_help for SigNoz guidance.",
        include_str!("../README.md"),
        server.guidance_tools(),
    )
    .await?;
    if let Some(admin) = &guidance {
        let authority = Authority::new(
            &token,
            &env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
            "signoz",
        )
        .ok_or_else(|| anyhow::anyhow!("SigNoz guidance authority unavailable"))?;
        server.user_guidance = Some((admin.repository.clone(), authority));
    }
    Ok(guidance)
}

fn signoz_router(
    server: SigNozHand<ProviderAccountStore>,
    management: Router,
    guidance: Option<briareus_guidance::admin::GuidanceAdmin>,
) -> Router {
    let settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    let environment = env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default();
    {
        let app = router(server, settings, environment).merge(management);
        if let Some(admin) = guidance {
            app.merge(admin.router("/internal/signoz/v1/guidance"))
        } else {
            app
        }
    }
}

async fn owner_router() -> anyhow::Result<(Router, Telemetry)> {
    let (api, management) = owner_api().await?;
    // The blocking OTLP exporter owns a nested runtime, not a Tokio worker.
    let config = telemetry_config()?;
    let telemetry = tokio::task::spawn_blocking(move || Telemetry::start(config)).await??;
    let mut server = SigNozHand::new(api, telemetry.clone());
    let token = env::var("BRIAREUS_SERVICE_TOKEN").unwrap_or_default();
    let guidance = attach_signoz_guidance(&mut server, &token).await?;
    Ok((signoz_router(server, management, guidance), telemetry))
}

fn listen_address() -> anyhow::Result<SocketAddr> {
    let port = env::var("PORT")
        .ok()
        .map(|value| value.parse::<u16>())
        .transpose()?
        .unwrap_or(DEFAULT_PORT);
    // Loopback default; an isolated container may explicitly bind privately.
    let host = env::var("BIND_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    Ok(SocketAddr::new(host.parse::<IpAddr>()?, port))
}

fn discovery_config() -> DiscoveryConfig {
    DiscoveryConfig {
        enabled: matches!(
            env::var("RUST_MCP_DISCOVERY_ENABLED").as_deref(),
            Ok("true")
        ),
        valkey_url: env::var("VALKEY_URL").unwrap_or_else(|_| "redis://valkey:6379/0".into()),
        username: env::var("VALKEY_USERNAME").unwrap_or_else(|_| "default".into()),
        password: env::var("VALKEY_PASSWORD").unwrap_or_default(),
        namespace: env::var("VALKEY_NAMESPACE").unwrap_or_else(|_| "briareus:v1".into()),
        environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
    }
}

fn configured_discovery() -> anyhow::Result<Option<DiscoveryRegistry>> {
    let identity = ServiceIdentity::new("signoz", "SigNoz", "observability")?;
    let instance = Uuid::new_v4().simple().to_string();
    Ok(DiscoveryRegistry::new(
        discovery_config(),
        &identity,
        &instance,
    )?)
}

async fn serve_app(app: Router, address: SocketAddr, telemetry: Telemetry) -> anyhow::Result<()> {
    let discovery = configured_discovery()?;
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    let _ = stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
    Ok(())
}

pub async fn run() -> anyhow::Result<()> {
    let (app, telemetry) = owner_router().await?;
    let address = listen_address()?;
    serve_app(app, address, telemetry).await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut term) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = term.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use briareus_hand_core::ResolvedAccount;

    struct OfflineDirectory;
    impl AccountDirectory for OfflineDirectory {
        fn provider(&self) -> &str {
            "signoz"
        }
        async fn sources(&self) -> Result<Value, HandError> {
            Err(HandError::AccountUnavailable)
        }
        async fn resolve(&self, _: &str) -> Result<ResolvedAccount, HandError> {
            Err(HandError::AccountUnavailable)
        }
    }
    use serde_json::json;

    fn sse_json(body: &str) -> Value {
        if let Ok(value) = serde_json::from_str::<Value>(body) {
            return value;
        }
        body.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .find_map(|content| serde_json::from_str(content).ok())
            .expect("MCP SSE response contains JSON")
    }

    const EXPECTED_TOOLS: &[&str] = &[
        "signoz_sources",
        "signoz_connection",
        "signoz_search_logs",
        "signoz_search_traces",
        "signoz_query_telemetry",
        "signoz_list_services",
        "signoz_field_keys",
        "signoz_field_values",
        "signoz_list_alert_rules",
        "signoz_get_alert_rule",
        "signoz_list_triggered_alerts",
        "signoz_get_alert_history",
        "signoz_list_notification_channels",
        "signoz_preview_alert",
        "signoz_create_alert",
        "signoz_update_alert",
        "signoz_set_alert_enabled",
        "signoz_delete_alert",
        "signoz_test_alert_notification",
    ];

    fn fixture_telemetry() -> Telemetry {
        Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "briareus-signoz-test".into(),
            scope: "signoz".into(),
            namespace: "briareus".into(),
            metric_interval: std::time::Duration::from_secs(1),
        })
        .unwrap()
    }

    async fn fixture_mcp_server() -> (String, tokio::task::JoinHandle<()>) {
        let api = SigNozApi::with_http_cache_capacity(OfflineDirectory, 32);
        let server = SigNozHand::new(api, fixture_telemetry());
        let settings = PrivateMcpSettings::from_csv(Some("127.0.0.1:*"), None);
        let app = router(server, settings, "test".into());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (base, task)
    }

    fn session_post(
        client: &reqwest::Client,
        url: &str,
        session: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let request = client
            .post(url)
            .header("Accept", "application/json, text/event-stream");
        match session {
            Some(session) => request.header("Mcp-Session-Id", session),
            None => request,
        }
    }

    async fn check_monitoring(client: &reqwest::Client, base: &str) {
        let monitoring: Value = client
            .get(format!("{base}/health/observability"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(monitoring["enabled"], false);
        assert_eq!(monitoring["otel_enabled"], false);
        assert_eq!(monitoring["accepted_events"], 0);
        assert_eq!(monitoring["failed_batches"], 0);
    }

    fn initialization_request() -> Value {
        json!({
            "jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26","capabilities":{},
                "clientInfo":{"name":"test","version":"1"}}
        })
    }

    async fn initialize_session(client: &reqwest::Client, url: &str) -> Option<String> {
        let response = session_post(client, url, None)
            .json(&initialization_request())
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        let session = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let info = sse_json(&response.text().await.unwrap());
        assert_eq!(info["result"]["serverInfo"]["name"], "signoz");
        session
    }

    async fn check_tool_catalog(client: &reqwest::Client, url: &str, session: Option<&str>) {
        let request = json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}});
        let response = session_post(client, url, session)
            .json(&request)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        let listing = sse_json(&response.text().await.unwrap());
        let tools = listing["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), EXPECTED_TOOLS.len());
        for name in EXPECTED_TOOLS {
            assert!(tools.iter().any(|tool| tool["name"] == *name), "{name}");
        }
    }

    async fn check_invalid_search(client: &reqwest::Client, url: &str, session: Option<&str>) {
        let request = json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
        "params":{"name":"signoz_search_logs","arguments":{
            "account_id":"dev","start_ms":0,"end_ms":1
        }}});
        let response = session_post(client, url, session)
            .json(&request)
            .send()
            .await
            .unwrap();
        let error = sse_json(&response.text().await.unwrap());
        assert_eq!(error["result"]["isError"], true);
    }

    #[tokio::test]
    async fn streamable_http_preserves_telemetry_and_exposes_alert_tools() {
        let (base, server) = fixture_mcp_server().await;
        let client = reqwest::Client::new();
        check_monitoring(&client, &base).await;
        let url = format!("{base}/mcp");
        let session = initialize_session(&client, &url).await;
        check_tool_catalog(&client, &url, session.as_deref()).await;
        check_invalid_search(&client, &url, session.as_deref()).await;
        server.abort();
    }

    #[test]
    fn client_pool_capacity_is_configurable_and_bounded() {
        assert_eq!(configured_http_cache_capacity(None).unwrap(), 32);
        assert_eq!(configured_http_cache_capacity(Some("0")).unwrap(), 0);
        assert_eq!(configured_http_cache_capacity(Some("256")).unwrap(), 256);
        for invalid in ["", "-1", "257", "unbounded"] {
            assert!(configured_http_cache_capacity(Some(invalid)).is_err());
        }
    }

    #[test]
    fn optional_fields_match_python_defaults() {
        let query: LogSearch = serde_json::from_value(json!({
            "account_id":"alias","start_ms":100,"end_ms":200
        }))
        .unwrap();
        assert_eq!(query.limit, 100);
        assert_eq!(query.offset, 0);
        assert_eq!(query.filter_expression, "");
    }
}
