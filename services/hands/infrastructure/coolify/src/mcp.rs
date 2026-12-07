//! Native MCP wire boundary; preserve the FastMCP contract without a Python process.
use crate::{api::CoolifyApi, operations::Operation, variables::Confirmations};
use axum::{Router, routing::get};
use briareus_hand_core::{
    AuditReporter, AuditReporterConfig, DiscoveryConfig, DiscoveryRegistry, HandError,
    PanelAccountDirectory, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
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
const INSTRUCTIONS: &str = "Before Coolify infrastructure, Compose or deployment tasks, read skill://coolify-deployment-workflow/SKILL.md. Read mandatory source rules for the task, inspect actual resource state and permissions; deployment requests need explicit authorization.";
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
fn version() -> String {
    let revision = env::var("SOURCE_COMMIT").unwrap_or_default();
    let revision = revision.trim();
    if (7..=40).contains(&revision.len()) && revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!(
            "git-{}",
            revision[..revision.len().min(12)].to_ascii_lowercase()
        )
    } else {
        let mut hasher = Sha256::new();
        for bytes in [
            include_bytes!("tools.json").as_slice(),
            include_bytes!("api.rs").as_slice(),
            include_bytes!("logs.rs").as_slice(),
            include_bytes!("variables.rs").as_slice(),
            include_bytes!("operations.rs").as_slice(),
            include_bytes!("mcp.rs").as_slice(),
            include_bytes!("../Cargo.lock").as_slice(),
            SKILL.as_bytes(),
        ] {
            hasher.update(bytes);
        }
        let digest: String = hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!("src-{}", &digest[..12])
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
    api: Arc<CoolifyApi<PanelAccountDirectory>>,
    audit: AuditReporter,
    telemetry: Telemetry,
    version: String,
}
impl CoolifyHand {
    fn new(
        api: CoolifyApi<PanelAccountDirectory>,
        audit: AuditReporter,
        telemetry: Telemetry,
    ) -> Self {
        Self {
            api: Arc::new(api),
            audit,
            telemetry,
            version: version(),
        }
    }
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
        Ok(ListToolsResult::with_all_items(catalog()))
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
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let name = request.name.as_ref();
        let args = Value::Object(request.arguments.unwrap_or_default());
        let op = match Operation::parse(name, args) {
            Ok(op) => op,
            Err(error) => {
                let safe = if catalog().iter().any(|t| t.name == name) {
                    name
                } else {
                    "unknown_tool"
                };
                let result: Result<Value, HandError> = Err(error);
                self.telemetry.record_outcome(
                    "coolify",
                    safe,
                    started,
                    result.as_ref().map(|_| ()),
                );
                self.audit
                    .record_outcome("coolify", safe, "", started, &result);
                return Ok(CallToolResponse::Complete(CallToolResult::error(vec![
                    ContentBlock::text("invalid tool name or arguments"),
                ])));
            }
        };
        let result = self
            .telemetry
            .instrument_tool("coolify", name, started, op.execute(&self.api))
            .await;
        self.audit
            .record_outcome("coolify", name, op.account_id(), started, &result);
        let reply = match result {
            Ok(value) => {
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
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error_text(
                &error,
                op.permission(),
            ))]),
        };
        Ok(CallToolResponse::Complete(reply))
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

fn router(server: CoolifyHand, settings: PrivateMcpSettings, environment: String) -> Router {
    // Provider-specific internal diagnostics are secret-safe. MCP transport and
    // readiness/identity routes belong to the shared runtime.
    let audit = server.audit.clone();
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
    let directory = PanelAccountDirectory::new(&panel_url, &token, "coolify")?;
    // Reuse provider HTTP connection pools only after every account lookup;
    // zero disables pooling. Bounded to avoid uncontrolled per-account memory.
    let configured_capacity = env::var("RUST_PROVIDER_HTTP_CACHE_ENTRIES").ok();
    let cache_entries = configured_http_cache_capacity(configured_capacity.as_deref())?;
    let api = CoolifyApi::new(
        directory,
        cache_entries,
        Confirmations::new(
            env::var("COOLIFY_READ_CONFIRM_TTL_SECONDS")
                .ok()
                .map(|v| v.parse())
                .transpose()?
                .unwrap_or(120),
            env::var("COOLIFY_READ_CONFIRM_MAX_PENDING")
                .ok()
                .map(|v| v.parse())
                .transpose()?
                .unwrap_or(256),
        )?,
    );
    let audit_enabled = env::var("RUST_MCP_AUDIT_ENABLED").ok();
    let audit_capacity = env::var("RUST_MCP_AUDIT_QUEUE_ENTRIES").ok();
    let config = audit_config(audit_enabled.as_deref(), audit_capacity.as_deref())?;
    let audit = AuditReporter::start(&panel_url, &token, config)?;
    let telemetry_config = TelemetryConfig {
        endpoint: env::var("OTEL_ENDPOINT").unwrap_or_default(),
        bearer_token: env::var("OTEL_BEARER_TOKEN").unwrap_or_default(),
        environment: env::var("DEPLOYMENT_ENVIRONMENT").unwrap_or_default(),
        service_name: env::var("OTEL_SERVICE_NAME").unwrap_or_else(|_| "briareus-coolify".into()),
        scope: "coolify".into(),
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
    let server = CoolifyHand::new(api, audit.clone(), telemetry.clone());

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
        &ServiceIdentity::new("coolify", "Coolify", "infrastructure")?,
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
