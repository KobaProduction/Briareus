//! Composition root: resolve configuration, construct adapters and own listener lifecycle.
use crate::{
    application::node_registration::{NodeRole, ensure_node_role},
    config::{
        DetailCaptureConfig, GatewayConfig, GatewayMode, IdentityConfig, PrivateIdentityConfig,
        RuntimeConfig,
    },
    infrastructure::{
        discovery::GatewayDirectory, oidc_client, telemetry::GatewayTelemetry,
        zitadel::ZitadelRoleProvisioner,
    },
    presentation::{
        auth::GatewayAuth,
        browser_sessions,
        http::{AppState, app},
        identity_routes,
        mcp::McpGateway,
        proxy::Proxy,
    },
};
use std::{net::SocketAddr, time::Duration};

struct StartupTelemetryGuard(Option<GatewayTelemetry>);

impl StartupTelemetryGuard {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for StartupTelemetryGuard {
    fn drop(&mut self) {
        if let Some(telemetry) = self.0.take() {
            telemetry.shutdown();
        }
    }
}

fn panel_proxy(origin: Option<&str>, name: &'static str) -> anyhow::Result<Option<Proxy>> {
    origin.map(|origin| Proxy::new(origin, name)).transpose()
}

struct PanelProxies {
    api: Option<Proxy>,
    ui: Option<Proxy>,
}

#[derive(Default)]
struct IdentityServices {
    identity: Option<identity_routes::IdentityRoutes>,
    sessions: Option<browser_sessions::BrowserSessions>,
}

struct SecurityServices {
    auth: GatewayAuth,
    identity: IdentityServices,
}

struct BrowserClientConfiguration {
    issuer: String,
    origin: String,
    host: String,
    client_id: String,
    callback: String,
}

struct BrowserClient {
    client: oidc_client::GatewayOidcClient,
    issuer: String,
    origin: String,
    host: String,
}

struct GatewayDependencies {
    proxies: PanelProxies,
    auth: GatewayAuth,
    directory: GatewayDirectory,
    identity: IdentityServices,
    mcp: McpGateway,
    telemetry: crate::infrastructure::telemetry::GatewayTelemetry,
}

struct PreparedGateway {
    state: AppState,
    address: SocketAddr,
    telemetry: GatewayTelemetry,
    shutdown_guard: StartupTelemetryGuard,
}

fn panel_proxies(runtime: &RuntimeConfig) -> anyhow::Result<PanelProxies> {
    Ok(PanelProxies {
        api: panel_proxy(runtime.api.as_deref(), "control-panel-api")?,
        ui: panel_proxy(runtime.ui.as_deref(), "control-panel-ui")?,
    })
}

fn validate_deployed_auth(
    mode: GatewayMode,
    auth: &GatewayAuth,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<()> {
    if mode != GatewayMode::Test && auth.verifier.is_none() {
        telemetry.record_startup_failure("oidc_verifier", "missing");
        anyhow::bail!("Deployed Gateway requires OIDC verifier");
    }
    Ok(())
}

fn validate_deployed_identity(
    mode: GatewayMode,
    identity: &IdentityServices,
) -> anyhow::Result<()> {
    if mode != GatewayMode::Test {
        anyhow::ensure!(
            identity.identity.is_some() && identity.sessions.is_some(),
            "Deployed Gateway requires private identity and browser sessions"
        );
    }
    Ok(())
}

fn required_issuer(auth: &GatewayAuth, telemetry: &GatewayTelemetry) -> anyhow::Result<String> {
    auth.issuer().map(str::to_owned).ok_or_else(|| {
        telemetry.record_startup_failure("oidc_client", "missing_issuer");
        anyhow::anyhow!("OIDC issuer required")
    })
}

fn required_public_origin(
    auth: &GatewayAuth,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<String> {
    auth.public_origin().map(str::to_owned).ok_or_else(|| {
        telemetry.record_startup_failure("oidc_client", "missing_public_origin");
        anyhow::anyhow!("Public origin required")
    })
}

fn required_public_host(
    auth: &GatewayAuth,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<String> {
    auth.public_host().map(str::to_owned).ok_or_else(|| {
        telemetry.record_startup_failure("oidc_client", "missing_public_host");
        anyhow::anyhow!("Public host required")
    })
}

fn browser_client_id(
    auth: &GatewayAuth,
    private: &PrivateIdentityConfig,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<String> {
    let client_id = &private.browser_client_id;
    if Some(client_id.as_str()) == auth.audience() {
        telemetry.record_startup_failure("oidc_client", "client_audience_collision");
        anyhow::bail!("OIDC client and API audience must be independent");
    }
    Ok(client_id.clone())
}

fn browser_client_configuration(
    auth: &GatewayAuth,
    private: &PrivateIdentityConfig,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<BrowserClientConfiguration> {
    let issuer = required_issuer(auth, telemetry)?;
    let origin = required_public_origin(auth, telemetry)?;
    let host = required_public_host(auth, telemetry)?;
    let client_id = browser_client_id(auth, private, telemetry)?;
    let callback = format!("{origin}{}", browser_sessions::CALLBACK);
    Ok(BrowserClientConfiguration {
        issuer,
        origin,
        host,
        client_id,
        callback,
    })
}

async fn discover_oidc_client(
    auth: &GatewayAuth,
    configuration: &BrowserClientConfiguration,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<oidc_client::GatewayOidcClient> {
    let verifier = auth.verifier.as_ref().ok_or_else(|| {
        telemetry.record_startup_failure("oidc_verifier", "missing");
        anyhow::anyhow!("OIDC verifier required")
    })?;
    oidc_client::GatewayOidcClient::discover(
        oidc_client::OidcBrowserRegistration {
            issuer: &configuration.issuer,
            client_id: &configuration.client_id,
            callback: &configuration.callback,
        },
        auth.scopes(),
        auth.browser_project_audience(),
        verifier.clone(),
    )
    .await
    .inspect_err(|_| telemetry.record_startup_failure("oidc_client", "discovery"))
}

async fn discover_browser_client(
    auth: &GatewayAuth,
    private: &PrivateIdentityConfig,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<BrowserClient> {
    let configuration = browser_client_configuration(auth, private, telemetry)?;
    let client = discover_oidc_client(auth, &configuration, telemetry).await?;
    Ok(BrowserClient {
        client,
        issuer: configuration.issuer,
        origin: configuration.origin,
        host: configuration.host,
    })
}

fn build_identity_routes(
    auth: &GatewayAuth,
    node: &str,
    private: &PrivateIdentityConfig,
) -> anyhow::Result<identity_routes::IdentityRoutes> {
    identity_routes::IdentityRoutes::new(auth, node, private.service_token.clone())
}

fn build_browser_sessions(
    browser: BrowserClient,
    telemetry: &GatewayTelemetry,
) -> browser_sessions::BrowserSessions {
    let BrowserClient {
        client,
        issuer,
        origin,
        host,
    } = browser;
    let service = crate::application::browser_session::BrowserSessionService::new(
        client,
        issuer,
        oidc_client::random_session_id,
    );
    browser_sessions::BrowserSessions::new(service, origin, host, telemetry.clone())
}

async fn initialize_identity_services(
    auth: &GatewayAuth,
    node: &str,
    private: Option<&PrivateIdentityConfig>,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<IdentityServices> {
    let Some(private) = private else {
        return Ok(IdentityServices::default());
    };
    let browser = discover_browser_client(auth, private, telemetry).await?;
    let identity = build_identity_routes(auth, node, private)?;
    let sessions = build_browser_sessions(browser, telemetry);
    Ok(IdentityServices {
        identity: Some(identity),
        sessions: Some(sessions),
    })
}

fn node_provisioning(
    auth: &GatewayAuth,
    node: &str,
    token: &str,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<(ZitadelRoleProvisioner, NodeRole)> {
    let issuer = auth.issuer().ok_or_else(|| {
        telemetry.record_startup_failure("oidc_provisioning", "missing_issuer");
        anyhow::anyhow!("OIDC issuer required")
    })?;
    let audience = auth.audience().ok_or_else(|| {
        telemetry.record_startup_failure("oidc_provisioning", "missing_audience");
        anyhow::anyhow!("OIDC audience required")
    })?;
    let role = NodeRole::new(audience, node).inspect_err(|_| {
        telemetry.record_startup_failure("oidc_provisioning", "invalid_node_role");
    })?;
    let provisioner = ZitadelRoleProvisioner::new(issuer, token).inspect_err(|_| {
        telemetry.record_startup_failure("oidc_provisioning", "client_configuration");
    })?;
    Ok((provisioner, role))
}

async fn provision_node_if_required(
    mode: GatewayMode,
    token: Option<&str>,
    auth: &GatewayAuth,
    node: &str,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<()> {
    if mode == GatewayMode::Test && token.is_none() {
        return Ok(());
    }
    let token = token.ok_or_else(|| {
        telemetry.record_startup_failure("oidc_provisioning", "missing_token");
        anyhow::anyhow!("OIDC_PROVISIONING_TOKEN is required")
    })?;
    let (provisioner, role) = node_provisioning(auth, node, token, telemetry)?;
    ensure_node_role(&provisioner, &role)
        .await
        .inspect_err(|_| {
            telemetry.record_startup_failure("oidc_provisioning", "role_registration");
        })?;
    Ok(())
}

fn mandatory_mcp_journal(path: &std::path::Path) -> anyhow::Result<McpGateway> {
    McpGateway::new(path, crate::presentation::mcp::AUDIT_MAX_BYTES)
}

async fn start_telemetry(
    config: briareus_telemetry::TelemetryConfig,
) -> anyhow::Result<crate::infrastructure::telemetry::GatewayTelemetry> {
    Ok(tokio::task::spawn_blocking(move || {
        crate::infrastructure::telemetry::GatewayTelemetry::start(config)
    })
    .await??)
}

fn build_app_state(
    runtime: RuntimeConfig,
    commit: String,
    websocket_max_bytes: usize,
    dependencies: GatewayDependencies,
) -> AppState {
    AppState {
        telemetry: dependencies.telemetry.clone(),
        mode: runtime.mode,
        node: runtime.node,
        commit,
        websocket_max_bytes,
        api: dependencies.proxies.api,
        ui: dependencies.proxies.ui,
        auth: dependencies.auth,
        identity: dependencies.identity.identity,
        sessions: dependencies.identity.sessions,
        directory: dependencies.directory,
        mcp: dependencies.mcp,
    }
}

async fn initialize_security_services(
    runtime: &RuntimeConfig,
    auth: &GatewayAuth,
    private: Option<&PrivateIdentityConfig>,
    provisioning_token: Option<&str>,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<IdentityServices> {
    let identity = initialize_identity_services(auth, &runtime.node, private, telemetry).await?;
    validate_deployed_identity(runtime.mode, &identity)?;
    provision_node_if_required(
        runtime.mode,
        provisioning_token,
        auth,
        &runtime.node,
        telemetry,
    )
    .await?;
    Ok(identity)
}

fn gateway_dependencies(
    proxies: PanelProxies,
    security: SecurityServices,
    directory: GatewayDirectory,
    mcp: McpGateway,
    telemetry: crate::infrastructure::telemetry::GatewayTelemetry,
) -> GatewayDependencies {
    GatewayDependencies {
        proxies,
        auth: security.auth,
        directory,
        identity: security.identity,
        mcp,
        telemetry,
    }
}

struct GatewayServices {
    runtime: RuntimeConfig,
    commit: String,
    websocket_max_bytes: usize,
    address: SocketAddr,
    dependencies: GatewayDependencies,
    telemetry: GatewayTelemetry,
    shutdown_guard: StartupTelemetryGuard,
}

struct GatewayLaunch {
    runtime: RuntimeConfig,
    commit: String,
    websocket_max_bytes: usize,
}

impl GatewayLaunch {
    fn new(runtime: RuntimeConfig, commit: String, websocket_max_bytes: usize) -> Self {
        Self {
            runtime,
            commit,
            websocket_max_bytes,
        }
    }

    fn finish(
        self,
        dependencies: GatewayDependencies,
        telemetry: GatewayTelemetry,
        shutdown_guard: StartupTelemetryGuard,
    ) -> GatewayServices {
        GatewayServices {
            address: SocketAddr::new(self.runtime.ip, self.runtime.port),
            runtime: self.runtime,
            commit: self.commit,
            websocket_max_bytes: self.websocket_max_bytes,
            dependencies,
            telemetry,
            shutdown_guard,
        }
    }
}

fn build_gateway_directory(
    config: crate::config::DirectoryConfig,
) -> anyhow::Result<GatewayDirectory> {
    GatewayDirectory::new(briareus_service_catalog::builtin_services()?, config)
}

fn prepare_mcp_services(
    path: &std::path::Path,
    telemetry: &GatewayTelemetry,
    capture: DetailCaptureConfig,
    clickhouse: Option<crate::config::ClickHouseConfig>,
) -> anyhow::Result<McpGateway> {
    mandatory_mcp_journal(path)?
        .with_audit_telemetry(telemetry.clone())
        .with_details(&capture.node, capture.selection.as_deref())?
        .with_clickhouse(clickhouse, path)
}

fn prepare_gateway_auth(
    mode: GatewayMode,
    config: Option<IdentityConfig>,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<GatewayAuth> {
    let auth = GatewayAuth::new(config)
        .inspect_err(|_| {
            telemetry.record_startup_failure("oidc_verifier", "initialization");
        })?
        .with_telemetry(telemetry.clone());
    validate_deployed_auth(mode, &auth, telemetry)?;
    Ok(auth)
}

async fn prepare_gateway_security(
    runtime: &RuntimeConfig,
    auth: GatewayAuth,
    private: Option<&PrivateIdentityConfig>,
    provisioning_token: Option<&str>,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<SecurityServices> {
    let identity =
        initialize_security_services(runtime, &auth, private, provisioning_token, telemetry)
            .await?;
    Ok(SecurityServices { auth, identity })
}

fn gateway_guidance(config: &GatewayConfig) -> Option<briareus_guidance::Authority> {
    config.private_identity.as_ref().and_then(|private| {
        briareus_guidance::Authority::new(
            &private.service_token,
            &config.directory.environment,
            "analysis-g",
        )
    })
}

async fn gateway_security(
    runtime: &RuntimeConfig,
    auth: GatewayAuth,
    credentials: (Option<&PrivateIdentityConfig>, Option<&str>),
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<SecurityServices> {
    prepare_gateway_security(runtime, auth, credentials.0, credentials.1, telemetry).await
}

fn mcp_from_config(
    config: (
        std::path::PathBuf,
        DetailCaptureConfig,
        Option<crate::config::ClickHouseConfig>,
    ),
    telemetry: &GatewayTelemetry,
    guidance: Option<briareus_guidance::Authority>,
) -> anyhow::Result<McpGateway> {
    prepare_mcp_services(&config.0, telemetry, config.1, config.2)
        .map(|mcp| mcp.with_guidance(guidance))
}

async fn prepare_gateway_services(config: GatewayConfig) -> anyhow::Result<GatewayServices> {
    let guidance = gateway_guidance(&config);
    let runtime = config.runtime;
    let proxies = panel_proxies(&runtime)?;
    let telemetry = start_telemetry(config.telemetry).await?;
    let shutdown_guard = StartupTelemetryGuard(Some(telemetry.clone()));
    let auth = prepare_gateway_auth(runtime.mode, config.identity, &telemetry)?;
    let credentials = (
        config.private_identity.as_ref(),
        config.provisioning_token.as_deref(),
    );
    let security = gateway_security(&runtime, auth, credentials, &telemetry).await?;
    let directory = build_gateway_directory(config.directory)?;
    let mcp_config = (config.audit_root, config.detail_capture, config.clickhouse);
    let mcp = mcp_from_config(mcp_config, &telemetry, guidance)?;
    let dependencies = gateway_dependencies(proxies, security, directory, mcp, telemetry.clone());
    let launch = GatewayLaunch::new(runtime, config.commit, config.websocket_max_bytes);
    Ok(launch.finish(dependencies, telemetry, shutdown_guard))
}

async fn prepare_gateway() -> anyhow::Result<PreparedGateway> {
    let config = GatewayConfig::from_env()?;
    let services = prepare_gateway_services(config).await?;
    let state = build_app_state(
        services.runtime,
        services.commit,
        services.websocket_max_bytes,
        services.dependencies,
    );
    Ok(PreparedGateway {
        state,
        address: services.address,
        telemetry: services.telemetry,
        shutdown_guard: services.shutdown_guard,
    })
}

async fn serve_http(listener: tokio::net::TcpListener, state: AppState) -> anyhow::Result<()> {
    let (shutdown, notification) = tokio::sync::oneshot::channel();
    let server = axum::serve(listener, app(state))
        .with_graceful_shutdown(async move {
            let _ = notification.await;
        })
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => result?,
        _ = shutdown_signal() => {
            let _ = shutdown.send(());
            match tokio::time::timeout(Duration::from_secs(20), &mut server).await {
                Ok(result) => result?,
                Err(_) => eprintln!("Gateway shutdown drain deadline elapsed"),
            }
        }
    }
    Ok(())
}

async fn serve_gateway(prepared: PreparedGateway) -> anyhow::Result<()> {
    let PreparedGateway {
        state,
        address,
        telemetry,
        mut shutdown_guard,
    } = prepared;
    let listener = tokio::net::TcpListener::bind(address).await?;
    serve_http(listener, state).await?;
    tokio::task::spawn_blocking(move || telemetry.shutdown()).await?;
    shutdown_guard.disarm();
    Ok(())
}

pub async fn run() -> anyhow::Result<()> {
    let prepared = prepare_gateway().await?;
    serve_gateway(prepared).await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
