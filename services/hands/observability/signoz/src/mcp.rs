//! MCP transport surface. Keep SigNoz semantics in signoz.rs and the
//! reusable Hand contracts in shared/hand-core.
use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Instant,
};

use axum::{Router, routing::get};
use briareus_hand_core::{
    AuditReporter, AuditReporterConfig, DiscoveryConfig, DiscoveryRegistry, HandError,
    PanelAccountDirectory, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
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

use crate::signoz::SigNozApi;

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

fn audit_config(
    enabled: Option<&str>,
    capacity: Option<&str>,
) -> anyhow::Result<AuditReporterConfig> {
    let enabled = match enabled.map(str::trim) {
        None | Some("false" | "0") => false,
        Some("true" | "1") => true,
        _ => anyhow::bail!("RUST_MCP_AUDIT_ENABLED must be true or false"),
    };
    let queue_capacity = capacity.map(str::parse::<usize>).transpose()?.unwrap_or(64);
    Ok(AuditReporterConfig {
        enabled,
        queue_capacity,
    }
    .validate()?)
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

#[derive(Clone)]
pub struct SigNozHand {
    api: Arc<SigNozApi<PanelAccountDirectory>>,
    audit: AuditReporter,
    telemetry: Telemetry,
    tool_router: ToolRouter<Self>,
}

#[tool_router(router = tool_router)]
impl SigNozHand {
    fn new(
        api: SigNozApi<PanelAccountDirectory>,
        audit: AuditReporter,
        telemetry: Telemetry,
    ) -> Self {
        let mut tool_router = Self::tool_router();
        // The public contract has two object tools and six JsonValue tools.
        // Match its tools/list output schemas, not only the payload bodies:
        // consumers use x-fastmcp-wrap-result when decoding structuredContent.
        let object_schema = Arc::new(serde_json::Map::from_iter([
            ("additionalProperties".into(), json!({})),
            ("type".into(), json!("object")),
        ]));
        let wrapped_schema = Arc::new(serde_json::Map::from_iter([
            ("properties".into(), json!({"result": {}})),
            ("required".into(), json!(["result"])),
            ("type".into(), json!("object")),
            ("x-fastmcp-wrap-result".into(), json!(true)),
        ]));
        for name in ["signoz_sources", "signoz_connection"] {
            tool_router
                .map
                .get_mut(name)
                .expect("registered SigNoz tool")
                .attr
                .output_schema = Some(Arc::clone(&object_schema));
        }
        for name in [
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
        ] {
            tool_router
                .map
                .get_mut(name)
                .expect("registered SigNoz tool")
                .attr
                .output_schema = Some(Arc::clone(&wrapped_schema));
        }
        Self {
            api: Arc::new(api),
            audit,
            telemetry,
            tool_router,
        }
    }

    fn audit_outcome(
        &self,
        tool: &'static str,
        account: &str,
        started: Instant,
        result: &Result<Value, HandError>,
    ) {
        self.telemetry
            .record_outcome("signoz", tool, started, result.as_ref().map(|_| ()));
        self.audit
            .record_outcome("signoz", tool, account, started, result);
    }

    #[tool(
        name = "signoz_sources",
        description = "List configured SigNoz sources without exposing credentials.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn sources(&self) -> Result<Json<Value>, String> {
        let started = Instant::now();
        let result = self.api.sources().await;
        self.audit_outcome("signoz_sources", "", started, &result);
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
        self.audit_outcome("signoz_connection", &p.account_id, started, &result);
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
                p.start_ms,
                p.end_ms,
                &p.filter_expression,
                p.limit,
                p.offset,
            )
            .await;
        self.audit_outcome("signoz_search_logs", &p.account_id, started, &result);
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
                p.start_ms,
                p.end_ms,
                &p.filter_expression,
                p.limit,
                p.offset,
            )
            .await;
        self.audit_outcome("signoz_search_traces", &p.account_id, started, &result);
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
        self.audit_outcome("signoz_query_telemetry", &p.account_id, started, &result);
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
        self.audit_outcome("signoz_list_services", &p.account_id, started, &result);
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
            .field_keys(&p.account_id, &p.signal, &p.search_text, &p.metric_name)
            .await;
        self.audit_outcome("signoz_field_keys", &p.account_id, started, &result);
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
                &p.signal,
                &p.name,
                &p.search_text,
                &p.metric_name,
            )
            .await;
        self.audit_outcome("signoz_field_values", &p.account_id, started, &result);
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
        self.audit_outcome("signoz_list_alert_rules", &p.account_id, started, &result);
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
        self.audit_outcome("signoz_get_alert_rule", &p.account_id, started, &result);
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
        self.audit_outcome(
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
                &p.rule_id,
                p.start_ms,
                p.end_ms,
                p.limit,
                &p.cursor,
            )
            .await;
        self.audit_outcome("signoz_get_alert_history", &p.account_id, started, &result);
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
        self.audit_outcome(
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
        self.audit_outcome("signoz_preview_alert", &p.account_id, started, &result);
        provider_output(result)
    }

    #[tool(
        name = "signoz_create_alert",
        description = "Create a disabled rule only, with explicit confirmation and Control Panel account write permission. Enable separately after preview.",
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
        self.audit_outcome("signoz_create_alert", &p.account_id, started, &result);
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
                &p.rule_id,
                &p.expected_updated_at,
                &p.patch,
                p.confirm,
            )
            .await;
        self.audit_outcome("signoz_update_alert", &p.account_id, started, &result);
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
                &p.rule_id,
                &p.expected_updated_at,
                p.enabled,
                p.confirm,
            )
            .await;
        self.audit_outcome("signoz_set_alert_enabled", &p.account_id, started, &result);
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
            .delete_alert(&p.account_id, &p.rule_id, &p.expected_updated_at, p.confirm)
            .await;
        self.audit_outcome("signoz_delete_alert", &p.account_id, started, &result);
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
            .test_alert_notification(
                &p.account_id,
                &p.rule_id,
                &p.expected_updated_at,
                &p.channel,
                &p.request_id,
                p.confirm,
            )
            .await;
        self.audit_outcome(
            "signoz_test_alert_notification",
            &p.account_id,
            started,
            &result,
        );
        provider_output(result)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for SigNozHand {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("signoz", env!("CARGO_PKG_VERSION")))
            .with_instructions("SigNoz Hand; select an explicit account_id. Alert mutations require Control Panel policy and confirmation; delivery tests send real notifications.")
    }
}

fn router(server: SigNozHand, settings: PrivateMcpSettings, environment: String) -> Router {
    // Provider-specific internal diagnostics are secret-safe. MCP transport and
    // readiness/identity routes belong to the shared runtime.
    let audit = server.audit.clone();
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
        get(move || {
            let audit = audit.clone();
            async move {
                let mut status = serde_json::to_value(audit.status())
                    .expect("safe operational status serializes");
                status["otel_enabled"] = json!(otel_enabled);
                axum::Json(status)
            }
        }),
    )
}

pub async fn run() -> anyhow::Result<()> {
    // Intentionally no fallback to guest privileges or a baked-in service token.
    let panel_url =
        env::var("CONTROL_PANEL_URL").unwrap_or_else(|_| "http://control-panel-api:8000".into());
    let token = env::var("BRIAREUS_SERVICE_TOKEN").unwrap_or_default();
    let directory = PanelAccountDirectory::new(&panel_url, &token, "signoz")?;
    // Reuse provider HTTP connection pools only after every account lookup;
    // zero disables pooling. Bounded to avoid uncontrolled per-account memory.
    let configured_capacity = env::var("RUST_PROVIDER_HTTP_CACHE_ENTRIES").ok();
    let cache_entries = configured_http_cache_capacity(configured_capacity.as_deref())?;
    let api = SigNozApi::with_http_cache_capacity(directory, cache_entries)
        .with_policy(&panel_url, &token)?;
    let audit_enabled = env::var("RUST_MCP_AUDIT_ENABLED").ok();
    let audit_capacity = env::var("RUST_MCP_AUDIT_QUEUE_ENTRIES").ok();
    let config = audit_config(audit_enabled.as_deref(), audit_capacity.as_deref())?;
    let audit = AuditReporter::start(&panel_url, &token, config)?;
    let telemetry_config = TelemetryConfig {
        endpoint: env::var("OTEL_ENDPOINT").unwrap_or_default(),
        bearer_token: env::var("OTEL_BEARER_TOKEN").unwrap_or_default(),
        environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
        service_name: env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "briareus-signoz".into()),
        scope: "signoz".into(),
        namespace: env::var("OTEL_NAMESPACE").unwrap_or_else(|_| "briareus".into()),
        metric_interval: std::time::Duration::from_millis(
            env::var("OTEL_METRIC_EXPORT_INTERVAL_MS")
                .ok()
                .map(|v| v.parse())
                .transpose()?
                .unwrap_or(30_000),
        ),
    };
    // The official OTLP blocking HTTP exporter owns a nested runtime.
    // Initialize it off Tokio worker threads to avoid a blocking-runtime drop panic.
    let telemetry =
        tokio::task::spawn_blocking(move || Telemetry::start(telemetry_config)).await??;
    let server = SigNozHand::new(api, audit.clone(), telemetry.clone());

    let port = env::var("PORT")
        .ok()
        .map(|value| value.parse::<u16>())
        .transpose()?
        .unwrap_or(DEFAULT_PORT);
    // A private loopback listener is the safe local default. An isolated
    // container may opt into its private network interface explicitly.
    let bind_host = env::var("BIND_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let listen = SocketAddr::new(bind_host.parse::<IpAddr>()?, port);
    let settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    let app = router(
        server,
        settings,
        env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
    );
    let discovery_enabled = matches!(
        env::var("RUST_MCP_DISCOVERY_ENABLED").as_deref(),
        Ok("true")
    );
    let discovery = DiscoveryRegistry::new(
        DiscoveryConfig {
            enabled: discovery_enabled,
            valkey_url: env::var("VALKEY_URL").unwrap_or_else(|_| "redis://valkey:6379/0".into()),
            username: env::var("VALKEY_USERNAME").unwrap_or_else(|_| "default".into()),
            password: env::var("VALKEY_PASSWORD").unwrap_or_default(),
            namespace: env::var("VALKEY_NAMESPACE").unwrap_or_else(|_| "briareus:v1".into()),
            environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
        },
        &ServiceIdentity::new("signoz", "SigNoz", "observability")?,
        &Uuid::new_v4().simple().to_string(),
    )?;
    let (discovery_stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        // Fail closed: never claim Gateway readiness before this actual lease exists.
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    let listener = tokio::net::TcpListener::bind(listen).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    let _ = discovery_stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    if !audit.flush(std::time::Duration::from_secs(3)).await {
        eprintln!("Rust Hand audit shutdown flush incomplete");
    }
    // SDK shutdown contains blocking exporter waits. Do not block Tokio threads.
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
    Ok(())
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

    #[test]
    fn audit_configuration_is_bounded_and_opt_in() {
        assert!(!audit_config(None, None).unwrap().enabled);
        assert_eq!(
            audit_config(Some("true"), Some("8"))
                .unwrap()
                .queue_capacity,
            8
        );
        for invalid in [Some("yes"), Some("invalid"), Some("")] {
            assert!(audit_config(invalid, None).is_err());
        }
        for invalid in [Some("0"), Some("257"), Some("not-an-integer")] {
            assert!(audit_config(Some("true"), invalid).is_err());
        }
    }

    #[tokio::test]
    async fn streamable_http_preserves_telemetry_and_exposes_alert_tools() {
        let directory =
            PanelAccountDirectory::new("http://127.0.0.1:1", "fake-service-token", "signoz")
                .unwrap();
        let audit = AuditReporter::start(
            "http://127.0.0.1:1",
            "synthetic-service-token",
            AuditReporterConfig::default(),
        )
        .unwrap();
        let telemetry = Telemetry::start(TelemetryConfig {
            endpoint: String::new(),
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "briareus-signoz-test".into(),
            scope: "signoz".into(),
            namespace: "briareus".into(),
            metric_interval: std::time::Duration::from_secs(1),
        })
        .unwrap();
        let server = SigNozHand::new(
            SigNozApi::with_http_cache_capacity(directory, 32),
            audit,
            telemetry,
        );
        let app = router(
            server,
            PrivateMcpSettings::from_csv(Some("127.0.0.1:*"), None),
            "test".into(),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();
        let monitoring: Value = client
            .get(format!("http://{address}/health/observability"))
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
        let url = format!("http://{address}/mcp");
        let initialize = client
            .post(&url)
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc":"2.0", "id":1,"method":"initialize",
                "params":{"protocolVersion":"2025-03-26","capabilities":{},
                    "clientInfo":{"name":"test","version":"1"}}
            }))
            .send()
            .await
            .unwrap();
        assert!(initialize.status().is_success());
        let session = initialize
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let info = sse_json(&initialize.text().await.unwrap());
        assert_eq!(info["result"]["serverInfo"]["name"], "signoz");

        let mut tools_request = client
            .post(&url)
            .header("Accept", "application/json, text/event-stream");
        if let Some(session) = session.as_deref() {
            tools_request = tools_request.header("Mcp-Session-Id", session);
        }
        let tools = tools_request
            .json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}))
            .send()
            .await
            .unwrap();
        assert!(tools.status().is_success());
        let listing = sse_json(&tools.text().await.unwrap());
        let names = listing["result"]["tools"].as_array().unwrap();
        assert_eq!(names.len(), 19);
        for name in [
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
        ] {
            assert!(names.iter().any(|tool| tool["name"] == name), "{name}");
        }

        // Argument validation must occur before credential resolution and must
        // surface as an MCP tool error, not as a dropped transport connection.
        let mut invalid_request = client
            .post(&url)
            .header("Accept", "application/json, text/event-stream");
        if let Some(session) = session.as_deref() {
            invalid_request = invalid_request.header("Mcp-Session-Id", session);
        }
        let invalid = invalid_request
            .json(&json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"signoz_search_logs","arguments":{
                "account_id":"dev","start_ms":0,"end_ms":1
            }}}))
            .send()
            .await
            .unwrap();
        let error = sse_json(&invalid.text().await.unwrap());
        assert_eq!(error["result"]["isError"], true);
        task.abort();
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
