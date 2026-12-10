use crate::{
    accounts::Accounts,
    admin::{self, AdminState, OwnerClients},
    admin_hands,
    audit::Audit,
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

pub struct Runtime {
    pub admin: AdminState,
    pub db: Database,
    telemetry: Option<Arc<TelemetryProviders>>,
}
impl Runtime {
    pub async fn from_env() -> anyhow::Result<Self> {
        let token = ServiceToken::new(&secret("BRIAREUS_SERVICE_TOKEN"))?;
        let cipher = CredentialCipher::new(&secret("BRIAREUS_ENCRYPTION_KEY"))?;
        // A loopback-only integration fixture may start the real Gateway and
        // API on independently allocated ports. Production has a fixed origin.
        let identity = match std::env::var("CONTROL_PANEL_TEST_GATEWAY_ORIGIN") {
            Err(std::env::VarError::NotPresent) => GatewayIdentity::connect(&token).await?,
            Ok(origin) => {
                let url = url::Url::parse(&origin)?;
                anyhow::ensure!(
                    env("DEPLOYMENT_ENVIRONMENT", "") == "test"
                        && env("CONTROL_PANEL_DATABASE_BACKEND", "") == "sqlite"
                        && env("BIND_HOST", "") == "127.0.0.1"
                        && url.scheme() == "http"
                        && url.host_str() == Some("127.0.0.1")
                        && url.port().is_some()
                        && url.path() == "/"
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none(),
                    "test identity transport requires isolated loopback SQLite runtime"
                );
                GatewayIdentity::connect_at(&token, &origin).await?
            }
            Err(_) => anyhow::bail!("invalid test identity transport"),
        };
        let environment = env("DEPLOYMENT_ENVIRONMENT", "");
        anyhow::ensure!(
            !environment.is_empty(),
            "DEPLOYMENT_ENVIRONMENT is required"
        );
        let config = DiscoveryConfig {
            enabled: true,
            valkey_url: env("VALKEY_URL", "redis://valkey:6379/0"),
            username: env("VALKEY_USERNAME", "default"),
            password: secret("VALKEY_PASSWORD").to_string(),
            namespace: env("VALKEY_NAMESPACE", "briareus:v1"),
            environment: environment.clone(),
        };
        let directory = Directory::new(config.clone())?;
        let hands = Hands::new(directory.clone())?;
        let max_upload = env("FILE_UPLOAD_MAX_BYTES", "8589934592").parse::<u64>()?;
        anyhow::ensure!(
            (1048576..=68719476736).contains(&max_upload),
            "invalid upload limit"
        );
        let files = Files::new(
            PathBuf::from(env("SERVER_MOUNT_PATH", "/workspace")),
            max_upload,
        )?;
        let otel = TelemetryConfig {
            endpoint: env("OTEL_ENDPOINT", ""),
            bearer_token: secret("OTEL_BEARER_TOKEN").to_string(),
            environment,
            service_name: env("OTEL_SERVICE_NAME", "briareus-control-panel-api"),
            scope: "control-panel-api".into(),
            namespace: env("OTEL_NAMESPACE", "briareus"),
            metric_interval: Duration::from_secs(30),
        };
        let telemetry = Telemetry::new(&otel)?;
        let telemetry_providers = tokio::task::spawn_blocking(move || {
            TelemetryProviders::start(otel, env!("CARGO_PKG_VERSION"), vec![])
        })
        .await??
        .map(Arc::new);
        let events = Events::with_telemetry(&config, telemetry_providers.clone())?;
        let db = Database::connect(DatabaseSettings::from_env()?).await?;
        db.migrate().await?;
        let policies = Policies::new(db.clone(), cipher.clone());
        policies.audit().await?;
        let accounts = Accounts::new(db.clone(), cipher);
        let audit = Audit::new(db.clone(), policies.clone());
        let snapshots = Snapshots::new(db.clone());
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
        let admin = AdminState::new(
            InternalState {
                accounts,
                policies,
                audit,
                skills: crate::skills::SkillsClient::new(&token)?,
                grafana_policy: crate::grafana_policy::GrafanaPolicyClient::new(&token)?,
                token,
                events,
            },
            identity,
            directory,
            hands,
            files,
            snapshots,
            telemetry,
        );
        let admin = if matches!(&db, Database::Postgres(_)) {
            admin.with_owners(OwnerClients::new(&secret("BRIAREUS_SERVICE_TOKEN"))?)
        } else {
            admin
        };
        Ok(Self {
            admin,
            db,
            telemetry: telemetry_providers,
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
                let mut interval = 3600;
                if let Ok(config) = state.core.policies.audit().await {
                    interval =
                        u64::try_from(config.maintenance_interval_minutes).unwrap_or(60) * 60;
                    if let Ok(n) = state.core.audit.cleanup().await
                        && n > 0
                    {
                        state
                            .publish("mcp.calls", "retention_applied", json!({"removed":n}))
                            .await;
                    }
                }
                tokio::time::sleep(Duration::from_secs(interval)).await;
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
