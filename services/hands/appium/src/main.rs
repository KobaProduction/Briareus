//! Private, native Rust Appium/WebDriver MCP Hand. Appium Server and mobile
//! drivers live on the operator's Windows/macOS device hosts, never here.
use briareus_appium::{
    Error,
    engine::HttpFactory,
    mcp::Mobile,
    profiles::Profiles,
    registry::{Management, RegistryStore},
    sessions::Sessions,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_service_discovery_rs::{DiscoveryConfig, DiscoveryRegistry, ServiceIdentity};
use std::{env, io::Read, path::PathBuf, sync::Arc};
use tokio::sync::watch;
use uuid::Uuid;

fn read(key: &str, fallback: &str) -> String {
    env::var(key).unwrap_or_else(|_| fallback.into())
}
fn flag(key: &str, fallback: bool) -> Result<bool, Error> {
    match read(key, if fallback { "true" } else { "false" }).as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => Err(Error::Configuration),
    }
}
#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Optional one-time migration seed. Once committed, PostgreSQL stays the
    // authority even when this file is removed in a future deployment.
    let bootstrap = if let Some(path) = env::var_os("APPIUM_PROFILES_PATH") {
        let mut source = String::new();
        std::fs::File::open(path)
            .map_err(|_| Error::Configuration)?
            .take(32 * 1024 + 1)
            .read_to_string(&mut source)
            .map_err(|_| Error::Configuration)?;
        Profiles::parse(&source)?
    } else {
        Profiles::parse("[]")?
    };
    let (registry, snapshot) = RegistryStore::from_env(&bootstrap)
        .await
        .map_err(|_| Error::Configuration)?;
    let profiles = Profiles::parse(&serde_json::to_string(&snapshot.profiles)?)?;
    let state_path = env::var_os("APPIUM_STATE_PATH").ok_or(Error::Configuration)?;
    let sessions = Arc::new(
        Sessions::with_state_file(profiles, HttpFactory, PathBuf::from(state_path))?
            .with_probe_registry(registry.clone()),
    );
    let hand = Mobile::from_shared(sessions.clone());
    let management = Management::new(registry, sessions)
        .router(&env::var("BRIAREUS_SERVICE_TOKEN").map_err(|_| Error::Configuration)?)
        .map_err(|_| Error::Configuration)?;
    let port = read("PORT", "8000")
        .parse::<u16>()
        .map_err(|_| Error::Configuration)?;
    let bind_host = read("BIND_HOST", "127.0.0.1");
    let listener = tokio::net::TcpListener::bind((bind_host.as_str(), port)).await?;
    let environment = read("DEPLOYMENT_ENVIRONMENT", "local");
    let identity = ServiceIdentity::new("appium", "Appium", "virtualization")?;
    let discovery = DiscoveryRegistry::new(
        DiscoveryConfig {
            enabled: flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
            valkey_url: read("VALKEY_URL", "redis://valkey:6379/0"),
            username: read("VALKEY_USERNAME", "default"),
            password: read("VALKEY_PASSWORD", ""),
            namespace: read("VALKEY_NAMESPACE", "briareus:v1"),
            environment: environment.clone(),
        },
        &identity,
        &Uuid::new_v4().simple().to_string(),
    )?;
    let settings = PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    );
    let app = private_mcp_router(hand, identity, environment, settings).merge(management);
    let (stop, receiver) = watch::channel(false);
    let registration = if let Some(discovery) = discovery {
        discovery.announce().await?;
        Some(Arc::new(discovery).launch(receiver))
    } else {
        None
    };
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    let _ = stop.send(true);
    if let Some(registration) = registration {
        let _ = registration.await;
    }
    result?;
    Ok(())
}
async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
