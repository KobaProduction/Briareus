//! Composition and lifecycle for an independently deployed Analyzer-G Hand.
//! Gateway remains the public authorization/audit owner; Ghidra stays native.
use crate::{
    backend::Backend, config::Config, mcp::Analyzer, settings::Store, vocabulary::VocabularyMode,
};
use axum::{Router, routing::get};
use briareus_hand_core::{DiscoveryRegistry, ServiceIdentity, Telemetry, TelemetryConfig};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use std::{sync::Arc, time::Duration};
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use uuid::Uuid;

struct RouterOptions {
    identity: ServiceIdentity,
    environment: String,
    private_http: PrivateMcpSettings,
    settings: Store,
    service_token: String,
}

fn private_router(
    options: RouterOptions,
    backend: Backend,
    telemetry: Telemetry,
) -> anyhow::Result<Router> {
    let enabled = telemetry.enabled();
    let guidance = crate::guidance::Guidance::new(
        &options.settings,
        &options.service_token,
        &options.environment,
    );
    let management = management_router(&options, &backend, &guidance)?;
    let handler = Analyzer {
        backend,
        telemetry,
        guidance,
    };
    let router = public_routes(options, handler, enabled);
    Ok(match management {
        Some(admin) => router.merge(admin),
        None => router,
    })
}

fn public_routes(options: RouterOptions, handler: Analyzer, enabled: bool) -> Router {
    private_mcp_router(
        handler,
        options.identity,
        options.environment,
        options.private_http,
    )
    .route(
        "/health/observability",
        get(move || async move { observability_snapshot(enabled) }),
    )
}

fn observability_snapshot(enabled: bool) -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "otel_enabled": enabled, "audit_owner": "gateway", "enabled": false,
        "queued_events": 0, "accepted_events": 0, "accepted_batches": 0,
        "failed_batches": 0, "dropped_events": 0
    }))
}

fn management_router(
    options: &RouterOptions,
    backend: &Backend,
    guidance: &crate::guidance::Guidance,
) -> anyhow::Result<Option<Router>> {
    if options.service_token.is_empty() {
        anyhow::ensure!(
            options.environment.is_empty(),
            "Analyzer-G private management token required"
        );
        return Ok(None);
    }
    options
        .settings
        .private_router(backend.clone(), &options.service_token)
        .map(|router| Some(router.merge(guidance.router(backend.clone(), &options.service_token))))
}

const CATALOG_RETRY_DELAY: Duration = Duration::from_secs(2);

/// Liveness is independent of the upstream. Only a validated catalog may
/// enable discovery. Never retry a tool invocation or accept ambiguous tools.
pub(super) async fn await_catalog(
    backend: &Backend,
    telemetry: &Telemetry,
    initial_delay: Duration,
) -> anyhow::Result<()> {
    let mut delay = initial_delay;
    let mut reported = false;
    loop {
        match backend.catalog().await {
            Ok(_) => return Ok(()),
            Err(error) if error.message.as_ref() == crate::backend::UNAVAILABLE => {
                report_unavailable(telemetry, &mut reported);
            }
            Err(_) => {
                telemetry.record_background_failure("ghidra_catalog", "rejected");
                anyhow::bail!("Ghidra MCP catalog rejected");
            }
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

fn report_unavailable(telemetry: &Telemetry, reported: &mut bool) {
    if !*reported {
        telemetry.record_background_failure("ghidra_catalog", "unavailable");
        eprintln!("Ghidra MCP unavailable, waiting for catalog before discovery");
        *reported = true;
    }
}

/// Runtime-owned native backend and its independent OTLP exporters.
struct RuntimeResources {
    backend: Backend,
    telemetry: Telemetry,
}

impl RuntimeResources {
    async fn initialize(
        url: String,
        telemetry_config: TelemetryConfig,
        mode: VocabularyMode,
    ) -> anyhow::Result<Self> {
        let backend = if mode == VocabularyMode::Command {
            Backend::new(url)?
        } else {
            Backend::with_mode(url, mode)?
        };
        let telemetry =
            tokio::task::spawn_blocking(move || Telemetry::start(telemetry_config)).await??;
        Ok(Self { backend, telemetry })
    }

    fn router(&self, options: RouterOptions) -> anyhow::Result<Router> {
        private_router(options, self.backend.clone(), self.telemetry.clone())
    }

    async fn shutdown(self) {
        self.backend.close().await;
        let _ = tokio::task::spawn_blocking(move || self.telemetry.shutdown()).await;
    }
}

pub(super) struct AnalyzerRuntime {
    providers: RuntimeResources,
    router: Router,
    listener: TcpListener,
    discovery: Option<DiscoveryRegistry>,
}

impl AnalyzerRuntime {
    pub(super) async fn start(config: Config) -> anyhow::Result<Self> {
        let settings = Store::from_env(&config.discovery.environment, config.vocabulary).await?;
        let active_mode = settings.initial_mode().await?;
        let providers =
            RuntimeResources::initialize(config.backend_url, config.telemetry, active_mode).await?;
        let router = providers.router(RouterOptions {
            identity: config.identity.clone(),
            environment: config.discovery.environment.clone(),
            private_http: config.private_http,
            settings,
            service_token: config.service_token,
        })?;
        let discovery = DiscoveryRegistry::new(
            config.discovery,
            &config.identity,
            &Uuid::new_v4().simple().to_string(),
        )?;
        let listener = TcpListener::bind(config.listen).await?;
        Ok(Self::configured(providers, router, listener, discovery))
    }

    fn configured(
        providers: RuntimeResources,
        router: Router,
        listener: TcpListener,
        discovery: Option<DiscoveryRegistry>,
    ) -> Self {
        Self {
            providers,
            router,
            listener,
            discovery,
        }
    }

    async fn announce(
        discovery: Option<DiscoveryRegistry>,
        receiver: watch::Receiver<bool>,
    ) -> anyhow::Result<Option<JoinHandle<()>>> {
        let Some(discovery) = discovery else {
            return Ok(None);
        };
        discovery.announce().await?;
        Ok(Some(Arc::new(discovery).launch(receiver)))
    }

    async fn release(
        stop: watch::Sender<bool>,
        registration: Option<JoinHandle<()>>,
        providers: RuntimeResources,
    ) {
        let _ = stop.send(true);
        if let Some(registration) = registration {
            let _ = registration.await;
        }
        providers.shutdown().await;
    }

    async fn activate(
        providers: &RuntimeResources,
        discovery: Option<DiscoveryRegistry>,
        receiver: watch::Receiver<bool>,
    ) -> anyhow::Result<Option<JoinHandle<()>>> {
        await_catalog(
            &providers.backend,
            &providers.telemetry,
            CATALOG_RETRY_DELAY,
        )
        .await?;
        Self::announce(discovery, receiver).await
    }

    async fn serve(
        server: impl Future<Output = std::io::Result<()>>,
        activate: impl Future<Output = anyhow::Result<Option<JoinHandle<()>>>>,
    ) -> (anyhow::Result<()>, Option<JoinHandle<()>>) {
        tokio::pin!(server);
        tokio::select! {
            result = &mut server => (result.map_err(anyhow::Error::from), None),
            activation = activate => match activation {
                Ok(task) => (server.await.map_err(anyhow::Error::from), task),
                Err(error) => (Err(error), None),
            }
        }
    }

    pub(super) async fn run(self) -> anyhow::Result<()> {
        let (stop, receiver) = watch::channel(false);
        let server = axum::serve(self.listener, self.router)
            .with_graceful_shutdown(super::shutdown_signal())
            .into_future();
        let activate = Self::activate(&self.providers, self.discovery, receiver);
        let (result, registration) = Self::serve(server, activate).await;
        Self::release(stop, registration, self.providers).await;
        result
    }
}
