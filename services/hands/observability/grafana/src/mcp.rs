//! MCP transport surface. Keep Grafana semantics in grafana.rs and the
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
    DiscoveryConfig, DiscoveryRegistry, HandError, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_provider_accounts::{ProviderAccountStore, ProviderHand, provider_accounts_router};
use rmcp::{
    Json, ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use serde_json::{Value, json};
use tokio::sync::watch;
use uuid::Uuid;

use crate::admin::{
    OrgUsers, Plugin, ResourceDescription, ResourcePermissions, Role, Roles, TeamRoles, Teams,
    UserRoles,
};
use crate::agento11y::AgentRead;
use crate::alerting::{
    RoutingRead, RoutingWrite, RulesRead, RulesWrite, SilencesRead, SilencesWrite,
};
use crate::cloud::{
    CloudLoggingDiscovery, CloudLoggingQuery, CloudWatchDiscovery, CloudWatchQuery,
};
use crate::cloud_extra::{AzureGraph, AzureLogs, AzureMetrics, QuickwitQuery, XRayGet, XRaySearch};
use crate::datasource_config::{CreateDatasource, UpdateDatasource};
use crate::datasources::{DatasourceGet, DatasourceHealth, DatasourceList};
use crate::dbo11y::DboParams;
use crate::grafana::GrafanaApi;
use crate::graphite::{GraphiteMetrics, GraphiteQuery, GraphiteTags};
use crate::helpers::{Alloy, Assertions, Examples, RunPanel};
use crate::navigation::Deeplink;
use crate::notebooks::{
    NotebookCreate, NotebookDelete, NotebookGet, NotebookList, NotebookSearch, NotebookUpdate,
    ProvisioningFile,
};
use crate::notifications::{ReceiverTest, TemplatePreview, TemplateRead, TemplateWrite};
use crate::profiling::{PyroDiscovery, PyroQuery};
use crate::queries::{LokiQuery, LokiStats, PrometheusQuery};
use crate::special::{Histogram, TraceDocs};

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

use crate::dashboard::{DashboardEdit, DashboardProperty};
use crate::grafana::{AccountSelector, FolderWrite, Search, Uid};
use crate::upstream::{
    AnnotationCreate, AnnotationDelete, AnnotationSearch, AnnotationTags, AnnotationUpdate,
    DashboardVersion, DatasourceSelector, FolderSearch, LabelValues, MetricMetadata, PanelQueries,
    SnapshotCreate, SnapshotDelete, SnapshotKey, Snapshots, TempoAttributes, TempoMetrics,
    TempoSearch, TempoTrace, TempoValues, Versions,
};

// The same Ask-mode eligibility drives the Apps resource list and resource
// reads. Keep it independent of the client's discovery cache.
fn has_approvable_writes(policy: &crate::policy::Policy) -> bool {
    briareus_grafana_policy::catalog()
        .iter()
        .any(|rule| policy.can_request_approval(&rule.name))
}

#[derive(serde::Serialize, schemars::JsonSchema)]
struct OutputEnvelope {
    result: Value,
}

fn output(result: Result<Value, HandError>) -> Result<Json<OutputEnvelope>, String> {
    result
        .map(|value| Json(OutputEnvelope { result: value }))
        .map_err(|error| error.to_string())
}

#[derive(Clone)]
pub struct GrafanaHand {
    api: Arc<GrafanaApi<ProviderAccountStore>>,
    telemetry: Telemetry,
    tool_router: ToolRouter<Self>,
    policy: crate::policy_store::PolicyStore,
    consent: crate::consent::ConsentChallenges,
    user_guidance: Option<(GuidanceRepository, Authority)>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WidgetDecision {
    Approve,
    Decline,
}

fn widget_decision(request: &rmcp::model::CallToolRequestParams) -> Option<(&str, WidgetDecision)> {
    let args = request.arguments.as_ref().filter(|args| args.len() == 2)?;
    let nonce = args.get("nonce")?.as_str()?;
    let decision = match args.get("decision")?.as_str()? {
        "approve" => WidgetDecision::Approve,
        "decline" => WidgetDecision::Decline,
        _ => return None,
    };
    Some((nonce, decision))
}

fn approval_denial(
    message: &'static str,
) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
    Ok(rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(message)]).into())
}

fn policy_unavailable() -> rmcp::ErrorData {
    rmcp::ErrorData::internal_error("Grafana tool policy unavailable", None)
}

fn resource_unavailable(message: &'static str) -> rmcp::ErrorData {
    rmcp::ErrorData::resource_not_found(message, None)
}

fn annotate_approval_tools(
    policy: &briareus_grafana_policy::Policy,
    tools: &mut Vec<rmcp::model::Tool>,
) {
    let mut approvable = false;
    for tool in tools.iter_mut() {
        if policy.can_request_approval(tool.name.as_ref()) {
            approvable = true;
            let metadata = tool.meta.get_or_insert_with(Default::default);
            metadata.0.extend(crate::approval::tool_meta().0);
        }
    }
    if approvable {
        tools.push(crate::approval::finish_tool());
    }
}

fn catalog_projection(
    tools: Vec<rmcp::model::Tool>,
    policy: &briareus_grafana_policy::Policy,
    apps: bool,
) -> rmcp::model::ListToolsResult {
    let mut published: Vec<_> = tools
        .into_iter()
        .filter(|tool| policy.publishes_name(tool.name.as_ref()))
        .collect();
    if apps {
        annotate_approval_tools(policy, &mut published);
    }
    rmcp::model::ListToolsResult {
        tools: published,
        ..Default::default()
    }
}

fn approval_presentation(
    policy: &briareus_grafana_policy::Policy,
) -> crate::consent::ApprovalPresentation {
    if policy.inline_approval_enabled {
        crate::consent::ApprovalPresentation::PreferApp
    } else {
        crate::consent::ApprovalPresentation::PreferForm
    }
}

fn inline_approval_response(
    policy: &briareus_grafana_policy::Policy,
    request: &rmcp::model::CallToolRequestParams,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
) -> Option<rmcp::model::CallToolResponse> {
    if !policy.inline_approval_enabled || crate::consent::ConsentChallenges::supports_apps(context)
    {
        return None;
    }
    Some(crate::consent::inline_proposal(
        request,
        policy.revision,
        policy.inline_approval_minutes,
    ))
}

fn notebook_pdf_result(bytes: impl AsRef<[u8]>) -> rmcp::model::CallToolResult {
    use base64::Engine;
    let resource = rmcp::model::ResourceContents::blob(
        base64::engine::general_purpose::STANDARD.encode(bytes),
        format!("grafana-render://{}/notebook.pdf", Uuid::new_v4()),
    )
    .with_mime_type("application/pdf");
    rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::resource(resource)])
}

fn rendered_app_result(value: Value) -> rmcp::model::CallToolResult {
    let mut response = rmcp::model::CallToolResult::structured(value);
    response.content = vec![rmcp::model::ContentBlock::text(
        "Query result delivered to the Grafana App. Rendering is performed by the host.",
    )];
    response
}

#[tool_router(router = tool_router)]
impl GrafanaHand {
    fn new(
        api: GrafanaApi<ProviderAccountStore>,
        telemetry: Telemetry,
        policy: crate::policy_store::PolicyStore,
    ) -> Result<Self, HandError> {
        let tool_router = Self::tool_router();
        crate::policy::validate_inventory(&tool_router.list_all())?;
        Ok(Self {
            api: Arc::new(api),
            telemetry,
            tool_router,
            policy,
            consent: Default::default(),
            user_guidance: None,
        })
    }

    async fn execute<T>(
        &self,
        tool: &str,
        _account: &str,
        started: Instant,
        future: impl std::future::Future<Output = Result<T, HandError>>,
    ) -> Result<T, HandError> {
        self.telemetry
            .instrument_tool("grafana", tool, started, future)
            .await
    }

    fn record_rejection(&self, tool: &str, _account: &str, started: Instant, error: HandError) {
        let result: Result<(), HandError> = Err(error);
        self.telemetry
            .record_outcome("grafana", tool, started, result.as_ref().map(|_| ()));
    }

    async fn recheck_approval_policy(
        &self,
        revision: i32,
        tool: &rmcp::model::Tool,
    ) -> Result<(), &'static str> {
        let current = self
            .policy
            .read()
            .await
            .map_err(|_| "Grafana owner policy unavailable")?;
        if current.revision != revision || !current.can_request_approval(tool.name.as_ref()) {
            return Err("Grafana policy changed during approval; operation denied");
        }
        Ok(())
    }

    async fn map_consent_decision(
        &self,
        decision: crate::consent::Decision,
        revision: i32,
        tool: &rmcp::model::Tool,
    ) -> Result<Option<rmcp::model::CallToolResponse>, &'static str> {
        match decision {
            crate::consent::Decision::Pending(response) => Ok(Some(response)),
            crate::consent::Decision::Denied(reason) => Err(reason),
            crate::consent::Decision::Approved => {
                self.recheck_approval_policy(revision, tool).await?;
                Ok(None)
            }
        }
    }

    async fn approval_decision(
        &self,
        request: &rmcp::model::CallToolRequestParams,
        context: &rmcp::service::RequestContext<rmcp::RoleServer>,
        policy: &briareus_grafana_policy::Policy,
        tool: &rmcp::model::Tool,
    ) -> Result<Option<rmcp::model::CallToolResponse>, &'static str> {
        if let Some(response) = inline_approval_response(policy, request, context) {
            return Ok(Some(response));
        }
        let decision = self
            .consent
            .check(
                request,
                context,
                policy.revision,
                approval_presentation(policy),
            )
            .await;
        self.map_consent_decision(decision, policy.revision, tool)
            .await
    }

    async fn approval_card_resource(
        &self,
        context: &rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        if !crate::consent::ConsentChallenges::supports_apps(context) {
            return Err(resource_unavailable(
                "Grafana approval card requires MCP Apps support",
            ));
        }
        let policy = self.policy.read().await.map_err(|_| policy_unavailable())?;
        if !has_approvable_writes(&policy) {
            return Err(resource_unavailable("Grafana approval is disabled"));
        }
        Ok(rmcp::model::ReadResourceResult::new(vec![crate::approval::contents()]).into())
    }

    async fn grafana_app_resource(
        &self,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        let policy = self.policy.read().await.map_err(|_| policy_unavailable())?;
        if !policy.allows_name("grafana_render_grafana_app") {
            return Err(resource_unavailable("Grafana App is disabled"));
        }
        Ok(rmcp::model::ReadResourceResult::new(vec![crate::app::contents()]).into())
    }

    async fn policy_admission(
        &self,
        request: &rmcp::model::CallToolRequestParams,
        context: &rmcp::service::RequestContext<rmcp::RoleServer>,
        tool: &rmcp::model::Tool,
    ) -> Result<Option<rmcp::model::CallToolResponse>, &'static str> {
        let policy = self
            .policy
            .read()
            .await
            .map_err(|_| "Grafana owner policy unavailable")?;
        if crate::policy::allows_call(&policy, tool, request.arguments.as_ref()) {
            return Ok(None);
        }
        if !policy.can_request_approval(tool.name.as_ref()) {
            return Err(
                "Grafana tool disabled by the administrator. Enable the category or operation in Control Panel → Connections → Grafana.",
            );
        }
        self.approval_decision(request, context, &policy, tool)
            .await
    }

    async fn dispatch_approved_request(
        &self,
        original: rmcp::model::CallToolRequestParams,
        revision: i32,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let current = match self.policy.read().await {
            Ok(policy) => policy,
            Err(_) => return approval_denial("Grafana owner policy unavailable"),
        };
        if current.revision != revision || !current.can_request_approval(original.name.as_ref()) {
            return approval_denial("Grafana policy changed during approval; operation denied");
        }
        if self.tool_router.get(&original.name).is_none() {
            return approval_denial("Grafana operation no longer available");
        }
        // Dispatch the exact consumed request, never widget-supplied arguments.
        let call = rmcp::handler::server::tool::ToolCallContext::new(self, original, context);
        self.tool_router.call(call).await
    }

    fn denied_tool_result(
        &self,
        request: &rmcp::model::CallToolRequestParams,
        tool: &rmcp::model::Tool,
        started: Instant,
        message: &'static str,
    ) -> rmcp::model::CallToolResponse {
        let account = request
            .arguments
            .as_ref()
            .and_then(|args| args.get("account_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        self.record_rejection(
            tool.name.as_ref(),
            account,
            started,
            HandError::Invalid(message.to_owned()),
        );
        rmcp::model::CallToolResult::error(vec![rmcp::model::ContentBlock::text(message)]).into()
    }

    async fn finish_approval(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        if !crate::consent::ConsentChallenges::supports_apps(&context) {
            return approval_denial("Grafana approval card requires MCP Apps support");
        }
        let Some((nonce, decision)) = widget_decision(&request) else {
            return approval_denial("Invalid Grafana approval response");
        };
        // One-use capability is removed even on decline or a later failed preflight.
        let Some((original, revision)) = self.consent.consume_app(nonce).await else {
            return approval_denial("Grafana approval expired, changed, or already used");
        };
        if decision == WidgetDecision::Decline {
            return Ok(rmcp::model::CallToolResult::structured(
                json!({"status":"cancelled","executed":false}),
            )
            .into());
        }
        self.dispatch_approved_request(original, revision, context)
            .await
    }

    #[tool(
        name = "grafana_sources",
        description = "List configured Grafana accounts without credentials.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn sources(&self) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute("grafana_sources", "", started, self.api.sources())
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_connection",
        description = "Show safe metadata for the selected Grafana account.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn connection(
        &self,
        Parameters(p): Parameters<AccountSelector>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_connection",
                &p.account_id,
                started,
                self.api.connection(&p.account_id),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_search_dashboards",
        description = "Find dashboards and folders by title; page and limit bound the result.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_dashboards(
        &self,
        Parameters(p): Parameters<Search>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_search_dashboards",
                &p.account_id,
                started,
                self.api.search(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_datasources",
        description = "List safe datasource metadata; no datasource credentials or configuration.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_datasources(
        &self,
        Parameters(p): Parameters<DatasourceList>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_datasources",
                &p.account_id,
                started,
                self.api.datasources(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_datasource",
        description = "Get safe datasource metadata by UID.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_datasource(
        &self,
        Parameters(p): Parameters<DatasourceGet>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_datasource",
                &p.account_id,
                started,
                self.api.datasource(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_prometheus",
        description = "Execute PromQL with upstream time arguments and stepSeconds. Returns native Grafana frames.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn query_prometheus(
        &self,
        Parameters(p): Parameters<PrometheusQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_prometheus",
                &p.account_id,
                started,
                self.api.prometheus_query(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_loki_logs",
        description = "Execute LogQL with upstream time arguments and line limit. Returns native Grafana frames.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn query_loki(
        &self,
        Parameters(p): Parameters<LokiQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_loki_logs",
                &p.account_id,
                started,
                self.api.loki_query(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_alert_rules",
        description = "Read Grafana-managed alert rules visible to the account.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_alert_rules(
        &self,
        Parameters(p): Parameters<AccountSelector>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_alert_rules",
                &p.account_id,
                started,
                self.api
                    .get(&p.account_id, &["api", "v1", "provisioning", "alert-rules"]),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_update_dashboard",
        description = "Create or update classic or native v2 dashboards; full v2 replacement requires overwrite and expectedResourceVersion. JSONPath patches and confirmation are supported.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    async fn update_dashboard(
        &self,
        Parameters(p): Parameters<DashboardEdit>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_update_dashboard",
                &p.account_id,
                started,
                self.api.edit_dashboard(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_create_folder",
        description = "Create a folder with explicit confirmation.",
        annotations(read_only_hint = false, open_world_hint = true)
    )]
    async fn create_folder(
        &self,
        Parameters(p): Parameters<FolderWrite>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_create_folder",
                &p.account_id,
                started,
                self.api.create_folder(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_search_folders",
        description = "Search folders by title.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_folders(
        &self,
        Parameters(p): Parameters<FolderSearch>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_search_folders",
                &p.account_id,
                started,
                self.api.search_folders(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_dashboard_versions",
        description = "List saved dashboard version metadata.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_dashboard_versions(
        &self,
        Parameters(p): Parameters<Versions>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_dashboard_versions",
                &p.account_id,
                started,
                self.api.versions(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_dashboard_summary",
        description = "Read compact classic or native v2 dashboard summary.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_dashboard_summary(
        &self,
        Parameters(p): Parameters<Uid>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_dashboard_summary",
                &p.account_id,
                started,
                self.api.dashboard_summary(&p.account_id, &p.uid),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_dashboard_panel_queries",
        description = "Read classic or native v2 panel query targets and datasource references. Does not interpolate variables.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_dashboard_panel_queries(
        &self,
        Parameters(p): Parameters<PanelQueries>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_dashboard_panel_queries",
                &p.account_id,
                started,
                self.api.panel_queries(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_annotations",
        description = "Read annotations with time, tag, dashboard and alert filters.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_annotations(
        &self,
        Parameters(p): Parameters<AnnotationSearch>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_annotations",
                &p.account_id,
                started,
                self.api.annotations(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_annotation_tags",
        description = "Read annotation tags.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_annotation_tags(
        &self,
        Parameters(p): Parameters<AnnotationTags>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_annotation_tags",
                &p.account_id,
                started,
                self.api.annotation_tags(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_snapshots",
        description = "List accessible dashboard snapshots.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_snapshots(
        &self,
        Parameters(p): Parameters<Snapshots>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_snapshots",
                &p.account_id,
                started,
                self.api.snapshots(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_snapshot",
        description = "Retrieve a dashboard snapshot by key.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_snapshot(
        &self,
        Parameters(p): Parameters<SnapshotKey>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_snapshot",
                &p.account_id,
                started,
                self.api.snapshot(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_prometheus_label_names",
        description = "Discover Prometheus label names.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_prometheus_label_names(
        &self,
        Parameters(p): Parameters<DatasourceSelector>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_prometheus_label_names",
                &p.account_id,
                started,
                self.api.prometheus_labels(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_prometheus_label_values",
        description = "Discover Prometheus label values.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_prometheus_label_values(
        &self,
        Parameters(p): Parameters<LabelValues>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_prometheus_label_values",
                &p.account_id,
                started,
                self.api.prometheus_label_values(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_prometheus_metric_names",
        description = "Discover Prometheus metric names.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_prometheus_metric_names(
        &self,
        Parameters(p): Parameters<DatasourceSelector>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_prometheus_metric_names",
                &p.account_id,
                started,
                self.api.prometheus_metric_names(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_prometheus_metric_metadata",
        description = "Read Prometheus metric metadata.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_prometheus_metric_metadata(
        &self,
        Parameters(p): Parameters<MetricMetadata>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_prometheus_metric_metadata",
                &p.account_id,
                started,
                self.api.prometheus_metadata(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_loki_label_names",
        description = "Discover Loki label names.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_loki_label_names(
        &self,
        Parameters(p): Parameters<DatasourceSelector>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_loki_label_names",
                &p.account_id,
                started,
                self.api.loki_labels(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_loki_label_values",
        description = "Discover Loki label values.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_loki_label_values(
        &self,
        Parameters(p): Parameters<LabelValues>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_loki_label_values",
                &p.account_id,
                started,
                self.api.loki_label_values(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_search_tempo_traces",
        description = "Search Tempo traces using TraceQL and RFC3339 bounds.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn search_tempo_traces(
        &self,
        Parameters(p): Parameters<TempoSearch>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_search_tempo_traces",
                &p.account_id,
                started,
                self.api.tempo_search(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_tempo_attribute_names",
        description = "Discover Tempo attributes by scope.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_tempo_attribute_names(
        &self,
        Parameters(p): Parameters<TempoAttributes>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_tempo_attribute_names",
                &p.account_id,
                started,
                self.api.tempo_attributes(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_tempo_attribute_values",
        description = "Discover Tempo attribute values.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn list_tempo_attribute_values(
        &self,
        Parameters(p): Parameters<TempoValues>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_tempo_attribute_values",
                &p.account_id,
                started,
                self.api.tempo_values(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_tempo_trace",
        description = "Read Tempo trace frames by trace ID.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_tempo_trace(
        &self,
        Parameters(p): Parameters<TempoTrace>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_tempo_trace",
                &p.account_id,
                started,
                self.api.tempo_trace(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_get_dashboard_by_uid",
        description = "Retrieve native dashboard JSON (classic or v2) or a saved version by UID.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_dashboard_by_uid(
        &self,
        Parameters(p): Parameters<DashboardVersion>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_dashboard_by_uid",
                &p.account_id,
                started,
                self.api.dashboard_version(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_create_annotation",
        description = "Create a standard Grafana annotation. Requires confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn create_annotation(
        &self,
        Parameters(p): Parameters<AnnotationCreate>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_create_annotation",
                &p.account_id,
                started,
                self.api.create_annotation(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_update_annotation",
        description = "Patch a Grafana annotation by numeric ID. Requires confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn update_annotation(
        &self,
        Parameters(p): Parameters<AnnotationUpdate>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_update_annotation",
                &p.account_id,
                started,
                self.api.update_annotation(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_delete_annotation",
        description = "Delete one Grafana annotation by numeric ID. Requires confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn delete_annotation(
        &self,
        Parameters(p): Parameters<AnnotationDelete>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_delete_annotation",
                &p.account_id,
                started,
                self.api.delete_annotation(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_create_snapshot",
        description = "Create a local Grafana snapshot with bounded expiration. Requires confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn create_snapshot(
        &self,
        Parameters(p): Parameters<SnapshotCreate>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_create_snapshot",
                &p.account_id,
                started,
                self.api.create_snapshot(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_delete_snapshot",
        description = "Delete one Grafana snapshot by key. Requires confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn delete_snapshot(
        &self,
        Parameters(p): Parameters<SnapshotDelete>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_delete_snapshot",
                &p.account_id,
                started,
                self.api.delete_snapshot(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_tempo_metrics",
        description = "Query TraceQL metrics via Tempo native metrics endpoints.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_tempo_metrics(
        &self,
        Parameters(p): Parameters<TempoMetrics>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_tempo_metrics",
                &p.account_id,
                started,
                self.api.tempo_metrics(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_get_dashboard_property",
        description = "Read a specific property of a classic dashboard using a deterministic JSONPath.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn get_dashboard_property(
        &self,
        Parameters(p): Parameters<DashboardProperty>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_dashboard_property",
                &p.account_id,
                started,
                self.api.dashboard_property(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_check_datasources_health",
        description = "Check up to ten datasource health endpoints without returning diagnostic secrets.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn check_datasources_health(
        &self,
        Parameters(p): Parameters<DatasourceHealth>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_check_datasources_health",
                &p.account_id,
                started,
                self.api.datasources_health(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_loki_stats",
        description = "Read Loki index statistics for a bounded stream selector.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn query_loki_stats(
        &self,
        Parameters(p): Parameters<LokiStats>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_loki_stats",
                &p.account_id,
                started,
                self.api
                    .loki_stats(&p, crate::queries::LokiView::IndexStats),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_loki_patterns",
        description = "Read Loki detected patterns for a bounded stream selector.",
        annotations(read_only_hint = true, open_world_hint = true)
    )]
    async fn query_loki_patterns(
        &self,
        Parameters(p): Parameters<LokiStats>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_loki_patterns",
                &p.account_id,
                started,
                self.api.loki_stats(&p, crate::queries::LokiView::Patterns),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_alerting_rules_read",
        description = "List alert rule runtime groups, get Grafana-managed rule/group configuration or version history.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn alerting_rules_read(
        &self,
        Parameters(p): Parameters<RulesRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_alerting_rules_read",
                &p.account_id,
                started,
                self.api.alert_rules_read(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_alerting_rules_write",
        description = "Create, update or delete Grafana-managed alert rules; set existing group evaluation interval with preflight comparison. Requires confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn alerting_rules_write(
        &self,
        Parameters(p): Parameters<RulesWrite>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_alerting_rules_write",
                &p.account_id,
                started,
                self.api.alert_rules_write(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_notification_templates",
        description = "List/get Grafana 13 notification template groups by explicit account and namespace; no writes or secret settings.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn notification_templates(
        &self,
        Parameters(input): Parameters<TemplateRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        output(
            self.execute(
                "grafana_notification_templates",
                &input.account_id,
                started,
                self.api.notification_templates(&input),
            )
            .await,
        )
    }

    #[tool(
        name = "grafana_notification_template_preview",
        description = "Render an unsaved Grafana notification template against bounded synthetic Firing/Resolved alerts. Never saves or delivers a message.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn notification_template_preview(
        &self,
        Parameters(input): Parameters<TemplatePreview>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        output(
            self.execute(
                "grafana_notification_template_preview",
                &input.account_id,
                started,
                self.api.preview_notification_template(&input),
            )
            .await,
        )
    }

    #[tool(
        name = "grafana_notification_templates_write",
        description = "Create, update with exact resourceVersion, or delete a named Grafana 13 template group. Requires explicit confirmation and owner write permission.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn notification_templates_write(
        &self,
        Parameters(input): Parameters<TemplateWrite>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        output(
            self.execute(
                "grafana_notification_templates_write",
                &input.account_id,
                started,
                self.api.notification_templates_write(&input),
            )
            .await,
        )
    }

    #[tool(
        name = "grafana_test_contact_point",
        description = "Send one explicitly confirmed, clearly marked synthetic alert to one existing Grafana 13 receiver integration UID. Requires owner permission; no automatic retry or proof of final Telegram delivery.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn test_contact_point(
        &self,
        Parameters(input): Parameters<ReceiverTest>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        output(
            self.execute(
                "grafana_test_contact_point",
                &input.account_id,
                started,
                self.api.test_contact_point(&input),
            )
            .await,
        )
    }

    #[tool(
        name = "grafana_alerting_manage_routing",
        description = "Read notification policies, safe contact point metadata or mute timings.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn alerting_manage_routing(
        &self,
        Parameters(p): Parameters<RoutingRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_alerting_manage_routing",
                &p.account_id,
                started,
                self.api.alert_routing_read(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_alerting_routing_write",
        description = "Create, update or delete contact points and time intervals; replace or reset notification policies with preflight comparison. Requires confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn alerting_routing_write(
        &self,
        Parameters(p): Parameters<RoutingWrite>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_alerting_routing_write",
                &p.account_id,
                started,
                self.api.alert_routing_write(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_alerting_silences_read",
        description = "List or get Alertmanager silences.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn alerting_silences_read(
        &self,
        Parameters(p): Parameters<SilencesRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_alerting_silences_read",
                &p.account_id,
                started,
                self.api.alert_silences_read(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_alerting_silences_write",
        description = "Create, update or expire a silence. Requires confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn alerting_silences_write(
        &self,
        Parameters(p): Parameters<SilencesWrite>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_alerting_silences_write",
                &p.account_id,
                started,
                self.api.alert_silences_write(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_teams",
        description = "Search Grafana teams.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_teams(
        &self,
        Parameters(p): Parameters<Teams>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_teams",
                &p.account_id,
                started,
                self.api.teams(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_users_by_org",
        description = "List users in the selected account organization with pagination.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_users_by_org(
        &self,
        Parameters(p): Parameters<OrgUsers>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_users_by_org",
                &p.account_id,
                started,
                self.api.org_users(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_all_roles",
        description = "List available roles and optionally delegatable roles.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_all_roles(
        &self,
        Parameters(p): Parameters<Roles>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_all_roles",
                &p.account_id,
                started,
                self.api.roles(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_role_details",
        description = "Read role details by UID.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_role_details(
        &self,
        Parameters(p): Parameters<Role>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_role_details",
                &p.account_id,
                started,
                self.api.role(&p, false),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_role_assignments",
        description = "Read assignments for a role.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_role_assignments(
        &self,
        Parameters(p): Parameters<Role>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_role_assignments",
                &p.account_id,
                started,
                self.api.role(&p, true),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_user_roles",
        description = "Read roles assigned to selected user IDs.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_user_roles(
        &self,
        Parameters(p): Parameters<UserRoles>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_user_roles",
                &p.account_id,
                started,
                self.api.assigned_roles(&p.account_id, &p.ids, false),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_team_roles",
        description = "Read roles assigned to selected team IDs.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_team_roles(
        &self,
        Parameters(p): Parameters<TeamRoles>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_team_roles",
                &p.account_id,
                started,
                self.api.assigned_roles(&p.account_id, &p.ids, true),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_resource_permissions",
        description = "Read RBAC permissions on a specific supported resource.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_resource_permissions(
        &self,
        Parameters(p): Parameters<ResourcePermissions>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_resource_permissions",
                &p.account_id,
                started,
                self.api.resource_permissions(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_resource_description",
        description = "Read available permission types for a supported resource.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_resource_description(
        &self,
        Parameters(p): Parameters<ResourceDescription>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_resource_description",
                &p.account_id,
                started,
                self.api.resource_description(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_user_info",
        description = "Read the current Grafana account identity and organizations.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn user_info(
        &self,
        Parameters(p): Parameters<AccountSelector>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_user_info",
                &p.account_id,
                started,
                self.api.user_info(&p.account_id),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_plugin",
        description = "Check installed plugin and return safe metadata.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_plugin(
        &self,
        Parameters(p): Parameters<Plugin>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_plugin",
                &p.account_id,
                started,
                self.api.plugin(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_generate_deeplink",
        description = "Generate a nonmutating dashboard, panel or modern Explore link using the configured Grafana URL.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn generate_deeplink(
        &self,
        Parameters(p): Parameters<Deeplink>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_generate_deeplink",
                &p.account_id,
                started,
                self.api.deeplink(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_create_datasource",
        description = "Review plugin schema and create one datasource using non-secret settings after confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn create_datasource(
        &self,
        Parameters(p): Parameters<CreateDatasource>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_create_datasource",
                &p.account_id,
                started,
                self.api.create_datasource(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_update_datasource",
        description = "Review plugin schema and update one datasource using its current version and non-secret settings after confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn update_datasource(
        &self,
        Parameters(p): Parameters<UpdateDatasource>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_update_datasource",
                &p.account_id,
                started,
                self.api.update_datasource(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_graphite",
        description = "Query Graphite series with bounded time and resolution.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_graphite(
        &self,
        Parameters(p): Parameters<GraphiteQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_graphite",
                &p.account_id,
                started,
                self.api
                    .graphite_query(&p, crate::graphite::GraphiteProjection::Series),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_graphite_density",
        description = "Calculate density and gap statistics for returned Graphite datapoints.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_graphite_density(
        &self,
        Parameters(p): Parameters<GraphiteQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_graphite_density",
                &p.account_id,
                started,
                self.api
                    .graphite_query(&p, crate::graphite::GraphiteProjection::Density),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_graphite_metrics",
        description = "Browse Graphite metric tree.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_graphite_metrics(
        &self,
        Parameters(p): Parameters<GraphiteMetrics>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_graphite_metrics",
                &p.account_id,
                started,
                self.api.graphite_metrics(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_graphite_tags",
        description = "Discover Graphite tag names.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_graphite_tags(
        &self,
        Parameters(p): Parameters<GraphiteTags>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_graphite_tags",
                &p.account_id,
                started,
                self.api.graphite_tags(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_cloudwatch_namespaces",
        description = "Discover CloudWatch namespaces.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_cloudwatch_namespaces(
        &self,
        Parameters(p): Parameters<CloudWatchDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_cloudwatch_namespaces",
                &p.account_id,
                started,
                self.api.cloudwatch_discovery(&p, "namespaces"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_cloudwatch_metrics",
        description = "Discover CloudWatch metrics.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_cloudwatch_metrics(
        &self,
        Parameters(p): Parameters<CloudWatchDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_cloudwatch_metrics",
                &p.account_id,
                started,
                self.api.cloudwatch_discovery(&p, "metrics"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_cloudwatch_dimensions",
        description = "Discover CloudWatch dimensions.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_cloudwatch_dimensions(
        &self,
        Parameters(p): Parameters<CloudWatchDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_cloudwatch_dimensions",
                &p.account_id,
                started,
                self.api.cloudwatch_discovery(&p, "dimension-keys"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_cloudwatch_dimension_values",
        description = "Discover CloudWatch dimension values.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_cloudwatch_dimension_values(
        &self,
        Parameters(p): Parameters<CloudWatchDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_cloudwatch_dimension_values",
                &p.account_id,
                started,
                self.api.cloudwatch_discovery(&p, "dimension-values"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_cloudwatch_log_groups",
        description = "Discover CloudWatch log groups.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_cloudwatch_log_groups(
        &self,
        Parameters(p): Parameters<CloudWatchDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_cloudwatch_log_groups",
                &p.account_id,
                started,
                self.api.cloudwatch_discovery(&p, "log-groups"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_cloudwatch_log_group_fields",
        description = "Discover CloudWatch log group fields.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_cloudwatch_log_group_fields(
        &self,
        Parameters(p): Parameters<CloudWatchDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_cloudwatch_log_group_fields",
                &p.account_id,
                started,
                self.api.cloudwatch_discovery(&p, "log-group-fields"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_cloud_logging_projects",
        description = "Discover Google Cloud Logging projects.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_cloud_logging_projects(
        &self,
        Parameters(p): Parameters<CloudLoggingDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_cloud_logging_projects",
                &p.account_id,
                started,
                self.api.cloud_logging_discovery(&p, "projects"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_cloud_logging_buckets",
        description = "Discover Google Cloud Logging buckets.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_cloud_logging_buckets(
        &self,
        Parameters(p): Parameters<CloudLoggingDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_cloud_logging_buckets",
                &p.account_id,
                started,
                self.api.cloud_logging_discovery(&p, "logbuckets"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_cloud_logging_views",
        description = "Discover Google Cloud Logging views.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_cloud_logging_views(
        &self,
        Parameters(p): Parameters<CloudLoggingDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_cloud_logging_views",
                &p.account_id,
                started,
                self.api.cloud_logging_discovery(&p, "logviews"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_pyroscope_label_names",
        description = "Discover Pyroscope label names.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_pyroscope_label_names(
        &self,
        Parameters(p): Parameters<PyroDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_pyroscope_label_names",
                &p.account_id,
                started,
                self.api.pyroscope_discovery(&p, "LabelNames"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_pyroscope_label_values",
        description = "Discover Pyroscope label values.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_pyroscope_label_values(
        &self,
        Parameters(p): Parameters<PyroDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_pyroscope_label_values",
                &p.account_id,
                started,
                self.api.pyroscope_discovery(&p, "LabelValues"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_pyroscope_profile_types",
        description = "Discover Pyroscope profile types.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_pyroscope_profile_types(
        &self,
        Parameters(p): Parameters<PyroDiscovery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_pyroscope_profile_types",
                &p.account_id,
                started,
                self.api.pyroscope_discovery(&p, "ProfileTypes"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_cloudwatch",
        description = "Read CloudWatch metrics using native Grafana frames.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_cloudwatch(
        &self,
        Parameters(p): Parameters<CloudWatchQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_cloudwatch",
                &p.account_id,
                started,
                self.api.cloudwatch_query(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_cloud_logging",
        description = "Read Google Cloud Logging entries in native Grafana frames.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_cloud_logging(
        &self,
        Parameters(p): Parameters<CloudLoggingQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_cloud_logging",
                &p.account_id,
                started,
                self.api.cloud_logging_query(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_pyroscope",
        description = "Read Pyroscope profile and metrics in native Grafana frames; DOT and table conversion are pending.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_pyroscope(
        &self,
        Parameters(p): Parameters<PyroQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_pyroscope",
                &p.account_id,
                started,
                self.api.pyroscope_query(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_dbo11y_instances",
        description = "List database observability instances.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_dbo11y_instances(
        &self,
        Parameters(p): Parameters<DboParams>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_dbo11y_instances",
                &p.account_id,
                started,
                self.api.dbo11y(&p, "list"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_dbo11y_instance",
        description = "Read one database instance.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_dbo11y_instance(
        &self,
        Parameters(p): Parameters<DboParams>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_dbo11y_instance",
                &p.account_id,
                started,
                self.api.dbo11y(&p, "get"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_dbo11y_instance_detail",
        description = "Read database sessions or wait events.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_dbo11y_instance_detail(
        &self,
        Parameters(p): Parameters<DboParams>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_dbo11y_instance_detail",
                &p.account_id,
                started,
                self.api.dbo11y(&p, "detail"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_dbo11y_top_queries",
        description = "List top database queries.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_dbo11y_top_queries(
        &self,
        Parameters(p): Parameters<DboParams>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_dbo11y_top_queries",
                &p.account_id,
                started,
                self.api.dbo11y(&p, "queries"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_dbo11y_query_detail",
        description = "Read query samples, explain plan, wait events, schema or timeline.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_dbo11y_query_detail(
        &self,
        Parameters(p): Parameters<DboParams>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_dbo11y_query_detail",
                &p.account_id,
                started,
                self.api.dbo11y(&p, "query_detail"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_dbo11y_recommendations",
        description = "Read database observability recommendations.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_dbo11y_recommendations(
        &self,
        Parameters(p): Parameters<DboParams>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_dbo11y_recommendations",
                &p.account_id,
                started,
                self.api.dbo11y(&p, "recommendations"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_prometheus_histogram",
        description = "Calculate a classic Prometheus histogram percentile.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_prometheus_histogram(
        &self,
        Parameters(p): Parameters<Histogram>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_prometheus_histogram",
                &p.account_id,
                started,
                self.api.histogram(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_tempo_traceql_docs",
        description = "Read pinned upstream TraceQL reference by topic.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_tempo_traceql_docs(
        &self,
        Parameters(p): Parameters<TraceDocs>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_tempo_traceql_docs",
                &p.account_id,
                started,
                self.api.traceql_docs(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_notebooks",
        description = "List notebook summaries.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_notebooks(
        &self,
        Parameters(p): Parameters<NotebookList>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_notebooks",
                &p.account_id,
                started,
                self.api.notebooks(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_search_notebooks",
        description = "Search notebook titles.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn search_notebooks(
        &self,
        Parameters(p): Parameters<NotebookSearch>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_search_notebooks",
                &p.account_id,
                started,
                self.api.search_notebooks(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_notebook_by_uid",
        description = "Read a complete notebook resource.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_notebook_by_uid(
        &self,
        Parameters(p): Parameters<NotebookGet>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_notebook_by_uid",
                &p.account_id,
                started,
                self.api.notebook(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_create_notebook",
        description = "Create a notebook with Markdown and code cells after confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn create_notebook(
        &self,
        Parameters(p): Parameters<NotebookCreate>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_create_notebook",
                &p.account_id,
                started,
                self.api.create_notebook(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_update_notebook",
        description = "Replace notebook spec with matching expectedResourceVersion and confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn update_notebook(
        &self,
        Parameters(p): Parameters<NotebookUpdate>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_update_notebook",
                &p.account_id,
                started,
                self.api.update_notebook(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_delete_notebook",
        description = "Delete one notebook after confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn delete_notebook(
        &self,
        Parameters(p): Parameters<NotebookDelete>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_delete_notebook",
                &p.account_id,
                started,
                self.api.delete_notebook(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_provisioning_repositories",
        description = "List safe provisioning repository metadata.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_provisioning_repositories(
        &self,
        Parameters(p): Parameters<AccountSelector>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_provisioning_repositories",
                &p.account_id,
                started,
                self.api.provisioning_repositories(&p.account_id),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_validate_provisioning_file",
        description = "Dry-run validation of a repository file through Grafana.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn validate_provisioning_file(
        &self,
        Parameters(p): Parameters<ProvisioningFile>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_validate_provisioning_file",
                &p.account_id,
                started,
                self.api.provisioning_validate(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_azure_log_analytics",
        description = "Query Azure Log Analytics with bounded KQL rows.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_azure_log_analytics(
        &self,
        Parameters(p): Parameters<AzureLogs>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_azure_log_analytics",
                &p.account_id,
                started,
                self.api.azure_logs(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_azure_resource_graph",
        description = "Query Azure Resource Graph with bounded KQL rows.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_azure_resource_graph(
        &self,
        Parameters(p): Parameters<AzureGraph>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_azure_resource_graph",
                &p.account_id,
                started,
                self.api.azure_graph(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_azure_monitor_metrics",
        description = "Query Azure Monitor metrics in native Grafana frames.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_azure_monitor_metrics(
        &self,
        Parameters(p): Parameters<AzureMetrics>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_azure_monitor_metrics",
                &p.account_id,
                started,
                self.api.azure_metrics(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_search_xray_traces",
        description = "Search X-Ray summaries in bounded tabular rows.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn search_xray_traces(
        &self,
        Parameters(p): Parameters<XRaySearch>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_search_xray_traces",
                &p.account_id,
                started,
                self.api.xray_search(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_xray_trace",
        description = "Get one X-Ray trace in native Grafana frames.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_xray_trace(
        &self,
        Parameters(p): Parameters<XRayGet>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_xray_trace",
                &p.account_id,
                started,
                self.api.xray_get(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_quickwit",
        description = "Search the configured Quickwit index using Lucene; returns bounded rows.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_quickwit(
        &self,
        Parameters(p): Parameters<QuickwitQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_quickwit",
                &p.account_id,
                started,
                self.api.quickwit(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_agento11y_manage_conversations",
        description = "Read-only upstream Agent Observability conversations operations; mutations are not exposed in this checkpoint.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn agento11y_manage_conversations(
        &self,
        Parameters(p): Parameters<AgentRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_agento11y_manage_conversations",
                &p.account_id,
                started,
                self.api.agent_read(&p, "conversations"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_agento11y_manage_generations",
        description = "Read-only upstream Agent Observability generations operations; mutations are not exposed in this checkpoint.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn agento11y_manage_generations(
        &self,
        Parameters(p): Parameters<AgentRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_agento11y_manage_generations",
                &p.account_id,
                started,
                self.api.agent_read(&p, "generations"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_agento11y_manage_agents",
        description = "Read-only upstream Agent Observability agents operations; mutations are not exposed in this checkpoint.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn agento11y_manage_agents(
        &self,
        Parameters(p): Parameters<AgentRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_agento11y_manage_agents",
                &p.account_id,
                started,
                self.api.agent_read(&p, "agents"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_agento11y_manage_evaluators",
        description = "Read-only upstream Agent Observability evaluators operations; mutations are not exposed in this checkpoint.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn agento11y_manage_evaluators(
        &self,
        Parameters(p): Parameters<AgentRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_agento11y_manage_evaluators",
                &p.account_id,
                started,
                self.api.agent_read(&p, "evaluators"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_agento11y_manage_eval_rules",
        description = "Read-only upstream Agent Observability eval rules operations; mutations are not exposed in this checkpoint.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn agento11y_manage_eval_rules(
        &self,
        Parameters(p): Parameters<AgentRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_agento11y_manage_eval_rules",
                &p.account_id,
                started,
                self.api.agent_read(&p, "rules"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_agento11y_manage_eval_collections",
        description = "Read-only upstream Agent Observability eval collections operations; mutations are not exposed in this checkpoint.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn agento11y_manage_eval_collections(
        &self,
        Parameters(p): Parameters<AgentRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_agento11y_manage_eval_collections",
                &p.account_id,
                started,
                self.api.agent_read(&p, "collections"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_agento11y_manage_experiments",
        description = "Read-only upstream Agent Observability experiments operations; mutations are not exposed in this checkpoint.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn agento11y_manage_experiments(
        &self,
        Parameters(p): Parameters<AgentRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_agento11y_manage_experiments",
                &p.account_id,
                started,
                self.api.agent_read(&p, "experiments"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_agento11y_manage_test_suites",
        description = "Read-only upstream Agent Observability test suites operations; mutations are not exposed in this checkpoint.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn agento11y_manage_test_suites(
        &self,
        Parameters(p): Parameters<AgentRead>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_agento11y_manage_test_suites",
                &p.account_id,
                started,
                self.api.agent_read(&p, "suites"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_query_examples",
        description = "Read original upstream query examples for six datasource types.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_query_examples(
        &self,
        Parameters(p): Parameters<Examples>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_query_examples",
                &p.account_id,
                started,
                self.api.examples(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_suggest_loki_alloy_label_config",
        description = "Generate a non-mutating Alloy label enforcement snippet.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn suggest_loki_alloy_label_config(
        &self,
        Parameters(p): Parameters<Alloy>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_suggest_loki_alloy_label_config",
                &p.account_id,
                started,
                self.api.alloy_config(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_assertions",
        description = "Get assertion summary for one entity and bounded time range.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_assertions(
        &self,
        Parameters(p): Parameters<Assertions>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_assertions",
                &p.account_id,
                started,
                self.api.assertions(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_run_panel_query",
        description = "Execute a bounded stored Prometheus or Loki panel query; variable interpolation and other providers are pending.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn run_panel_query(
        &self,
        Parameters(p): Parameters<RunPanel>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self.execute("grafana_run_panel_query", &p.account_id, started, async { match self.policy.read().await {
            Ok(policy) if policy.allows_name("grafana_run_panel_query") => {
                self.api.run_panel(&p, &policy).await
            }
            Ok(_) => Err(HandError::Invalid("Grafana tool is disabled by the administrator. Enable the required category, tool or write permission in Briareus Control Panel → Connections → Grafana account settings.".into())),
            Err(error) => Err(error),
        } }).await;
        output(result)
    }
    #[tool(
        name = "grafana_analyze_loki_labels",
        description = "Audit static or live Loki label cardinality and recommend index labels; bounded discovery, no query performance diagnosis.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn analyze_loki_labels(
        &self,
        Parameters(p): Parameters<crate::loki_analysis::LokiAnalysis>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_analyze_loki_labels",
                &p.account_id,
                started,
                self.api.loki_analysis(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_search_plugin_information",
        description = "Search the official public Grafana plugin catalog anonymously.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn search_plugin_information(
        &self,
        Parameters(p): Parameters<crate::plugin_catalog::PluginSearch>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_search_plugin_information",
                &p.account_id,
                started,
                self.api.search_plugin_information(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_install_plugin",
        description = "Look up latest plugin version or install explicit version after confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn install_plugin(
        &self,
        Parameters(p): Parameters<crate::plugin_catalog::PluginInstall>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_install_plugin",
                &p.account_id,
                started,
                self.api.install_plugin(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_influxdb",
        description = "Bounded read-only InfluxQL SELECT/SHOW; Flux not supported.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_influxdb(
        &self,
        Parameters(p): Parameters<crate::search_backends::InfluxQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_influxdb",
                &p.account_id,
                started,
                self.api.influxdb(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_elasticsearch",
        description = "Lucene search against the configured Elasticsearch/OpenSearch index; returns bounded tabular rows.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_elasticsearch(
        &self,
        Parameters(p): Parameters<crate::search_backends::ElasticsearchQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_elasticsearch",
                &p.account_id,
                started,
                self.api.elasticsearch(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_query_cloudwatch_logs",
        description = "Run a bounded CloudWatch Logs Insights query with uncached polling and best-effort cancellation.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_cloudwatch_logs(
        &self,
        Parameters(p): Parameters<crate::cloudwatch_logs::CloudWatchLogs>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_cloudwatch_logs",
                &p.account_id,
                started,
                self.api.cloudwatch_logs(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_list_incidents",
        description = "List incident previews, with optional custom fields.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_incidents(
        &self,
        Parameters(p): Parameters<crate::incident::IncidentList>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_incidents",
                &p.account_id,
                started,
                self.api.list_incidents(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_incident",
        description = "Get incident details and custom field values.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_incident(
        &self,
        Parameters(p): Parameters<crate::incident::IncidentGet>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_incident",
                &p.account_id,
                started,
                self.api.get_incident(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_incident_custom_fields",
        description = "List incident custom fields and select options.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_incident_custom_fields(
        &self,
        Parameters(p): Parameters<crate::incident::IncidentFields>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_incident_custom_fields",
                &p.account_id,
                started,
                self.api.list_incident_custom_fields(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_create_incident",
        description = "Create an incident; may page people. Requires explicit confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn create_incident(
        &self,
        Parameters(p): Parameters<crate::incident::IncidentCreate>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_create_incident",
                &p.account_id,
                started,
                self.api.create_incident(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_update_incident",
        description = "Update incident fields; requires confirmation and reports incomplete multi-step writes.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn update_incident(
        &self,
        Parameters(p): Parameters<crate::incident::IncidentUpdate>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_update_incident",
                &p.account_id,
                started,
                self.api.update_incident(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_add_activity_to_incident",
        description = "Add a timeline note to an incident after confirmation.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn add_activity_to_incident(
        &self,
        Parameters(p): Parameters<crate::incident::IncidentActivity>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_add_activity_to_incident",
                &p.account_id,
                started,
                self.api.add_activity_to_incident(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_search_docs",
        description = "Search official documentation index anonymously.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn search_docs(
        &self,
        Parameters(p): Parameters<crate::docs::DocsSearch>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_search_docs",
                &p.account_id,
                started,
                self.api.search_docs(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_doc",
        description = "Read bounded Markdown excerpts from canonical grafana.com docs URLs.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_doc(
        &self,
        Parameters(p): Parameters<crate::docs::DocsGet>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_doc",
                &p.account_id,
                started,
                self.api.get_doc(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_diff_tempo_traces",
        description = "Compare two Tempo traces using the native trace-diff API.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn diff_tempo_traces(
        &self,
        Parameters(p): Parameters<crate::tempo_extra::TraceDiff>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_diff_tempo_traces",
                &p.account_id,
                started,
                self.api.diff_tempo_traces(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_tempo_exceptions",
        description = "Sample Tempo exceptions grouped by service, type and message.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_tempo_exceptions(
        &self,
        Parameters(p): Parameters<crate::tempo_extra::Exceptions>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_tempo_exceptions",
                &p.account_id,
                started,
                self.api.query_tempo_exceptions(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_get_panel_image",
        description = "Render a stored dashboard or panel as bounded PNG content; requires configured Grafana Image Renderer.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_panel_image(
        &self,
        Parameters(p): Parameters<crate::render::PanelImage>,
    ) -> Result<rmcp::model::CallToolResult, String> {
        use base64::Engine;
        let started = Instant::now();
        let data = self
            .execute(
                "grafana_get_panel_image",
                &p.account_id,
                started,
                self.api.panel_image(&p),
            )
            .await;
        let bytes = data.map_err(|e| e.to_string())?;
        Ok(rmcp::model::CallToolResult::success(vec![
            rmcp::model::ContentBlock::image(
                base64::engine::general_purpose::STANDARD.encode(bytes),
                "image/png",
            ),
        ]))
    }
    #[tool(
        name = "grafana_render_notebook_pdf",
        description = "Render an existing notebook as bounded PDF MCP resource; requires Grafana Image Renderer.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn render_notebook_pdf(
        &self,
        Parameters(p): Parameters<crate::render::NotebookPdf>,
    ) -> Result<rmcp::model::CallToolResult, String> {
        let started = Instant::now();
        let data = self
            .execute(
                "grafana_render_notebook_pdf",
                &p.account_id,
                started,
                self.api.notebook_pdf(&p),
            )
            .await;
        data.map(notebook_pdf_result).map_err(|e| e.to_string())
    }
    #[tool(
        name = "grafana_list_sql_databases",
        description = "List visible schemas or MySQL databases using fixed metadata queries.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_sql_databases(
        &self,
        Parameters(p): Parameters<crate::sql::SqlMetadata>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_sql_databases",
                &p.account_id,
                started,
                self.api.sql_metadata(&p, "databases"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_sql_tables",
        description = "List SQL tables using fixed metadata queries.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_sql_tables(
        &self,
        Parameters(p): Parameters<crate::sql::SqlMetadata>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_sql_tables",
                &p.account_id,
                started,
                self.api.sql_metadata(&p, "tables"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_describe_sql_table",
        description = "Describe SQL table columns using fixed metadata queries.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn describe_sql_table(
        &self,
        Parameters(p): Parameters<crate::sql::SqlMetadata>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_describe_sql_table",
                &p.account_id,
                started,
                self.api.sql_metadata(&p, "describe"),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_query_sql",
        description = "Restricted SQL read: SELECT columns FROM schema.table [LIMIT n]; PostgreSQL, MySQL, MSSQL only. Use read-only database credentials.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn query_sql(
        &self,
        Parameters(p): Parameters<crate::sql::SqlQuery>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_query_sql",
                &p.account_id,
                started,
                self.api.sql_query(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_ask_assistant",
        description = "Submit a prompt to Grafana Assistant via A2A. May delegate writes. Explicit confirmation required; never retry an incomplete task automatically.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn ask_assistant(
        &self,
        Parameters(p): Parameters<crate::assistant::AskAssistant>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_ask_assistant",
                &p.account_id,
                started,
                self.api.ask_assistant(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_api_request",
        description = "Read allowlisted Grafana health, org, folder and datasource metadata; no custom headers, body or arbitrary routes. Simple field projection only.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn api_request(
        &self,
        Parameters(p): Parameters<crate::api_request::ApiRequest>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_api_request",
                &p.account_id,
                started,
                self.api.api_request(&p),
            )
            .await;
        output(result)
    }
    #[tool(
        name = "grafana_list_oncall_schedules",
        description = "List oncall schedules. Requires same-origin OnCall public API; cross-origin and OBO are not supported.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_oncall_schedules(
        &self,
        Parameters(p): Parameters<crate::oncall::OnCallSchedules>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_oncall_schedules",
                &p.account_id,
                started,
                self.api.oncall_schedules(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_oncall_shift",
        description = "Get oncall shift. Requires same-origin OnCall public API; cross-origin and OBO are not supported.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_oncall_shift(
        &self,
        Parameters(p): Parameters<crate::oncall::OnCallShift>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_oncall_shift",
                &p.account_id,
                started,
                self.api.oncall_shift(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_current_oncall_users",
        description = "Get current oncall users. Requires same-origin OnCall public API; cross-origin and OBO are not supported.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_current_oncall_users(
        &self,
        Parameters(p): Parameters<crate::oncall::CurrentUsers>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_current_oncall_users",
                &p.account_id,
                started,
                self.api.current_oncall_users(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_oncall_teams",
        description = "List oncall teams. Requires same-origin OnCall public API; cross-origin and OBO are not supported.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_oncall_teams(
        &self,
        Parameters(p): Parameters<crate::oncall::OnCallTeams>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_oncall_teams",
                &p.account_id,
                started,
                self.api.oncall_teams(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_oncall_users",
        description = "List oncall users. Requires same-origin OnCall public API; cross-origin and OBO are not supported.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_oncall_users(
        &self,
        Parameters(p): Parameters<crate::oncall::OnCallUsers>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_oncall_users",
                &p.account_id,
                started,
                self.api.oncall_users(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_list_alert_groups",
        description = "List alert groups. Requires same-origin OnCall public API; cross-origin and OBO are not supported.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn list_alert_groups(
        &self,
        Parameters(p): Parameters<crate::oncall::AlertGroups>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_list_alert_groups",
                &p.account_id,
                started,
                self.api.alert_groups(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_get_alert_group",
        description = "Get alert group. Requires same-origin OnCall public API; cross-origin and OBO are not supported.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn get_alert_group(
        &self,
        Parameters(p): Parameters<crate::oncall::AlertGroup>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_get_alert_group",
                &p.account_id,
                started,
                self.api.alert_group(&p),
            )
            .await;
        output(result)
    }

    #[tool(
        name = "grafana_update_alert_group",
        description = "Update alert group. Requires same-origin OnCall public API; cross-origin and OBO are not supported. Explicit confirmation required.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            open_world_hint = true
        )
    )]
    async fn update_alert_group(
        &self,
        Parameters(p): Parameters<crate::oncall::UpdateAlertGroup>,
    ) -> Result<Json<OutputEnvelope>, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_update_alert_group",
                &p.account_id,
                started,
                self.api.update_alert_group(&p),
            )
            .await;
        output(result)
    }
    #[tool(name="grafana_render_grafana_app",description="Run an allowlisted Prometheus or Loki query and display native frames in a supported MCP App host. account_id belongs at the outer level.",meta=crate::app::tool_meta(),annotations(read_only_hint=true,destructive_hint=false,open_world_hint=true))]
    async fn render_grafana_app(
        &self,
        Parameters(p): Parameters<crate::app::RenderApp>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResult, String> {
        let started = Instant::now();
        let result = self
            .execute(
                "grafana_render_grafana_app",
                &p.account_id,
                started,
                async {
                    if crate::consent::ConsentChallenges::supports_apps(&context) {
                        self.api.render_app(&p).await
                    } else {
                        Err(crate::grafana::invalid(
                            "MCP Apps capability required; use direct query tools for analysis",
                        ))
                    }
                },
            )
            .await;
        result.map(rendered_app_result).map_err(|e| e.to_string())
    }
}

async fn grafana_help(
    hand: &GrafanaHand,
    args: serde_json::Map<String, Value>,
    context: &rmcp::service::RequestContext<rmcp::RoleServer>,
) -> Result<Value, rmcp::ErrorData> {
    let policy = hand.policy.read().await.map_err(|_| policy_unavailable())?;
    let apps = crate::consent::ConsentChallenges::supports_apps(context);
    let published = catalog_projection(hand.tool_router.list_all(), &policy, apps);
    unified_help::resolve_with_user(
        unified_help::Guide {
            uri: "skill://grafana/SKILL.md",
            markdown: include_str!("../README.md"),
        },
        args,
        context,
        hand.user_guidance
            .as_ref()
            .map(|(repo, authority)| (repo, authority)),
        &published.tools,
    )
    .await
}

async fn grafana_dispatch(
    hand: &GrafanaHand,
    request: rmcp::model::CallToolRequestParams,
    context: rmcp::service::RequestContext<rmcp::RoleServer>,
) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
    let tool = hand
        .tool_router
        .get(&request.name)
        .ok_or_else(|| rmcp::ErrorData::invalid_params("tool not found", None))?;
    let started = Instant::now();
    match hand.policy_admission(&request, &context, tool).await {
        Ok(Some(pending)) => return Ok(pending),
        Ok(None) => {}
        Err(message) => return Ok(hand.denied_tool_result(&request, tool, started, message)),
    }
    let call = rmcp::handler::server::tool::ToolCallContext::new(hand, request, context);
    hand.tool_router.call(call).await
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for GrafanaHand {
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        if request.name.as_ref() == unified_help::TOOL {
            let response =
                grafana_help(self, request.arguments.unwrap_or_default(), &context).await?;
            return Ok(rmcp::model::CallToolResponse::Complete(
                rmcp::model::CallToolResult::structured(response),
            ));
        }

        if request.name.as_ref() == crate::consent::APPROVAL_TOOL {
            return self.finish_approval(request, context).await;
        }
        let tool = request.name.to_string();
        let arguments = request.arguments.clone().unwrap_or_default();
        let mut response = grafana_dispatch(self, request, context.clone()).await?;
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut response);
        Ok(response)
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        // Visibility is module-scoped, not a write authorization grant.
        let policy = self.policy.read().await.map_err(|_| policy_unavailable())?;
        let apps = crate::consent::ConsentChallenges::supports_apps(&context);
        let mut result = catalog_projection(self.tool_router.list_all(), &policy, apps);
        result.tools.push(unified_help::tool());
        if context
            .protocol_version()
            .is_some_and(|version| version >= rmcp::model::ProtocolVersion::V_2026_07_28)
        {
            result.ttl_ms = Some(0);
            result.cache_scope = Some(rmcp::model::CacheScope::Private);
        }
        Ok(result)
    }

    async fn list_resources(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let mut result = rmcp::model::ListResourcesResult::default();
        let policy = self.policy.read().await.map_err(|_| {
            rmcp::ErrorData::internal_error("Grafana tool policy unavailable", None)
        })?;
        if policy.allows_name("grafana_render_grafana_app") {
            result.resources.push(crate::app::resource());
        }
        if crate::consent::ConsentChallenges::supports_apps(&context)
            && has_approvable_writes(&policy)
        {
            result.resources.push(crate::approval::resource());
        }
        Ok(result)
    }
    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        if request.uri == crate::approval::URI {
            return self.approval_card_resource(&context).await;
        }
        if request.uri == crate::app::URI {
            return self.grafana_app_resource().await;
        }
        Err(resource_unavailable("Unknown Grafana App resource"))
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().build())
            .with_server_info(Implementation::new("grafana", env!("CARGO_PKG_VERSION")))
            .with_instructions("Call get_help({}) for Grafana guidance. Use an explicit account_id. Mutations require explicit confirmation and provider permissions; Enabled modules expose all their read/write tools in the MCP catalog. Disabled modules are omitted. Write permissions and per-tool execution denies are enforced on calls, not discovery. One-time approvals use MCP form Elicitation or an MCP Apps confirmation card when advertised; unsupported clients fail closed with a normal tool denial. A ChatGPT-native tool approval is not a verified Grafana consent. Provider permissions and confirmation remain mandatory.")
    }
}

fn router(server: GrafanaHand, settings: PrivateMcpSettings, environment: String) -> Router {
    // Provider-specific internal diagnostics are secret-safe. MCP transport and
    // readiness/identity routes belong to the shared runtime.
    let otel_enabled = server.telemetry.enabled();
    private_mcp_router(
        server,
        ServiceIdentity::new("grafana", "Grafana", "observability")
            .expect("static Grafana identity is valid"),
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
        .map(|value| value.parse())
        .transpose()?
        .unwrap_or(30_000);
    Ok(TelemetryConfig {
        endpoint: env::var("OTEL_ENDPOINT").unwrap_or_default(),
        bearer_token: env::var("OTEL_BEARER_TOKEN").unwrap_or_default(),
        environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
        service_name: env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "briareus-grafana".into()),
        scope: "grafana".into(),
        namespace: env::var("OTEL_NAMESPACE").unwrap_or_else(|_| "briareus".into()),
        metric_interval: std::time::Duration::from_millis(metric_interval),
    })
}

async fn start_telemetry() -> anyhow::Result<Telemetry> {
    let config = telemetry_config()?;
    // The official OTLP blocking HTTP exporter owns a nested runtime.
    // Initialize it off Tokio worker threads to avoid a blocking-runtime drop panic.
    Ok(tokio::task::spawn_blocking(move || Telemetry::start(config)).await??)
}

async fn prepare_provider_services(
    token: &str,
) -> anyhow::Result<(GrafanaApi<ProviderAccountStore>, Router)> {
    let directory = ProviderAccountStore::from_env(ProviderHand::Grafana).await?;
    let owner_management = provider_accounts_router(directory.clone(), token)?;
    // Reuse provider HTTP connection pools only after every account lookup;
    // zero disables pooling. Bounded to avoid uncontrolled per-account memory.
    let configured_capacity = env::var("RUST_PROVIDER_HTTP_CACHE_ENTRIES").ok();
    let cache_entries = configured_http_cache_capacity(configured_capacity.as_deref())?;
    Ok((GrafanaApi::new(directory, cache_entries), owner_management))
}

fn grafana_catalog_provider(server: &GrafanaHand) -> briareus_guidance::admin::CatalogProvider {
    let policy = server.policy.clone();
    let tools = server.tool_router.list_all();
    Arc::new(move || {
        let policy = policy.clone();
        let tools = tools.clone();
        Box::pin(async move {
            let current = policy
                .read()
                .await
                .map_err(|_| axum::http::StatusCode::SERVICE_UNAVAILABLE)?;
            let visible = catalog_projection(tools, &current, false);
            Ok(visible
                .tools
                .iter()
                .map(|tool| briareus_guidance::help::choice(&tool))
                .collect())
        })
    })
}

fn grafana_guidance_authority(token: &str) -> anyhow::Result<Authority> {
    Authority::new(
        token,
        &env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
        "grafana",
    )
    .ok_or_else(|| anyhow::anyhow!("Grafana guidance authority unavailable"))
}

async fn configure_grafana_guidance(
    server: &mut GrafanaHand,
    token: &str,
) -> anyhow::Result<Option<briareus_guidance::admin::GuidanceAdmin>> {
    let mut guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        "grafana_hand",
        token,
        "Call get_help for Grafana guidance.",
        include_str!("../README.md"),
        Vec::new(),
    )
    .await?;
    if let Some(admin) = &mut guidance {
        admin.catalog = Some(grafana_catalog_provider(server));
        let authority = grafana_guidance_authority(token)?;
        server.user_guidance = Some((admin.repository.clone(), authority));
    }
    Ok(guidance)
}

fn grafana_router(server: GrafanaHand, management: Router, owner_management: Router) -> Router {
    let settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    let app = router(
        server,
        settings,
        env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
    )
    .merge(management)
    .merge(owner_management);
    app
}

async fn prepare_application(
    api: GrafanaApi<ProviderAccountStore>,
    owner_management: Router,
    token: &str,
    telemetry: Telemetry,
) -> anyhow::Result<Router> {
    let policy = crate::policy_store::PolicyStore::from_env().await?;
    let management = policy.router(token)?;
    let mut server = GrafanaHand::new(api, telemetry, policy)?;
    let guidance = configure_grafana_guidance(&mut server, token).await?;
    let app = grafana_router(server, management, owner_management);
    Ok(if let Some(admin) = guidance {
        app.merge(admin.router("/internal/grafana/v1/guidance"))
    } else {
        app
    })
}

fn listen_address() -> anyhow::Result<SocketAddr> {
    // A private loopback listener is the safe local default. An isolated
    // container may opt into its private network interface explicitly.
    let port = env::var("PORT")
        .ok()
        .map(|value| value.parse::<u16>())
        .transpose()?
        .unwrap_or(DEFAULT_PORT);
    let host = env::var("BIND_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    Ok(SocketAddr::new(host.parse::<IpAddr>()?, port))
}

fn discovery_registry() -> anyhow::Result<Option<DiscoveryRegistry>> {
    let config = DiscoveryConfig {
        enabled: matches!(
            env::var("RUST_MCP_DISCOVERY_ENABLED").as_deref(),
            Ok("true")
        ),
        valkey_url: env::var("VALKEY_URL").unwrap_or_else(|_| "redis://valkey:6379/0".into()),
        username: env::var("VALKEY_USERNAME").unwrap_or_else(|_| "default".into()),
        password: env::var("VALKEY_PASSWORD").unwrap_or_default(),
        namespace: env::var("VALKEY_NAMESPACE").unwrap_or_else(|_| "briareus:v1".into()),
        environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
    };
    let identity = ServiceIdentity::new("grafana", "Grafana", "observability")?;
    Ok(DiscoveryRegistry::new(
        config,
        &identity,
        &Uuid::new_v4().simple().to_string(),
    )?)
}

struct DiscoveryRuntime {
    stop: watch::Sender<bool>,
    registration: Option<tokio::task::JoinHandle<()>>,
}

async fn start_discovery() -> anyhow::Result<DiscoveryRuntime> {
    let registry = discovery_registry()?;
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(registry) = registry {
        // Fail closed: never claim Gateway readiness before this actual lease exists.
        registry.announce().await?;
        Some(Arc::new(registry).launch(receiver))
    } else {
        None
    };
    Ok(DiscoveryRuntime { stop, registration })
}

async fn stop_discovery(runtime: DiscoveryRuntime) {
    let _ = runtime.stop.send(true);
    if let Some(registration) = runtime.registration {
        let _ = registration.await;
    }
}

async fn stop_telemetry(telemetry: Telemetry) {
    // SDK shutdown contains blocking exporter waits. Do not block Tokio threads.
    let _ = tokio::task::spawn_blocking(move || telemetry.shutdown()).await;
}

pub async fn run() -> anyhow::Result<()> {
    // Intentionally no fallback to guest privileges or a baked-in service token.
    let token = env::var("BRIAREUS_SERVICE_TOKEN").unwrap_or_default();
    let (api, owner_management) = prepare_provider_services(&token).await?;
    let telemetry = start_telemetry().await?;
    let app = prepare_application(api, owner_management, &token, telemetry.clone()).await?;
    let listen = listen_address()?;
    let discovery = start_discovery().await?;
    let listener = tokio::net::TcpListener::bind(listen).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    stop_discovery(discovery).await;
    stop_telemetry(telemetry).await;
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
mod catalog_policy_contracts {
    use super::*;
    use briareus_grafana_policy::{Policy, PolicyUpdate};

    fn published<'a>(
        tools: &'a [rmcp::model::Tool],
        policy: &Policy,
    ) -> std::collections::BTreeSet<&'a str> {
        tools
            .iter()
            .filter(|tool| policy.publishes_name(tool.name.as_ref()))
            .map(|tool| tool.name.as_ref())
            .collect()
    }

    fn disabled_prometheus() -> Policy {
        let policy = Policy::core_read_only();
        PolicyUpdate {
            disabled_tools: vec!["grafana_query_prometheus".to_owned()],
            ..PolicyUpdate::from(&policy)
        }
        .apply(&policy)
        .unwrap()
    }

    #[test]
    fn registered_tool_catalog_tracks_owner_policy_and_rejects_stale_callers() {
        let tools = GrafanaHand::tool_router().list_all();
        assert_eq!(tools.len(), 149);
        let policy = Policy::core_read_only();
        let initial = published(&tools, &policy);
        assert_eq!(initial.len(), 35);
        assert!(initial.contains("grafana_query_prometheus"));
        assert!(!initial.contains("grafana_query_loki_logs"));
        assert!(initial.contains("grafana_alerting_routing_write"));
        let write = tools
            .iter()
            .find(|tool| tool.name == "grafana_alerting_routing_write")
            .unwrap();
        assert!(!crate::policy::allows_call(&policy, write, None));
    }

    #[test]
    fn cached_catalog_does_not_override_disabled_invocation() {
        let tools = GrafanaHand::tool_router().list_all();
        let policy = disabled_prometheus();
        assert!(published(&tools, &policy).contains("grafana_query_prometheus"));
        assert!(published(&tools, &policy).contains("grafana_run_panel_query"));
        assert!(!policy.allows_name("grafana_query_prometheus"));
        assert!(!policy.allows_name("grafana_run_panel_query"));
        let stale = tools
            .iter()
            .find(|tool| tool.name == "grafana_query_prometheus")
            .unwrap();
        assert!(!crate::policy::allows_call(&policy, stale, None));
    }

    #[test]
    fn current_revision_is_required_to_reenable_a_disabled_tool() {
        let policy = disabled_prometheus();
        let tools = GrafanaHand::tool_router().list_all();
        let stale = PolicyUpdate {
            revision: 1,
            default_write_permission: briareus_grafana_policy::WritePermission::Allow,
            ..PolicyUpdate::from(&policy)
        };
        assert!(stale.apply(&policy).is_err());
        let enabled = PolicyUpdate {
            disabled_tools: vec![],
            ..PolicyUpdate::from(&policy)
        }
        .apply(&policy)
        .unwrap();
        assert!(published(&tools, &enabled).contains("grafana_query_prometheus"));
        assert!(published(&tools, &enabled).contains("grafana_run_panel_query"));
    }
}
