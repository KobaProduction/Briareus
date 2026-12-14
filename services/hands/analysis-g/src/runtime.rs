//! Composition and lifecycle for an independently deployed Analyzer-G Hand.
//! Gateway remains the public authorization/audit owner; Ghidra stays native.
use crate::{backend::Backend, config::Config, mcp::Analyzer};
use axum::{Router, routing::get};
use briareus_hand_core::{DiscoveryRegistry, ServiceIdentity, Telemetry, TelemetryConfig};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use std::sync::Arc;
use tokio::{net::TcpListener, sync::watch, task::JoinHandle};
use uuid::Uuid;

struct RouterOptions {
    identity: ServiceIdentity,
    environment: String,
    private_http: PrivateMcpSettings,
}

fn private_router(options: RouterOptions, backend: Backend, telemetry: Telemetry) -> Router {
    let enabled = telemetry.enabled();
    let handler = Analyzer { backend, telemetry };
    private_mcp_router(
        handler,
        options.identity,
        options.environment,
        options.private_http,
    )
    .route(
        "/health/observability",
        get(move || async move {
            axum::Json(serde_json::json!({
                "otel_enabled": enabled, "audit_owner": "gateway", "enabled": false,
                "queued_events": 0, "accepted_events": 0, "accepted_batches": 0,
                "failed_batches": 0, "dropped_events": 0
            }))
        }),
    )
}

/// Runtime-owned native backend and its independent OTLP exporters.
struct RuntimeResources {
    backend: Backend,
    telemetry: Telemetry,
}

impl RuntimeResources {
    async fn initialize(url: String, telemetry_config: TelemetryConfig) -> anyhow::Result<Self> {
        let backend = Backend::new(url)?;
        backend
            .catalog()
            .await
            .map_err(|_| anyhow::anyhow!("Ghidra MCP catalog unavailable"))?;
        let telemetry =
            tokio::task::spawn_blocking(move || Telemetry::start(telemetry_config)).await??;
        Ok(Self { backend, telemetry })
    }

    fn router(&self, options: RouterOptions) -> Router {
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
        let providers = RuntimeResources::initialize(config.backend_url, config.telemetry).await?;
        let router = providers.router(RouterOptions {
            identity: config.identity.clone(),
            environment: config.discovery.environment.clone(),
            private_http: config.private_http,
        });
        let discovery = DiscoveryRegistry::new(
            config.discovery,
            &config.identity,
            &Uuid::new_v4().simple().to_string(),
        )?;
        let listener = TcpListener::bind(config.listen).await?;
        Ok(Self {
            providers,
            router,
            listener,
            discovery,
        })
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

    pub(super) async fn run(self) -> anyhow::Result<()> {
        let (stop, receiver) = watch::channel(false);
        let registration = Self::announce(self.discovery, receiver).await?;
        let result = axum::serve(self.listener, self.router)
            .with_graceful_shutdown(super::shutdown_signal())
            .await;
        Self::release(stop, registration, self.providers).await;
        result?;
        Ok(())
    }
}
