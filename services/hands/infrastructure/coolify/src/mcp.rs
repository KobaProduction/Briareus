//! Native MCP wire boundary; preserve the FastMCP contract without a Python process.
use crate::{api::CoolifyApi, operations::Operation, variables::Confirmations};
use axum::{Router, routing::get};
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use briareus_hand_core::{
    DiscoveryConfig, DiscoveryRegistry, HandError, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_provider_accounts::{ProviderAccountStore, ProviderHand, provider_accounts_router};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Instant,
};
use tokio::sync::watch;
use uuid::Uuid;

pub const SKILL: &str = include_str!("skills/coolify-deployment-workflow/SKILL.md");
const SKILL_URI: &str = "skill://coolify-deployment-workflow/SKILL.md";
const MANIFEST_URI: &str = "skill://coolify-deployment-workflow/_manifest";
const INSTRUCTIONS: &str = "Before Coolify infrastructure, Compose or deployment tasks, call get_help({}) for the bundled workflow. Read mandatory source rules for the task, inspect actual resource state and permissions; deployment requests need explicit authorization.";
const PROMPT_DESCRIPTION: &str =
    "Load the locally packaged Briareus workflow, independent of external Git.";
fn catalog() -> Vec<Tool> {
    serde_json::from_str(include_str!("tools.json")).expect("static Coolify tool catalog")
}
fn skill() -> Skill {
    serde_json::from_value(json!({
        "uri": SKILL_URI,
        "frontmatter": {
            "name": "coolify-deployment-workflow",
            "description": "Operate Briareus Coolify MCP safely with account-scoped read, logs, variables and authorized deployment tools."
        },
        "resources": [{"uri":SKILL_URI,"digest":format!("sha256:{}",sha256_hex(SKILL.as_bytes())),"size":SKILL.len()}]
    })).expect("static skill manifest")
}
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn fingerprint_sources() -> [&'static [u8]; 8] {
    [
        include_bytes!("tools.json").as_slice(),
        include_bytes!("api.rs").as_slice(),
        include_bytes!("logs.rs").as_slice(),
        include_bytes!("variables.rs").as_slice(),
        include_bytes!("operations.rs").as_slice(),
        include_bytes!("mcp.rs").as_slice(),
        include_bytes!("../Cargo.lock").as_slice(),
        SKILL.as_bytes(),
    ]
}

fn source_fingerprint() -> String {
    let mut hasher = Sha256::new();
    for bytes in fingerprint_sources() {
        hasher.update(bytes);
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("src-{}", &digest[..12])
}

fn version() -> String {
    let revision = env::var("SOURCE_COMMIT").unwrap_or_default();
    let revision = revision.trim();
    if (7..=40).contains(&revision.len()) && revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!(
            "git-{}",
            revision[..revision.len().min(12)].to_ascii_lowercase()
        )
    } else {
        source_fingerprint()
    }
}
fn error_text(error: &HandError, permission: &str) -> String {
    match error.root_cause(){
 HandError::Forbidden=>format!("Coolify HTTP 403 Forbidden: required API token permission '{permission}' for this operation, plus access to the selected resource. The token may lack that permission or may be blocked by its resource scope or owner restrictions. Check Coolify > Keys & Tokens > API Tokens > Edit > Permissions and Access. Also verify the token owner's role, team, resource scope and API IP allowlist. Do not enable root/write/delete to fix a read or deploy permission failure."),
 HandError::Unauthorized=>"Coolify HTTP 401 Unauthorized: the selected API token is invalid, expired or unavailable; check the configured account and its token.".into(),
 HandError::UpstreamStatus(code)=>format!("Coolify HTTP {code}"),
 other=>other.to_string(),
 }
}
#[derive(Clone)]
struct CoolifyHand {
    api: Arc<CoolifyApi<ProviderAccountStore>>,
    telemetry: Telemetry,
    version: String,
    user_guidance: Option<(GuidanceRepository, Authority)>,
}
impl CoolifyHand {
    fn new(api: CoolifyApi<ProviderAccountStore>, telemetry: Telemetry) -> Self {
        Self {
            api: Arc::new(api),
            telemetry,
            version: version(),
            user_guidance: None,
        }
    }
}
fn rejected_tool_call(
    telemetry: &Telemetry,
    name: &str,
    error: HandError,
    started: Instant,
) -> CallToolResponse {
    let safe_name = if catalog().iter().any(|tool| tool.name == name) {
        name
    } else {
        "unknown_tool"
    };
    let failed: Result<Value, HandError> = Err(error);
    telemetry.record_outcome("coolify", safe_name, started, failed.as_ref().map(|_| ()));
    CallToolResponse::Complete(CallToolResult::error(vec![ContentBlock::text(
        "invalid tool name or arguments",
    )]))
}

fn successful_tool_reply(op: &Operation, name: &str, value: Value) -> CallToolResult {
    let text = if name == "read_project_workflow" {
        SKILL.to_owned()
    } else {
        value.to_string()
    };
    let mut reply = CallToolResult::success(vec![ContentBlock::text(text)]);
    reply.structured_content = Some(if op.wrapped() {
        json!({"result":value})
    } else {
        value
    });
    reply
}

fn tool_reply(op: &Operation, name: &str, result: Result<Value, HandError>) -> CallToolResponse {
    let reply = match result {
        Ok(value) => successful_tool_reply(op, name, value),
        Err(error) => CallToolResult::error(vec![ContentBlock::text(error_text(
            &error,
            op.permission(),
        ))]),
    };
    CallToolResponse::Complete(reply)
}

async fn coolify_help(
    hand: &CoolifyHand,
    args: serde_json::Map<String, Value>,
    context: &RequestContext<RoleServer>,
) -> Result<CallToolResponse, ErrorData> {
    let response = unified_help::resolve_with_user(
        unified_help::Guide {
            uri: SKILL_URI,
            markdown: SKILL,
        },
        args,
        context,
        hand.user_guidance
            .as_ref()
            .map(|(repo, authority)| (repo, authority)),
        &catalog(),
    )
    .await?;
    Ok(CallToolResponse::Complete(CallToolResult::structured(
        response,
    )))
}

impl ServerHandler for CoolifyHand {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .enable_skills()
                .build(),
        )
        .with_server_info(Implementation::new("coolify", self.version.clone()))
        .with_instructions(INSTRUCTIONS)
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            catalog()
                .into_iter()
                .chain(std::iter::once(unified_help::tool()))
                .collect(),
        ))
    }
    async fn list_skills(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListSkillsResult, ErrorData> {
        Ok(ListSkillsResult::with_all_items(vec![skill()]))
    }
    async fn get_skill(
        &self,
        request: GetSkillRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetSkillResult, ErrorData> {
        if request.uri != SKILL_URI {
            return Err(ErrorData::invalid_params("unknown workflow skill", None));
        }
        Ok(GetSkillResult::new(skill()))
    }
    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(
            serde_json::from_str(include_str!("resources.json")).expect("static resources"),
        ))
    }
    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::with_all_items(
            serde_json::from_str(include_str!("resource_templates.json"))
                .expect("static templates"),
        ))
    }
    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let (mime,text)=match request.uri.as_str(){
    SKILL_URI=>("text/markdown",SKILL.to_owned()),
    MANIFEST_URI=>("application/json",serde_json::to_string_pretty(&json!({"skill":"coolify-deployment-workflow","files":[{"path":"SKILL.md","size":SKILL.len(),"hash":format!("sha256:{}",sha256_hex(SKILL.as_bytes()))}]})).expect("manifest serializes")),
    _=>return Err(ErrorData::resource_not_found("unknown workflow resource",None)),
  };
        let content: ResourceContents =
            serde_json::from_value(json!({"uri":request.uri,"mimeType":mime,"text":text}))
                .expect("static workflow response");
        Ok(ReadResourceResult::new(vec![content]).into())
    }
    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(
            serde_json::from_str(include_str!("prompts.json")).expect("static prompts"),
        ))
    }
    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        if request.name != "project_workflow"
            || request.arguments.as_ref().is_some_and(|v| !v.is_empty())
        {
            return Err(ErrorData::invalid_params(
                "unknown workflow prompt or unexpected arguments",
                None,
            ));
        }
        Ok(
            GetPromptResult::new(vec![PromptMessage::new_text(Role::User, SKILL)])
                .with_description(PROMPT_DESCRIPTION)
                .into(),
        )
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name.as_ref() == unified_help::TOOL {
            return coolify_help(self, request.arguments.unwrap_or_default(), &context).await;
        }
        let started = Instant::now();
        let name = request.name.as_ref();
        let arguments = request.arguments.unwrap_or_default();
        let args = Value::Object(arguments.clone());
        let op = match Operation::parse(name, args) {
            Ok(op) => op,
            Err(error) => return Ok(rejected_tool_call(&self.telemetry, name, error, started)),
        };
        let result = self
            .telemetry
            .instrument_tool("coolify", name, started, op.execute(&self.api))
            .await;
        let mut response = tool_reply(&op, name, result);
        briareus_guidance::apply_owner_hints!(self, &context, name, &arguments, &mut response);
        Ok(response)
    }
}
const DEFAULT_PORT: u16 = 8000;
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

fn router(server: CoolifyHand, settings: PrivateMcpSettings, environment: String) -> Router {
    // Provider-specific internal diagnostics are secret-safe. MCP transport and
    // readiness/identity routes belong to the shared runtime.
    let otel_enabled = server.telemetry.enabled();
    private_mcp_router(
        server,
        ServiceIdentity::new("coolify", "Coolify", "infrastructure")
            .expect("static Coolify identity is valid"),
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

fn configured_confirmations() -> anyhow::Result<Confirmations> {
    let ttl = env::var("COOLIFY_READ_CONFIRM_TTL_SECONDS")
        .ok()
        .map(|value| value.parse::<u64>())
        .transpose()?
        .unwrap_or(120);
    let capacity = env::var("COOLIFY_READ_CONFIRM_MAX_PENDING")
        .ok()
        .map(|value| value.parse::<usize>())
        .transpose()?
        .unwrap_or(256);
    Confirmations::new(ttl, capacity)
}

fn telemetry_settings() -> anyhow::Result<TelemetryConfig> {
    let interval = env::var("OTEL_METRIC_EXPORT_INTERVAL_MS")
        .ok()
        .map(|value| value.parse::<u64>())
        .transpose()?
        .unwrap_or(30_000);
    Ok(TelemetryConfig {
        endpoint: env::var("OTEL_ENDPOINT").unwrap_or_default(),
        bearer_token: env::var("OTEL_BEARER_TOKEN").unwrap_or_default(),
        environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
        service_name: env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "briareus-coolify".into()),
        scope: "coolify".into(),
        namespace: env::var("OTEL_NAMESPACE").unwrap_or_else(|_| "briareus".into()),
        metric_interval: std::time::Duration::from_millis(interval),
    })
}

fn private_settings() -> PrivateMcpSettings {
    PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    )
}

fn listen_address() -> anyhow::Result<SocketAddr> {
    let port = env::var("PORT")
        .ok()
        .map(|value| value.parse::<u16>())
        .transpose()?
        .unwrap_or(DEFAULT_PORT);
    // Private loopback by default; isolated containers may explicitly bind an interface.
    let host = env::var("BIND_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    Ok(SocketAddr::new(host.parse::<IpAddr>()?, port))
}

fn discovery_settings() -> DiscoveryConfig {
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

async fn start_discovery()
-> anyhow::Result<(watch::Sender<bool>, Option<tokio::task::JoinHandle<()>>)> {
    let discovery = DiscoveryRegistry::new(
        discovery_settings(),
        &ServiceIdentity::new("coolify", "Coolify", "infrastructure")?,
        &Uuid::new_v4().simple().to_string(),
    )?;
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        // Fail closed: the lease must exist before the private listener starts.
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    Ok((stop, registration))
}

async fn serve_registered(app: Router) -> anyhow::Result<()> {
    let (discovery_stop, registration) = start_discovery().await?;
    let listener = tokio::net::TcpListener::bind(listen_address()?).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    let _ = discovery_stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    Ok(())
}

async fn start_telemetry() -> anyhow::Result<Telemetry> {
    // Official OTLP exporter owns a nested blocking runtime.
    let config = telemetry_settings()?;
    Ok(tokio::task::spawn_blocking(move || Telemetry::start(config)).await??)
}

async fn coolify_admin(
    token: &str,
) -> anyhow::Result<Option<briareus_guidance::admin::GuidanceAdmin>> {
    let tools = catalog()
        .into_iter()
        .map(|tool| briareus_guidance::help::choice(&tool))
        .collect();
    let guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        "coolify_hand",
        &token,
        INSTRUCTIONS,
        SKILL,
        tools,
    )
    .await?;
    Ok(guidance)
}

async fn attach_guidance(
    hand: CoolifyHand,
    token: &str,
) -> anyhow::Result<(CoolifyHand, Option<briareus_guidance::admin::GuidanceAdmin>)> {
    let guidance = coolify_admin(token).await?;
    let mut hand = hand;
    if let Some(admin) = &guidance {
        let authority = Authority::new(
            &token,
            &env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
            "coolify",
        )
        .ok_or_else(|| anyhow::anyhow!("Coolify guidance authority unavailable"))?;
        hand.user_guidance = Some((admin.repository.clone(), authority));
    }
    Ok((hand, guidance))
}

fn coolify_app(
    hand: CoolifyHand,
    owner_management: axum::Router,
    guidance: Option<briareus_guidance::admin::GuidanceAdmin>,
) -> axum::Router {
    let app = router(
        hand,
        private_settings(),
        env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
    )
    .merge(owner_management);
    let app = if let Some(admin) = guidance {
        app.merge(admin.router("/internal/coolify/v1/guidance"))
    } else {
        app
    };
    app
}

pub async fn run() -> anyhow::Result<()> {
    // All credentials and owner accounts must come from the configured authority.
    let token = env::var("BRIAREUS_SERVICE_TOKEN").unwrap_or_default();
    let directory = ProviderAccountStore::from_env(ProviderHand::Coolify).await?;
    let owner_management = provider_accounts_router(directory.clone(), &token)?;
    let capacity = env::var("RUST_PROVIDER_HTTP_CACHE_ENTRIES").ok();
    let cache_entries = configured_http_cache_capacity(capacity.as_deref())?;
    let api = CoolifyApi::new(directory, cache_entries, configured_confirmations()?);
    let telemetry = start_telemetry().await?;
    let hand = CoolifyHand::new(api, telemetry.clone());
    let (hand, guidance) = attach_guidance(hand, &token).await?;
    let app = coolify_app(hand, owner_management, guidance);
    serve_registered(app).await?;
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
