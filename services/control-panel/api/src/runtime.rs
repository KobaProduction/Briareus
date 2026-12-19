use crate::{
    accounts::Accounts,
    admin::{self, AdminState, ProviderAccountAdminClients},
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
    runtime_reconciliation::{
        GHIDRA_OVERVIEW_FRESHNESS_SECONDS, WORKSPACE_STATISTICS_FRESHNESS_SECONDS,
    },
    snapshots::{OVERVIEW, Snapshots, WORKSPACE},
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
            require_isolated_test_origin(&origin, |name| env(name, ""))?;
            Ok(GatewayIdentity::connect_at(token, &origin).await?)
        }
        Err(_) => anyhow::bail!("invalid test identity transport"),
    }
}

pub(crate) fn require_isolated_test_origin(
    origin: &str,
    setting: impl Fn(&str) -> String,
) -> anyhow::Result<()> {
    let url = url::Url::parse(origin)?;
    let isolated = setting("DEPLOYMENT_ENVIRONMENT") == "test"
        && setting("CONTROL_PANEL_DATABASE_BACKEND") == "sqlite"
        && setting("BIND_HOST") == "127.0.0.1";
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
            WORKSPACE_STATISTICS_FRESHNESS_SECONDS,
        )
        .await?;
    snapshots
        .ensure(
            OVERVIEW,
            "reverse_overview",
            json!({}),
            GHIDRA_OVERVIEW_FRESHNESS_SECONDS,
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

    fn admin_clients(
        &self,
    ) -> anyhow::Result<(
        crate::skills::SkillsClient,
        crate::grafana_policy::GrafanaPolicyClient,
    )> {
        Ok((
            crate::skills::SkillsClient::new(&self.token)?,
            crate::grafana_policy::GrafanaPolicyClient::new(&self.token)?,
        ))
    }

    fn admin_state(
        self,
        accounts: Accounts,
        policies: Policies,
        snapshots: Snapshots,
    ) -> anyhow::Result<AdminState> {
        let (skills, grafana_policy) = self.admin_clients()?;
        let core = InternalState {
            accounts,
            policies,
            skills,
            grafana_policy,
            token: self.token,
            events: self.events,
        };
        let dependencies = crate::admin::AdminDependencies {
            identity: self.identity,
            directory: self.directory,
            hands: self.hands,
            files: self.files,
            snapshots,
            telemetry: self.telemetry,
        };
        Ok(AdminState::new(core, dependencies))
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
        let workspace = persistence.db.open_workspace_admission().await?;
        let admin = Self::attach_provider_account_administration(admin, &persistence.db)?
            .with_workspace_admission(workspace);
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
    pub fn spawn_background_tasks(&self) -> Vec<JoinHandle<()>> {
        crate::runtime_reconciliation::spawn(&self.admin)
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
fn observation_span(telemetry: &TelemetryProviders, method: &str, route: &str) -> impl Span {
    telemetry
        .tracer("briareus.control-panel-api")
        .span_builder(format!("{method} {route}"))
        .with_kind(SpanKind::Server)
        .with_attributes([
            KeyValue::new("http.request.method", method.to_owned()),
            KeyValue::new("http.route", route.to_owned()),
        ])
        .start(&telemetry.tracer("briareus.control-panel-api"))
}

fn end_request_span(mut span: impl Span, status: i64) {
    span.set_attribute(KeyValue::new("http.response.status_code", status));
    if status >= 500 {
        span.set_status(Status::error("request failed"));
    }
    span.end();
}

fn record_request_latency(
    telemetry: &TelemetryProviders,
    method: String,
    route: String,
    status: i64,
    elapsed: Duration,
) {
    let attributes = [
        KeyValue::new("http.request.method", method),
        KeyValue::new("http.route", route),
        KeyValue::new("http.response.status_code", status),
    ];
    telemetry
        .meter("briareus.control-panel-api")
        .f64_histogram("http.server.request.duration")
        .with_unit("s")
        .build()
        .record(elapsed.as_secs_f64(), &attributes);
}

async fn observe(
    axum::extract::State(telemetry): axum::extract::State<Arc<TelemetryProviders>>,
    request: Request,
    next: Next,
) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|value| value.as_str())
        .unwrap_or("unmatched")
        .to_owned();
    let method = request.method().to_string();
    let start = Instant::now();
    let span = observation_span(&telemetry, &method, &route);
    let response = next.run(request).await;
    let status = i64::from(response.status().as_u16());
    end_request_span(span, status);
    record_request_latency(&telemetry, method, route, status, start.elapsed());
    response
}
