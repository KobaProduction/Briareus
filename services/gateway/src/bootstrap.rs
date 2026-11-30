//! Composition root: resolve configuration, construct adapters and own listener lifecycle.
use crate::{
    config::{GatewayConfig, GatewayMode},
    infrastructure::{discovery::GatewayDirectory, mcp_policy, node_registration, oidc_client},
    presentation::{
        auth::GatewayAuth,
        browser_sessions,
        http::{AppState, app},
        identity_routes,
        mcp::McpGateway,
        proxy::Proxy,
    },
};
use briareus_service_discovery_rs::ServiceIdentity;
use std::{net::SocketAddr, time::Duration};

pub async fn run() -> anyhow::Result<()> {
    let config = GatewayConfig::from_env()?;
    let mode = config.runtime.mode;
    let node = config.runtime.node;
    let api = Proxy::new(&config.runtime.api, "control-panel-api")?;
    let ui = Proxy::new(&config.runtime.ui, "control-panel-ui")?;
    let auth = GatewayAuth::new(config.identity)?;
    if mode != GatewayMode::Test {
        anyhow::ensure!(
            auth.verifier.is_some(),
            "Deployed Gateway requires OIDC verifier"
        );
    }
    let catalog: Vec<ServiceIdentity> = serde_json::from_str(include_str!("../catalog.json"))?;
    anyhow::ensure!(
        !catalog.is_empty()
            && catalog.iter().all(|entry| {
                ServiceIdentity::new(&entry.id, &entry.name, &entry.group).is_ok()
            }),
        "Invalid static Gateway catalog"
    );
    let directory = GatewayDirectory::new(catalog, config.directory)?;
    let (identity, sessions) = if let Some(private) = config.private_identity.as_ref() {
        let issuer = auth
            .issuer()
            .ok_or_else(|| anyhow::anyhow!("OIDC issuer required"))?;
        let origin = auth
            .public_origin()
            .ok_or_else(|| anyhow::anyhow!("Public origin required"))?;
        let host = auth
            .public_host()
            .ok_or_else(|| anyhow::anyhow!("Public host required"))?;
        let client_id = &private.browser_client_id;
        let verifier = auth
            .verifier
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OIDC verifier required"))?;
        anyhow::ensure!(
            Some(client_id.as_str()) != auth.audience(),
            "OIDC client and API audience must be independent"
        );
        let client = oidc_client::GatewayOidcClient::discover(
            issuer,
            client_id,
            &format!("{origin}{}", browser_sessions::CALLBACK),
            auth.scopes(),
            auth.browser_project_audience(),
            verifier.clone(),
        )
        .await?;
        (
            Some(identity_routes::IdentityRoutes::new(
                &auth,
                &node,
                private.service_token.clone(),
            )?),
            Some(browser_sessions::BrowserSessions::new(
                client,
                origin.to_owned(),
                host.to_owned(),
                issuer.to_owned(),
            )),
        )
    } else {
        (None, None)
    };
    if mode != GatewayMode::Test {
        anyhow::ensure!(
            identity.is_some() && sessions.is_some(),
            "Deployed Gateway requires private identity and browser sessions"
        );
    }
    if mode != GatewayMode::Test || config.provisioning_token.is_some() {
        let token = config
            .provisioning_token
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("OIDC_PROVISIONING_TOKEN is required"))?;
        let issuer = auth
            .issuer()
            .ok_or_else(|| anyhow::anyhow!("OIDC issuer required"))?;
        node_registration::ensure_node_role(
            issuer,
            auth.audience()
                .ok_or_else(|| anyhow::anyhow!("OIDC audience required"))?,
            &node,
            token,
        )
        .await?;
    }
    let policy = match config.private_identity.as_ref() {
        Some(private) => mcp_policy::McpPolicy::new(&config.runtime.api, &private.service_token)?,
        None => mcp_policy::McpPolicy::default(),
    };
    let mcp = McpGateway::new(auth.public_host(), auth.public_origin(), policy);
    let state = AppState {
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
            // The Compose stop grace is 25 seconds. Do not retain an open
            // SSE response indefinitely and force the orchestrator to SIGKILL.
            match tokio::time::timeout(Duration::from_secs(20), &mut server).await {
                Ok(result) => result?,
                Err(_) => eprintln!("Gateway shutdown drain deadline elapsed"),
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
