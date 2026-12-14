//! Composition root: resolve configuration, construct adapters and own listener lifecycle.
use crate::{
    application::node_registration::{NodeRole, ensure_node_role},
    config::{GatewayConfig, GatewayMode, PrivateIdentityConfig},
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

async fn browser_identity(
    auth: &GatewayAuth,
    node: &str,
    private: Option<&PrivateIdentityConfig>,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<(
    Option<identity_routes::IdentityRoutes>,
    Option<browser_sessions::BrowserSessions>,
)> {
    let (identity, sessions) = if let Some(private) = private {
        let issuer = auth.issuer().ok_or_else(|| {
            telemetry.record_startup_failure("oidc_client", "missing_issuer");
            anyhow::anyhow!("OIDC issuer required")
        })?;
        let origin = auth.public_origin().ok_or_else(|| {
            telemetry.record_startup_failure("oidc_client", "missing_public_origin");
            anyhow::anyhow!("Public origin required")
        })?;
        let host = auth.public_host().ok_or_else(|| {
            telemetry.record_startup_failure("oidc_client", "missing_public_host");
            anyhow::anyhow!("Public host required")
        })?;
        let client_id = &private.browser_client_id;
        let verifier = auth.verifier.as_ref().ok_or_else(|| {
            telemetry.record_startup_failure("oidc_verifier", "missing");
            anyhow::anyhow!("OIDC verifier required")
        })?;
        if Some(client_id.as_str()) == auth.audience() {
            telemetry.record_startup_failure("oidc_client", "client_audience_collision");
            anyhow::bail!("OIDC client and API audience must be independent");
        }
        let client = oidc_client::GatewayOidcClient::discover(
            issuer,
            client_id,
            &format!("{origin}{}", browser_sessions::CALLBACK),
            auth.scopes(),
            auth.browser_project_audience(),
            verifier.clone(),
        )
        .await
        .inspect_err(|_| {
            telemetry.record_startup_failure("oidc_client", "discovery");
        })?;
        (
            Some(identity_routes::IdentityRoutes::new(
                auth,
                node,
                private.service_token.clone(),
            )?),
            Some(browser_sessions::BrowserSessions::new(
                crate::application::browser_session::BrowserSessionService::new(
                    client,
                    issuer.to_owned(),
                    oidc_client::random_session_id,
                ),
                origin.to_owned(),
                host.to_owned(),
                telemetry.clone(),
            )),
        )
    } else {
        (None, None)
    };
    Ok((identity, sessions))
}

async fn provision_gateway_role(
    auth: &GatewayAuth,
    node: &str,
    deployed: bool,
    token: Option<&str>,
    telemetry: &GatewayTelemetry,
) -> anyhow::Result<()> {
    if deployed || token.is_some() {
        let token = token.ok_or_else(|| {
            telemetry.record_startup_failure("oidc_provisioning", "missing_token");
            anyhow::anyhow!("OIDC_PROVISIONING_TOKEN is required")
        })?;
        let issuer = auth.issuer().ok_or_else(|| {
            telemetry.record_startup_failure("oidc_provisioning", "missing_issuer");
            anyhow::anyhow!("OIDC issuer required")
        })?;
        let audience = auth.audience().ok_or_else(|| {
            telemetry.record_startup_failure("oidc_provisioning", "missing_audience");
            anyhow::anyhow!("OIDC audience required")
        })?;
        let role = NodeRole::new(audience, node).map_err(|error| {
            telemetry.record_startup_failure("oidc_provisioning", "invalid_node_role");
            anyhow::Error::from(error)
        })?;
        let provisioner = ZitadelRoleProvisioner::new(issuer, token).inspect_err(|_| {
            telemetry.record_startup_failure("oidc_provisioning", "client_configuration");
        })?;
        if let Err(error) = ensure_node_role(&provisioner, &role).await {
            telemetry.record_startup_failure("oidc_provisioning", "role_registration");
            return Err(error.into());
        }
    }
    Ok(())
}

pub async fn run() -> anyhow::Result<()> {
    let config = GatewayConfig::from_env()?;
    let mode = config.runtime.mode;
    let node = config.runtime.node;
    let api = panel_proxy(config.runtime.api.as_deref(), "control-panel-api")?;
    let ui = panel_proxy(config.runtime.ui.as_deref(), "control-panel-ui")?;
    let telemetry =
        tokio::task::spawn_blocking(move || GatewayTelemetry::start(config.telemetry)).await??;
    let mut telemetry_guard = StartupTelemetryGuard(Some(telemetry.clone()));
    let auth = GatewayAuth::new(config.identity)
        .inspect_err(|_| {
            telemetry.record_startup_failure("oidc_verifier", "initialization");
        })?
        .with_telemetry(telemetry.clone());
    if mode != GatewayMode::Test && auth.verifier.is_none() {
        telemetry.record_startup_failure("oidc_verifier", "missing");
        anyhow::bail!("Deployed Gateway requires OIDC verifier");
    }
    let catalog = briareus_service_catalog::builtin_services()?;
    let directory = GatewayDirectory::new(catalog, config.directory)?;
    let (identity, sessions) =
        browser_identity(&auth, &node, config.private_identity.as_ref(), &telemetry).await?;
    if mode != GatewayMode::Test {
        anyhow::ensure!(
            identity.is_some() && sessions.is_some(),
            "Deployed Gateway requires private identity and browser sessions"
        );
    }
    provision_gateway_role(
        &auth,
        &node,
        mode != GatewayMode::Test,
        config.provisioning_token.as_deref(),
        &telemetry,
    )
    .await?;
    // Mandatory MCP invocation history is resolved by the configuration owner.
    let mut mcp = McpGateway::new(
        &config.audit_root,
        crate::presentation::mcp::AUDIT_MAX_BYTES,
    )?;
    mcp = mcp.with_audit_telemetry(telemetry.clone());
    let state = AppState {
        telemetry: telemetry.clone(),
        mode,
        directory,
        mcp,
        node,
        auth,
        identity,
        sessions,
        commit: config.commit,
        websocket_max_bytes: config.websocket_max_bytes,
        api,
        ui,
    };
    let listener =
        tokio::net::TcpListener::bind(SocketAddr::new(config.runtime.ip, config.runtime.port))
            .await?;
    serve_gateway(listener, state).await?;
    tokio::task::spawn_blocking(move || telemetry.shutdown()).await?;
    telemetry_guard.disarm();
    Ok(())
}

async fn serve_gateway(listener: tokio::net::TcpListener, state: AppState) -> anyhow::Result<()> {
    let (shutdown, notification) = tokio::sync::oneshot::channel();
    {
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
                // The Compose stop grace is 35 seconds, including exporter flush. Do not retain an open
                // SSE response indefinitely and force the orchestrator to SIGKILL.
                match tokio::time::timeout(Duration::from_secs(20), &mut server).await {
                    Ok(result) => result?,
                    Err(_) => eprintln!("Gateway shutdown drain deadline elapsed"),
                }
            }
        }
    }
    Ok(())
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
