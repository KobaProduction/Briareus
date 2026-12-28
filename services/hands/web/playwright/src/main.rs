mod scheduling;
use anyhow::{Result, ensure};
use briareus_hand_core::{
    DiscoveryConfig, DiscoveryRegistry, ServiceIdentity, Telemetry, TelemetryConfig,
};
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_playwright::{
    administration, browser::Browser, mcp::Hand, operator, session_policy::Store,
    sessions::Sessions, settings::Settings, valkey_state::ValkeyState,
};
use std::{
    env,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::watch;
use uuid::Uuid;

fn read(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.into())
}

fn number(key: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let n = read(key, &default.to_string())
        .parse::<u64>()
        .map_err(|_| anyhow::anyhow!("invalid {key}"))?;
    ensure!((min..=max).contains(&n), "invalid {key} range");
    Ok(n)
}

fn flag(key: &str, default: bool) -> Result<bool> {
    match read(key, if default { "true" } else { "false" }).as_str() {
        "true" | "1" => Ok(true),
        "false" | "0" => Ok(false),
        _ => anyhow::bail!("invalid {key}"),
    }
}

enum Maintenance {
    Scheduled(briareus_scheduler::Worker, tokio::task::JoinHandle<()>),
    Local(tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>),
}
impl Maintenance {
    async fn shutdown(self) {
        match self {
            Self::Scheduled(worker, feed) => {
                feed.abort();
                worker.shutdown(Duration::from_secs(8)).await;
            }
            Self::Local(reaper, lease_reaper) => {
                reaper.abort();
                lease_reaper.abort();
                let _ = tokio::join!(reaper, lease_reaper);
            }
        }
    }
}

struct OwnerRuntime {
    browser: Browser,
    sessions: Sessions,
    telemetry: Telemetry,
    token: String,
    environment: String,
    identity: ServiceIdentity,
    discovery: Option<DiscoveryRegistry>,
}

fn discovery_config(environment: &str) -> Result<DiscoveryConfig> {
    Ok(DiscoveryConfig {
        enabled: flag("RUST_MCP_DISCOVERY_ENABLED", false)?,
        valkey_url: read("VALKEY_URL", "redis://valkey:6379/0"),
        username: read("VALKEY_USERNAME", "default"),
        password: read("VALKEY_PASSWORD", ""),
        namespace: read("VALKEY_NAMESPACE", "briareus:v1"),
        environment: environment.into(),
    })
}

fn private_settings() -> PrivateMcpSettings {
    PrivateMcpSettings::from_csv(
        env::var("PRIVATE_MCP_ALLOWED_HOSTS").ok().as_deref(),
        env::var("PRIVATE_MCP_ALLOWED_ORIGINS").ok().as_deref(),
    )
}

fn listen_address() -> Result<SocketAddr> {
    Ok(format!(
        "{}:{}",
        read("BIND_HOST", "127.0.0.1"),
        number("PORT", 8000, 1, 65535)?
    )
    .parse()?)
}

async fn start_registration(
    discovery: Option<DiscoveryRegistry>,
    receiver: watch::Receiver<bool>,
) -> Result<Option<tokio::task::JoinHandle<()>>> {
    let Some(discovery) = discovery else {
        return Ok(None);
    };
    discovery.announce().await?;
    Ok(Some(Arc::new(discovery).launch(receiver)))
}

async fn owner_sessions() -> Result<Sessions> {
    let store = Store::from_env().await?;
    let runtime = ValkeyState::from_env()?;
    let sessions = Sessions::new(store).with_runtime(runtime);
    sessions.refresh_deadlines().await?;
    Ok(sessions)
}

async fn owner_telemetry(environment: &str) -> Result<Telemetry> {
    let config = telemetry_config(environment)?;
    Ok(tokio::task::spawn_blocking(move || Telemetry::start(config)).await??)
}

fn owner_discovery(
    environment: &str,
    identity: &ServiceIdentity,
) -> Result<Option<DiscoveryRegistry>> {
    Ok(DiscoveryRegistry::new(
        discovery_config(environment)?,
        identity,
        &Uuid::new_v4().simple().to_string(),
    )?)
}

impl OwnerRuntime {
    async fn new() -> Result<Self> {
        let browser = Browser::new(Settings::from_env()?)?;
        browser.enable_scheduler().await?;
        let environment = read("DEPLOYMENT_ENVIRONMENT", "");
        let token = read("BRIAREUS_SERVICE_TOKEN", "");
        ensure!(!token.is_empty(), "BRIAREUS_SERVICE_TOKEN is required");
        let sessions = owner_sessions().await?;
        let telemetry = owner_telemetry(&environment).await?;
        let identity = ServiceIdentity::new("playwright", "Playwright", "web")?;
        let discovery = owner_discovery(&environment, &identity)?;
        Ok(Self {
            browser,
            sessions,
            telemetry,
            token,
            environment,
            identity,
            discovery,
        })
    }

    async fn playwright_guidance(
        &self,
    ) -> Result<(
        Option<briareus_guidance::admin::GuidanceAdmin>,
        Option<(
            briareus_guidance::storage::GuidanceRepository,
            briareus_guidance::Authority,
        )>,
    )> {
        let tools = briareus_playwright::mcp::catalog()
            .into_iter()
            .map(|tool| briareus_guidance::help::choice(&tool))
            .collect();
        let guidance = briareus_guidance::admin::GuidanceAdmin::from_environment(
            "playwright_hand",
            &self.token,
            "Call get_help for Playwright guidance.",
            include_str!("SKILL.md"),
            tools,
        )
        .await?;
        let user_guidance = guidance.as_ref().and_then(|admin| {
            briareus_guidance::Authority::new(&self.token, &self.environment, "playwright")
                .map(|authority| (admin.repository.clone(), authority))
        });
        Ok((guidance, user_guidance))
    }

    fn base_router(
        &self,
        management: axum::Router,
        user_guidance: Option<(
            briareus_guidance::storage::GuidanceRepository,
            briareus_guidance::Authority,
        )>,
    ) -> axum::Router {
        private_mcp_router(
            Hand {
                browser: self.browser.clone(),
                sessions: Some(self.sessions.clone()),
                telemetry: self.telemetry.clone(),
                user_guidance,
            },
            self.identity.clone(),
            self.environment.clone(),
            private_settings(),
        )
        .merge(operator::router(self.browser.clone(), self.token.clone()))
        .merge(management)
    }

    async fn router(&self) -> Result<axum::Router> {
        let management = administration::router(
            self.sessions.clone(),
            self.browser.settings().clone(),
            &self.token,
        )?;
        let (guidance, user_guidance) = self.playwright_guidance().await?;
        let app = self.base_router(management, user_guidance);
        let mut app = if let Some(admin) = guidance {
            app.merge(admin.router("/internal/playwright/v1/guidance"))
        } else {
            app
        };
        if let Some(q) = self.browser.scheduler() {
            app = app.merge(briareus_scheduler::router(q.clone(), &self.token));
        }
        Ok(app)
    }

    async fn start_maintenance(&self) -> Result<Maintenance> {
        let Some(queue) = self.browser.scheduler() else {
            let (tabs, sessions) = spawn_reapers(&self.browser, &self.sessions, &self.telemetry);
            return Ok(Maintenance::Local(tabs, sessions));
        };
        let (worker, feed) = scheduling::start(
            queue.clone(),
            self.browser.clone(),
            self.sessions.clone(),
            self.telemetry.clone(),
        )
        .await?;

        Ok(Maintenance::Scheduled(worker, feed))
    }

    async fn serve(mut self) -> Result<()> {
        let app = self.router().await?;
        let listener = tokio::net::TcpListener::bind(listen_address()?).await?;
        let (stop, receiver) = watch::channel(false);
        let registration = start_registration(self.discovery.take(), receiver).await?;

        let maintenance = self.start_maintenance().await?;
        let server = axum::serve(listener, app).with_graceful_shutdown(shutdown_signal());
        let result = server.await;
        maintenance.shutdown().await;
        self.browser.shutdown().await;
        let _ = stop.send(true);
        if let Some(registration) = registration {
            let _ = registration.await;
        }
        let _ = tokio::task::spawn_blocking(move || self.telemetry.shutdown()).await;
        result?;
        Ok(())
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    OwnerRuntime::new().await?.serve().await
}

fn telemetry_config(environment: &str) -> Result<TelemetryConfig> {
    Ok(TelemetryConfig {
        endpoint: read("OTEL_ENDPOINT", ""),
        bearer_token: read("OTEL_BEARER_TOKEN", ""),
        environment: environment.into(),
        service_name: read("OTEL_SERVICE_NAME", "briareus-playwright"),
        scope: "playwright".into(),
        namespace: read("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_millis(number(
            "OTEL_METRIC_EXPORT_INTERVAL_MS",
            30000,
            1,
            u64::MAX,
        )?),
    })
}

const REAPER_FAILURE_INTERVAL: Duration = Duration::from_secs(300);

fn due_reaper_failure(
    previous: &mut Option<(&'static str, Instant)>,
    category: &'static str,
    now: Instant,
) -> bool {
    if previous.is_some_and(|(last, when)| {
        last == category && now.duration_since(when) < REAPER_FAILURE_INTERVAL
    }) {
        return false;
    }
    *previous = Some((category, now));
    true
}

fn reaper_failure(
    telemetry: &Telemetry,
    component: &'static str,
    category: &'static str,
    previous: &mut Option<(&'static str, Instant)>,
) {
    if due_reaper_failure(previous, category, Instant::now()) {
        telemetry.record_background_failure(component, category);
        eprintln!("Playwright background failure component={component} category={category}");
    }
}

async fn reap_internal_tabs(browser: Browser, telemetry: Telemetry) {
    let mut previous = None;
    loop {
        tokio::time::sleep(browser.settings().idle_cleanup_interval).await;
        match browser.cleanup_idle().await {
            Ok(_) => previous = None,
            Err(error) => reaper_failure(
                &telemetry,
                "playwright.internal_idle_cleanup",
                error.failure_category(),
                &mut previous,
            ),
        }
    }
}

async fn reap_external_sessions(sessions: Sessions, interval: Duration, telemetry: Telemetry) {
    let mut previous = None;
    loop {
        tokio::time::sleep(interval).await;
        match sessions.reap_idle().await {
            Ok(_) => previous = None,
            Err(_) => reaper_failure(
                &telemetry,
                "playwright.managed_session_reap",
                "owner_store",
                &mut previous,
            ),
        }
    }
}

/// Independent cleanup lifetimes with existing browser cadence.
fn spawn_reapers(
    browser: &Browser,
    sessions: &Sessions,
    telemetry: &Telemetry,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let internal = tokio::spawn(reap_internal_tabs(browser.clone(), telemetry.clone()));
    let external = tokio::spawn(reap_external_sessions(
        sessions.clone(),
        browser.settings().idle_cleanup_interval,
        telemetry.clone(),
    ));
    (internal, external)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaper_failure_reports_first_incident_category_transition_and_recurrence() {
        let now = Instant::now();
        let mut previous = None;
        assert!(due_reaper_failure(&mut previous, "cdp_deadline", now));
        assert!(!due_reaper_failure(
            &mut previous,
            "cdp_deadline",
            now + Duration::from_secs(10)
        ));
        assert!(due_reaper_failure(
            &mut previous,
            "owner_store",
            now + Duration::from_secs(15)
        ));
        assert_owner_failure_recurrence(&mut previous, now);
    }

    fn assert_owner_failure_recurrence(
        previous: &mut Option<(&'static str, Instant)>,
        now: Instant,
    ) {
        assert!(!due_reaper_failure(
            previous,
            "owner_store",
            now + Duration::from_secs(30)
        ));
        assert!(due_reaper_failure(
            previous,
            "owner_store",
            now + REAPER_FAILURE_INTERVAL + Duration::from_secs(15)
        ));
    }
}
