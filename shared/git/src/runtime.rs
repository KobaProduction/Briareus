//! Shared composition of the existing private MCP runtime.
//! Local mode is loopback-only; explicit private deployment mode uses the
//! canonical node endpoints and never provides public OAuth authority.
use std::{
    env,
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use briareus_hand_core::{
    AccountDirectory, DiscoveryConfig, DiscoveryRegistry, HandError, ResolvedAccount,
    ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
pub use briareus_provider_accounts::{AccountAdapter, AccountProbe, AccountPublic, ProbeAuth};
use briareus_provider_accounts::{ProviderAccountStore, ProviderHand, provider_accounts_router};
use serde_json::{Value, json};

use crate::{
    application::{SourceControl, SourceControlProvider},
    mcp::SourceControlMcp,
    policy::PolicyClient,
};

type RuntimeResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Only explicit loopback --local mode may run without configured accounts.
/// It has no credentials, no Panel callback, and no authority to read/write
/// provider resources. Private/production startup always requires ProviderAccountStore.
#[derive(Clone)]
enum AccountSource {
    ProviderAccounts(ProviderAccountStore),
    EmptyLocal(&'static str),
}
impl AccountDirectory for AccountSource {
    fn provider(&self) -> &str {
        match self {
            Self::ProviderAccounts(owner) => owner.provider(),
            Self::EmptyLocal(provider) => provider,
        }
    }
    async fn sources(&self) -> Result<Value, HandError> {
        match self {
            Self::ProviderAccounts(owner) => owner.sources().await,
            Self::EmptyLocal(_) => Ok(json!({"sources":[],"count":0})),
        }
    }
    async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
        match self {
            Self::ProviderAccounts(owner) => AccountDirectory::resolve(owner, selector).await,
            Self::EmptyLocal(_) => Err(HandError::AccountUnavailable),
        }
    }
}

fn value(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}
pub fn csv(name: &str, default: &str) -> Vec<String> {
    value(name, default)
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
pub fn boolean(name: &str, default: bool) -> Result<bool, HandError> {
    match env::var(name).as_deref() {
        Ok("true" | "1") => Ok(true),
        Ok("false" | "0") => Ok(false),
        Err(env::VarError::NotPresent) => Ok(default),
        _ => Err(HandError::Configuration),
    }
}

fn is_loopback_url(url: &str) -> bool {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Mode {
    Local,
    Private,
}
impl Mode {
    pub fn from_args() -> Result<Self, HandError> {
        let args: Vec<_> = env::args().skip(1).collect();
        match args.as_slice() {
            [] => Ok(Self::Local),
            [arg] if arg == "--local" => Ok(Self::Local),
            [arg] if arg == "--private" => Ok(Self::Private),
            _ => Err(HandError::Configuration),
        }
    }
}

fn discovery_url(private: bool) -> String {
    value(
        "VALKEY_URL",
        if private {
            "redis://valkey:6379/0"
        } else {
            "redis://127.0.0.1:6379/0"
        },
    )
}

fn private_bind_default(private: bool) -> &'static str {
    if private { "0.0.0.0" } else { "127.0.0.1" }
}

struct GitHandRuntimeSettings {
    mode: Mode,
    bind: IpAddr,
    port: u16,
    discovery_enabled: bool,
    valkey_url: String,
    environment: String,
    otel_endpoint: String,
}

impl GitHandRuntimeSettings {
    fn load(mode: Mode) -> RuntimeResult<Self> {
        let private = mode == Mode::Private;
        let bind = value("BIND_HOST", private_bind_default(private)).parse()?;
        let port = value("PORT", "8000").parse()?;
        let discovery_enabled = boolean("RUST_MCP_DISCOVERY_ENABLED", private)?;
        let valkey_url = discovery_url(private);
        let environment = value("DEPLOYMENT_ENVIRONMENT", "local");
        let otel_endpoint = value("OTEL_ENDPOINT", "");
        let settings = Self {
            mode,
            bind,
            port,
            discovery_enabled,
            valkey_url,
            environment,
            otel_endpoint,
        };
        settings.validate()?;
        Ok(settings)
    }

    fn validate_private(&self) -> Result<(), HandError> {
        if !self.bind.is_unspecified()
            || self.port != 8000
            || self.valkey_url != "redis://valkey:6379/0"
            || !self.discovery_enabled
            || env::var("DEPLOYMENT_ENVIRONMENT")
                .ok()
                .is_none_or(|v| v.is_empty())
        {
            return Err(HandError::Configuration);
        }
        Ok(())
    }

    fn validate_local(&self) -> Result<(), HandError> {
        if !self.bind.is_loopback()
            || (self.discovery_enabled && !is_loopback_url(&self.valkey_url))
        {
            return Err(HandError::Invalid("local loopback validation only".into()));
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), HandError> {
        match self.mode {
            Mode::Private => self.validate_private()?,
            Mode::Local => self.validate_local()?,
        }
        self.validate_telemetry()
    }

    fn validate_telemetry(&self) -> Result<(), HandError> {
        if self.mode == Mode::Local
            && !self.otel_endpoint.is_empty()
            && !is_loopback_url(&self.otel_endpoint)
        {
            return Err(HandError::Invalid(
                "local acceptance requires a loopback OTLP collector".into(),
            ));
        }
        Ok(())
    }

    fn discovery_config(&self) -> DiscoveryConfig {
        DiscoveryConfig {
            enabled: self.discovery_enabled,
            valkey_url: self.valkey_url.clone(),
            username: value("VALKEY_USERNAME", "default"),
            password: value("VALKEY_PASSWORD", ""),
            namespace: value("VALKEY_NAMESPACE", "briareus:v1"),
            environment: self.environment.clone(),
        }
    }

    fn telemetry_config(&self, id: &str) -> RuntimeResult<TelemetryConfig> {
        Ok(TelemetryConfig {
            endpoint: self.otel_endpoint.clone(),
            bearer_token: value("OTEL_BEARER_TOKEN", ""),
            environment: self.environment.clone(),
            service_name: value("OTEL_SERVICE_NAME", &format!("briareus-{id}")),
            scope: id.into(),
            namespace: value("OTEL_NAMESPACE", "briareus"),
            metric_interval: Duration::from_millis(
                value("OTEL_METRIC_EXPORT_INTERVAL_MS", "30000").parse()?,
            ),
        })
    }

    fn mcp_settings(&self, id: &str) -> PrivateMcpSettings {
        if self.mode == Mode::Private {
            return private_provider_mcp_settings(id);
        }
        PrivateMcpSettings::from_csv(
            env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
            env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
        )
    }
}

fn private_provider_mcp_settings(id: &str) -> PrivateMcpSettings {
    let alias = format!("{id}-mcp-hand");
    PrivateMcpSettings::from_csv(
        Some(&format!("{alias}:*,localhost:*,127.0.0.1:*")),
        Some(&format!(
            "http://{alias}:*,http://localhost:*,http://127.0.0.1:*"
        )),
    )
}

fn git_provider_hand(id: &str) -> Result<ProviderHand, HandError> {
    match id {
        "github" => Ok(ProviderHand::Github),
        "gitlab" => Ok(ProviderHand::Gitlab),
        _ => Err(HandError::Configuration),
    }
}

async fn account_source(
    adapter: Option<&'static dyn AccountAdapter>,
    owner: ProviderHand,
    mode: Mode,
    service_token: &str,
) -> RuntimeResult<(AccountSource, Option<axum::Router>)> {
    if mode == Mode::Private {
        let store = match adapter {
            Some(a) => ProviderAccountStore::from_adapter(owner, a).await?,
            None if owner == ProviderHand::Gitlab => ProviderAccountStore::from_env(owner).await?,
            None => return Err(HandError::Configuration.into()),
        };
        let router = provider_accounts_router(store.clone(), service_token)?;
        return Ok((AccountSource::ProviderAccounts(store), Some(router)));
    }
    // Local fixtures remain loopback-only, with no imported authority.
    Ok((AccountSource::EmptyLocal(owner.provider()), None))
}

fn account_policy(source: &AccountSource) -> PolicyClient {
    match source {
        AccountSource::ProviderAccounts(store) => {
            PolicyClient::from_provider_accounts(store.clone())
        }
        AccountSource::EmptyLocal(_) => PolicyClient::local_unavailable(),
    }
}

struct DiscoveryLease {
    stop: tokio::sync::watch::Sender<bool>,
    renewal: Option<tokio::task::JoinHandle<()>>,
}

impl DiscoveryLease {
    async fn announce(registry: Option<DiscoveryRegistry>) -> RuntimeResult<Self> {
        let (stop, receiver) = tokio::sync::watch::channel(false);
        let renewal = if let Some(registry) = registry {
            registry.announce().await?;
            Some(Arc::new(registry).launch(receiver))
        } else {
            None
        };
        Ok(Self { stop, renewal })
    }

    async fn finish(self) {
        let _ = self.stop.send(true);
        if let Some(renewal) = self.renewal {
            let _ = renewal.await;
        }
    }
}

async fn serve_git_hand(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    registry: Option<DiscoveryRegistry>,
    telemetry: Telemetry,
    id: &str,
) -> RuntimeResult<()> {
    let lease = DiscoveryLease::announce(registry).await?;
    eprintln!("{id} MCP listening on {}", listener.local_addr()?);
    let response = axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await;
    lease.finish().await;
    tokio::task::spawn_blocking(move || telemetry.shutdown()).await?;
    response?;
    Ok(())
}

struct GitHandSession {
    id: String,
    settings: GitHandRuntimeSettings,
    accounts: AccountSource,
    management: Option<axum::Router>,
    policy: PolicyClient,
    identity: ServiceIdentity,
}

async fn attach_git_guidance<P: SourceControlProvider + 'static>(
    mut handler: SourceControlMcp<AccountSource, P>,
    id: &str,
    environment: &str,
) -> RuntimeResult<(
    SourceControlMcp<AccountSource, P>,
    Option<briareus_guidance::admin::GuidanceAdmin>,
)> {
    let token = env::var("BRIAREUS_SERVICE_TOKEN").unwrap_or_default();
    let guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
        &format!("{}_hand", id),
        &token,
        handler.advice().overview,
        handler.advice().schema_hint,
        handler.guidance_tools(),
    )
    .await?;
    if let Some(admin) = &guidance {
        let authority = briareus_guidance::Authority::new(&token, environment, id)
            .ok_or(HandError::Configuration)?;
        handler = handler.with_guidance(admin.repository.clone(), authority);
    }
    Ok((handler, guidance))
}

fn attach_git_routes(
    router: axum::Router,
    management: Option<axum::Router>,
    guidance: Option<briareus_guidance::admin::GuidanceAdmin>,
    id: &str,
) -> axum::Router {
    let router = if let Some(admin) = management {
        router.merge(admin)
    } else {
        router
    };
    if let Some(admin) = guidance {
        router.merge(admin.router(&format!("/internal/{}/v1/guidance", id)))
    } else {
        router
    }
}

impl GitHandSession {
    async fn for_provider(
        id: &str,
        display_name: &str,
        mode: Mode,
        adapter: Option<&'static dyn AccountAdapter>,
    ) -> RuntimeResult<Self> {
        let settings = GitHandRuntimeSettings::load(mode)?;
        let owner = git_provider_hand(id)?;
        let token = value("BRIAREUS_SERVICE_TOKEN", "");
        let (accounts, management) = account_source(adapter, owner, mode, &token).await?;
        let policy = account_policy(&accounts);
        let identity = ServiceIdentity::new(id, display_name, "svc")?;
        Ok(Self {
            id: id.into(),
            settings,
            accounts,
            management,
            policy,
            identity,
        })
    }

    async fn bind_private_listener(
        &self,
    ) -> RuntimeResult<(tokio::net::TcpListener, Option<DiscoveryRegistry>)> {
        let registry = DiscoveryRegistry::new(
            self.settings.discovery_config(),
            &self.identity,
            &uuid::Uuid::new_v4().simple().to_string(),
        )?;
        let listener =
            tokio::net::TcpListener::bind(SocketAddr::new(self.settings.bind, self.settings.port))
                .await?;
        Ok((listener, registry))
    }

    async fn serve<P: SourceControlProvider + 'static>(self, provider: P) -> RuntimeResult<()> {
        let (listener, registry) = self.bind_private_listener().await?;
        let config = self.settings.telemetry_config(&self.id)?;
        let telemetry = tokio::task::spawn_blocking(move || Telemetry::start(config)).await??;
        let (router, id) = self.into_router(provider, &telemetry).await?;
        serve_git_hand(listener, router, registry, telemetry, &id).await
    }

    async fn into_router<P: SourceControlProvider + 'static>(
        self,
        provider: P,
        telemetry: &Telemetry,
    ) -> RuntimeResult<(axum::Router, String)> {
        let application = SourceControl::new(self.accounts, provider)?;
        let handler =
            SourceControlMcp::new(application, telemetry.clone()).with_policy(self.policy);
        let (handler, guidance) =
            attach_git_guidance(handler, &self.id, &self.settings.environment).await?;
        let router = private_mcp_router(
            handler,
            self.identity,
            self.settings.environment.clone(),
            self.settings.mcp_settings(&self.id),
        );
        let router = attach_git_routes(router, self.management, guidance, &self.id);
        Ok((router, self.id))
    }
}

pub async fn run<P: SourceControlProvider + 'static>(provider: P, mode: Mode) -> RuntimeResult<()> {
    run_with_adapter(provider, mode, None).await
}

pub async fn run_with_adapter<P: SourceControlProvider + 'static>(
    provider: P,
    mode: Mode,
    adapter: Option<&'static dyn AccountAdapter>,
) -> RuntimeResult<()> {
    let runtime = GitHandSession::for_provider(
        provider.provider().id(),
        provider.presentation().display_name,
        mode,
        adapter,
    )
    .await?;
    runtime.serve(provider).await
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = term.recv() => {},
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
