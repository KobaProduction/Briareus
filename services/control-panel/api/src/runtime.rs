use crate::{
    accounts::Accounts,
    admin::{self, AdminState, ProviderAccountAdminClients},
    admin_hands,
    crypto::CredentialCipher,
    database::{Database, DatabaseSettings},
    dependencies::{Directory, Hands},
    events::Events,
    files::Files,
    frontend_telemetry::Telemetry,
    identity::{GatewayIdentity, ServiceToken},
    internal::{self, InternalState},
    policies::Policies,
    realtime,
    snapshots::{self, OVERVIEW, Snapshots, WORKSPACE},
};
use axum::{
    Json, Router,
    extract::{MatchedPath, Request},
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use briareus_service_discovery_rs::DiscoveryConfig;
use briareus_telemetry::{TelemetryConfig, TelemetryProviders};
use opentelemetry::{
    KeyValue,
    trace::{Span, SpanKind, Status, Tracer},
};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

// Refresh before the existing freshness deadline to allow for provider latency.
const OVERVIEW_FRESH_SECONDS: i32 = 30;
const WORKSPACE_FRESH_SECONDS: i32 = 300;

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}
fn secret(name: &str) -> Zeroizing<String> {
    Zeroizing::new(env(name, ""))
}

async fn gateway_service_identity(token: &ServiceToken) -> anyhow::Result<GatewayIdentity> {
    match std::env::var("CONTROL_PANEL_TEST_GATEWAY_ORIGIN") {
        Err(std::env::VarError::NotPresent) => Ok(GatewayIdentity::connect(token).await?),
        Ok(origin) => {
            require_isolated_gateway_test_origin(&origin)?;
            Ok(GatewayIdentity::connect_at(token, &origin).await?)
        }
        Err(_) => anyhow::bail!("invalid test identity transport"),
    }
}

fn require_isolated_gateway_test_origin(origin: &str) -> anyhow::Result<()> {
    let url = url::Url::parse(origin)?;
    let isolated = env("DEPLOYMENT_ENVIRONMENT", "") == "test"
        && env("CONTROL_PANEL_DATABASE_BACKEND", "") == "sqlite"
        && env("BIND_HOST", "") == "127.0.0.1";
    let safe_origin = url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port().is_some()
        && url.path() == "/"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    anyhow::ensure!(
        isolated && safe_origin,
        "test identity transport requires isolated loopback SQLite runtime"
    );
    Ok(())
}

fn required_runtime_environment() -> anyhow::Result<String> {
    let environment = env("DEPLOYMENT_ENVIRONMENT", "");
    anyhow::ensure!(
        !environment.is_empty(),
        "DEPLOYMENT_ENVIRONMENT is required"
    );
    Ok(environment)
}

fn discovery_settings(environment: &str) -> DiscoveryConfig {
    DiscoveryConfig {
        enabled: true,
        valkey_url: env("VALKEY_URL", "redis://valkey:6379/0"),
        username: env("VALKEY_USERNAME", "default"),
        password: secret("VALKEY_PASSWORD").to_string(),
        namespace: env("VALKEY_NAMESPACE", "briareus:v1"),
        environment: environment.to_owned(),
    }
}

fn operator_files() -> anyhow::Result<Files> {
    let max_upload = env("FILE_UPLOAD_MAX_BYTES", "8589934592").parse::<u64>()?;
    anyhow::ensure!(
        (1048576..=68719476736).contains(&max_upload),
        "invalid upload limit"
    );
    Ok(Files::new(
        PathBuf::from(env("SERVER_MOUNT_PATH", "/workspace")),
        max_upload,
    )?)
}

fn telemetry_settings(environment: String) -> TelemetryConfig {
    TelemetryConfig {
        endpoint: env("OTEL_ENDPOINT", ""),
        bearer_token: secret("OTEL_BEARER_TOKEN").to_string(),
        environment,
        service_name: env("OTEL_SERVICE_NAME", "briareus-control-panel-api"),
        scope: "control-panel-api".into(),
        namespace: env("OTEL_NAMESPACE", "briareus"),
        metric_interval: Duration::from_secs(30),
    }
}

async fn startup_telemetry(
    environment: String,
) -> anyhow::Result<(Telemetry, Option<Arc<TelemetryProviders>>)> {
    let settings = telemetry_settings(environment);
    let telemetry = Telemetry::new(&settings)?;
    let providers = tokio::task::spawn_blocking(move || {
        TelemetryProviders::start(settings, env!("CARGO_PKG_VERSION"), vec![])
    })
    .await??
    .map(Arc::new);
    Ok((telemetry, providers))
}

async fn initialize_dashboard_snapshots(snapshots: &Snapshots) -> anyhow::Result<()> {
    snapshots
        .ensure(
            WORKSPACE,
            "workspace_stats",
            json!({}),
            WORKSPACE_FRESH_SECONDS,
        )
        .await?;
    snapshots
        .ensure(
            OVERVIEW,
            "reverse_overview",
            json!({}),
            OVERVIEW_FRESH_SECONDS,
        )
        .await?;
    Ok(())
}

struct RuntimeServices {
    token: ServiceToken,
    identity: GatewayIdentity,
    directory: Directory,
    hands: Hands,
    files: Files,
    events: Events,
    telemetry: Telemetry,
    telemetry_providers: Option<Arc<TelemetryProviders>>,
}

impl RuntimeServices {
    async fn load(token: ServiceToken) -> anyhow::Result<Self> {
        let identity = gateway_service_identity(&token).await?;
        let environment = required_runtime_environment()?;
        let config = discovery_settings(&environment);
        let directory = Directory::new(config.clone())?;
        let hands = Hands::new(directory.clone())?;
        let files = operator_files()?;
        let (telemetry, telemetry_providers) = startup_telemetry(environment).await?;
        let events = Events::with_telemetry(&config, telemetry_providers.clone())?;
        Ok(Self {
            token,
            identity,
            directory,
            hands,
            files,
            events,
            telemetry,
            telemetry_providers,
        })
    }

    fn admin_state(
        self,
        accounts: Accounts,
        policies: Policies,
        snapshots: Snapshots,
    ) -> anyhow::Result<AdminState> {
        let skills = crate::skills::SkillsClient::new(&self.token)?;
        let grafana_policy = crate::grafana_policy::GrafanaPolicyClient::new(&self.token)?;
        let core = InternalState {
            accounts,
            policies,
            skills,
            grafana_policy,
            token: self.token,
            events: self.events,
        };
        Ok(AdminState::new(
            core,
            self.identity,
            self.directory,
            self.hands,
            self.files,
            snapshots,
            self.telemetry,
        ))
    }
}

struct RuntimePersistence {
    db: Database,
    accounts: Accounts,
    policies: Policies,
    snapshots: Snapshots,
}

impl RuntimePersistence {
    async fn load(cipher: CredentialCipher) -> anyhow::Result<Self> {
        let db = Database::connect(DatabaseSettings::from_env()?).await?;
        db.migrate().await?;
        let policies = Policies::new(db.clone(), cipher.clone());
        let accounts = Accounts::new(db.clone(), cipher);
        let snapshots = Snapshots::new(db.clone());
        initialize_dashboard_snapshots(&snapshots).await?;
        Ok(Self {
            db,
            accounts,
            policies,
            snapshots,
        })
    }
}

pub struct Runtime {
    pub admin: AdminState,
    pub db: Database,
    telemetry: Option<Arc<TelemetryProviders>>,
}
impl Runtime {
    fn attach_provider_account_administration(
        admin: AdminState,
        db: &Database,
    ) -> anyhow::Result<AdminState> {
        if !matches!(db, Database::Postgres(_)) {
            return Ok(admin);
        }
        let clients = ProviderAccountAdminClients::new(&secret("BRIAREUS_SERVICE_TOKEN"))?;
        Ok(admin.with_provider_account_admin(clients))
    }

    pub async fn from_env() -> anyhow::Result<Self> {
        let token = ServiceToken::new(&secret("BRIAREUS_SERVICE_TOKEN"))?;
        let cipher = CredentialCipher::new(&secret("BRIAREUS_ENCRYPTION_KEY"))?;
        let services = RuntimeServices::load(token).await?;
        let persistence = RuntimePersistence::load(cipher).await?;
        let telemetry = services.telemetry_providers.clone();
        let admin = services.admin_state(
            persistence.accounts,
            persistence.policies,
            persistence.snapshots,
        )?;
        let admin = Self::attach_provider_account_administration(admin, &persistence.db)?;
        Ok(Self {
            admin,
            db: persistence.db,
            telemetry,
        })
    }
    pub fn router(&self) -> Router {
        let mut router = app(self.admin.clone());
        if let Some(t) = &self.telemetry {
            router = router.layer(middleware::from_fn_with_state(t.clone(), observe));
        }
        router
    }
    pub fn workers(&self) -> Vec<JoinHandle<()>> {
        let s = &self.admin;
        let mut tasks = vec![
            tokio::spawn(s.core.events.clone().listen()),
            tokio::spawn(s.core.events.clone().listen_playwright()),
            tokio::spawn(s.telemetry.clone().run()),
            tokio::spawn(crate::appium_admin::run_health_projection(s.clone())),
        ];
        let state = s.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                if let Ok((workspace, workspace_meta)) = state.snapshots.view(WORKSPACE).await {
                    state
                        .publish(
                            "system.metrics",
                            "snapshot",
                            json!({
                                "workspace": workspace,
                                "workspace_meta": workspace_meta,
                            }),
                        )
                        .await;
                }
                let v = admin_hands::browser_value(&state)
                    .await
                    .unwrap_or_else(|_| json!({"available":false,"reason":"service_unavailable"}));
                state.publish("browser.runtime", "state", v).await;
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }));
        let state = s.clone();
        tasks.push(tokio::spawn(async move {
            // Gateway audit is read once per API node, not per connected tab.
            let mut cadence = tokio::time::interval(Duration::from_secs(5));
            cadence.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut previous: Option<serde_json::Value> = None;
            let mut unavailable = false;
            loop {
                cadence.tick().await;
                match state.identity.audit_recent(None, 100).await {
                    Ok(snapshot) => {
                        if previous.as_ref() != Some(&snapshot) || unavailable {
                            state
                                .publish("gateway.calls", "snapshot", snapshot.clone())
                                .await;
                        }
                        previous = Some(snapshot);
                        unavailable = false;
                    }
                    Err(_) => {
                        if !unavailable {
                            state
                                .publish(
                                    "gateway.calls",
                                    "unavailable",
                                    json!({"code":"gateway_audit_unavailable"}),
                                )
                                .await;
                        }
                        unavailable = true;
                    }
                }
            }
        }));
        let state = s.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                if state.hands.connected("ghidra").await
                    && state
                        .snapshots
                        .claim(OVERVIEW, i64::from(OVERVIEW_FRESH_SECONDS) - 10)
                        .await
                        .is_ok_and(|v| v)
                {
                    match snapshots::overview(&state.hands).await {
                        Ok(v) => {
                            let _ = state.snapshots.success(OVERVIEW, v).await;
                        }
                        Err(_) => {
                            let _ = state.snapshots.error(OVERVIEW).await;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }));
        let state = s.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                if state.hands.connected("server").await
                    && state
                        .snapshots
                        .claim(WORKSPACE, i64::from(WORKSPACE_FRESH_SECONDS) - 30)
                        .await
                        .is_ok_and(|v| v)
                {
                    let f = state.files.clone();
                    match tokio::task::spawn_blocking(move || f.stats()).await {
                        Ok(Ok(v)) => {
                            let _ = state.snapshots.success(WORKSPACE, v).await;
                        }
                        _ => {
                            let _ = state.snapshots.error(WORKSPACE).await;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(15)).await;
            }
        }));
        let state = s.clone();
        tasks.push(tokio::spawn(async move {
            loop {
                if state.hands.connected("ghidra").await
                    && let Ok(rows) = state.snapshots.coverage_due().await
                {
                    for (key, p, seconds) in rows {
                        if !state
                            .snapshots
                            .claim(&key, i64::from(seconds))
                            .await
                            .is_ok_and(|v| v)
                        {
                            continue;
                        }
                        match snapshots::coverage(&state.hands, &p).await {
                            Ok(v) => {
                                let _ = state.snapshots.success(&key, v).await;
                            }
                            Err(_) => {
                                let _ = state.snapshots.error(&key).await;
                            }
                        }
                    }
                }
                let _ =
                    tokio::time::timeout(Duration::from_secs(60), state.coverage_wake.notified())
                        .await;
            }
        }));
        tasks
    }
    pub async fn shutdown(self) {
        self.db.close().await;
        if let Some(t) = self.telemetry {
            let _ = tokio::task::spawn_blocking(move || t.shutdown()).await;
        }
    }
}
pub fn app(s: AdminState) -> Router {
    Router::new()
        .route("/health", get(|| async { Json(json!({"status":"ok"})) }))
        .merge(internal::router(s.core.clone()))
        .merge(admin::router(s.clone()))
        .merge(realtime::routes(s))
}
async fn observe(
    axum::extract::State(t): axum::extract::State<Arc<TelemetryProviders>>,
    request: Request,
    next: Next,
) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|v| v.as_str())
        .unwrap_or("unmatched")
        .to_owned();
    let method = request.method().to_string();
    let start = Instant::now();
    let mut span = t
        .tracer("briareus.control-panel-api")
        .span_builder(format!("{method} {route}"))
        .with_kind(SpanKind::Server)
        .with_attributes([
            KeyValue::new("http.request.method", method.clone()),
            KeyValue::new("http.route", route.clone()),
        ])
        .start(&t.tracer("briareus.control-panel-api"));
    let response = next.run(request).await;
    let code = i64::from(response.status().as_u16());
    span.set_attribute(KeyValue::new("http.response.status_code", code));
    if code >= 500 {
        span.set_status(Status::error("request failed"));
    }
    span.end();
    let attributes = [
        KeyValue::new("http.request.method", method),
        KeyValue::new("http.route", route),
        KeyValue::new("http.response.status_code", code),
    ];
    t.meter("briareus.control-panel-api")
        .f64_histogram("http.server.request.duration")
        .with_unit("s")
        .build()
        .record(start.elapsed().as_secs_f64(), &attributes);
    response
}
