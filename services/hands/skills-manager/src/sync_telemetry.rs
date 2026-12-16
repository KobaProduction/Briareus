//! Skills Manager update observability, using the existing Hand OTLP exporters.
//! Every dimension is source-bounded or a fixed enum. Never record URLs, SHAs,
//! webhook payloads, signing secrets, skill contents or credentials.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use briareus_hand_core::Telemetry;
use briareus_skills_registry::sync_observer::{SyncObservation, SyncObserver, SyncResult};
use briareus_telemetry::{DiagnosticSeverity, emit_diagnostic};
use opentelemetry::{
    Context, KeyValue,
    metrics::{Counter, Gauge, Histogram, Meter},
    trace::{Span, Status, TraceContextExt, Tracer as _},
};
use opentelemetry_sdk::{logs::SdkLogger, trace::SdkTracer};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

#[derive(Clone, Copy)]
pub(crate) struct PollingHealth<'a> {
    pub source: &'a str,
    pub active: bool,
    pub interval_minutes: i64,
    pub last_checked: i64,
    pub last_success: i64,
}

#[derive(Clone, Default)]
pub(crate) struct SyncTelemetry {
    inner: Option<Arc<Instruments>>,
}

fn unix_gauge(meter: &Meter, name: &'static str) -> Gauge<u64> {
    meter.u64_gauge(name).with_unit("s").build()
}

struct SyncMetrics {
    attempts: Counter<u64>,
    duration: Histogram<f64>,
    last_attempt: Gauge<u64>,
    last_verified: Gauge<u64>,
    last_updated: Gauge<u64>,
}

impl SyncMetrics {
    fn new(meter: &Meter) -> Self {
        Self {
            attempts: meter.u64_counter("skills.sync.attempts").build(),
            duration: meter
                .f64_histogram("skills.sync.duration")
                .with_unit("s")
                .build(),
            last_attempt: unix_gauge(meter, "skills.sync.last_attempt_unix"),
            last_verified: unix_gauge(meter, "skills.sync.last_verified_unix"),
            last_updated: unix_gauge(meter, "skills.sync.last_applied_unix"),
        }
    }
}

struct WebhookMetrics {
    admissions: Counter<u64>,
    queue_pending: Gauge<u64>,
}

impl WebhookMetrics {
    fn new(meter: &Meter) -> Self {
        Self {
            admissions: meter.u64_counter("skills.webhook.admissions").build(),
            queue_pending: meter.u64_gauge("skills.webhook.queue_pending").build(),
        }
    }
}

struct WorkerMetrics {
    heartbeat: Gauge<u64>,
    errors: Counter<u64>,
}

impl WorkerMetrics {
    fn new(meter: &Meter) -> Self {
        Self {
            heartbeat: meter
                .u64_gauge("skills.sync.worker_heartbeat_unix")
                .with_unit("s")
                .build(),
            errors: meter.u64_counter("skills.sync.worker_errors").build(),
        }
    }
}

struct PollMetrics {
    last_checked: Gauge<u64>,
    last_success: Gauge<u64>,
    age: Gauge<f64>,
    stale: Gauge<u64>,
    interval: Gauge<u64>,
}

impl PollMetrics {
    fn new(meter: &Meter) -> Self {
        Self {
            last_checked: unix_gauge(meter, "skills.poll.last_checked_unix"),
            last_success: unix_gauge(meter, "skills.poll.last_success_unix"),
            age: meter
                .f64_gauge("skills.poll.success_age")
                .with_unit("s")
                .build(),
            stale: meter.u64_gauge("skills.poll.stale").build(),
            interval: unix_gauge(meter, "skills.poll.interval"),
        }
    }
}

struct Instruments {
    tracer: SdkTracer,
    logger: SdkLogger,
    sync: SyncMetrics,
    webhook: WebhookMetrics,
    worker: WorkerMetrics,
    poll: PollMetrics,
    stale_states: Mutex<HashMap<String, bool>>,
}

impl Instruments {
    fn new(meter: Meter, tracer: SdkTracer, logger: SdkLogger) -> Self {
        Self {
            tracer,
            logger,
            sync: SyncMetrics::new(&meter),
            webhook: WebhookMetrics::new(&meter),
            worker: WorkerMetrics::new(&meter),
            poll: PollMetrics::new(&meter),
            stale_states: Mutex::new(HashMap::new()),
        }
    }
}

impl SyncTelemetry {
    pub(crate) fn new(telemetry: &Telemetry) -> Self {
        let Some((meter, tracer, logger)) = telemetry.owner_instruments("briareus.skills.sync")
        else {
            return Self::default();
        };
        Self {
            inner: Some(Arc::new(Instruments::new(meter, tracer, logger))),
        }
    }

    pub(crate) fn webhook_queue(&self, count: u64) {
        if let Some(inner) = &self.inner {
            inner.webhook.queue_pending.record(count, &[]);
        }
    }

    pub(crate) fn worker_tick(&self, worker: &'static str) {
        if let Some(inner) = &self.inner {
            inner
                .worker
                .heartbeat
                .record(now(), &[KeyValue::new("skills.worker", worker)]);
        }
    }

    pub(crate) fn worker_error(&self, worker: &'static str, stage: &'static str) {
        eprintln!("Skills Manager background failure: {worker}:{stage}");
        let Some(inner) = &self.inner else { return };
        record_worker_error(inner, worker, stage);
    }

    pub(crate) fn webhook_admission(&self, status: u16, elapsed: Duration) {
        let Some(inner) = &self.inner else { return };
        let (outcome, category) = webhook_status(status);
        let attrs = webhook_attributes(outcome, category);
        inner.webhook.admissions.add(1, &attrs);
        if outcome == "rejected" {
            record_rejected_admission(inner, attrs, elapsed);
        }
    }

    pub(crate) fn polling_health(&self, health: PollingHealth<'_>) {
        let Some(inner) = &self.inner else { return };
        let snapshot = PollSnapshot::from_health(health);
        record_poll_metrics(inner, health, snapshot);
        report_stale_transition(inner, health, snapshot.stale);
    }
}

fn record_worker_error(inner: &Instruments, worker: &'static str, stage: &'static str) {
    let attrs = [
        KeyValue::new("skills.worker", worker),
        KeyValue::new("skills.phase", stage),
    ];
    inner.worker.errors.add(1, &attrs);
    emit_diagnostic(
        &inner.logger,
        DiagnosticSeverity::Error,
        "Skills Manager background worker failed",
        [
            ("skills.worker", worker.to_owned()),
            ("skills.phase", stage.to_owned()),
        ],
    );
}

fn webhook_status(status: u16) -> (&'static str, &'static str) {
    let outcome = match status {
        200 => "ping",
        202 => "queued",
        204 => "ignored",
        _ => "rejected",
    };
    let category = match status {
        200 | 202 | 204 => "none",
        400 => "malformed",
        401 => "authentication",
        409 => "not_ready",
        413 => "too_large",
        429 => "queue_full",
        503 => "storage_unavailable",
        _ => "other",
    };
    (outcome, category)
}

fn webhook_attributes(outcome: &'static str, category: &'static str) -> [KeyValue; 2] {
    [
        KeyValue::new("skills.webhook.outcome", outcome),
        KeyValue::new("skills.error.category", category),
    ]
}

fn record_rejected_admission(inner: &Instruments, attrs: [KeyValue; 2], elapsed: Duration) {
    let start = SystemTime::now()
        .checked_sub(elapsed)
        .unwrap_or_else(SystemTime::now);
    let mut span = inner
        .tracer
        .span_builder("skills.webhook.admission")
        .with_start_time(start)
        .start(&inner.tracer);
    span.set_attributes(attrs.to_vec());
    span.set_status(Status::error("Webhook admission rejected"));
    span.end();
}

#[derive(Clone, Copy)]
struct PollSnapshot {
    interval: u64,
    last_checked: u64,
    last_success: u64,
    age: u64,
    stale: bool,
}

impl PollSnapshot {
    fn from_health(health: PollingHealth<'_>) -> Self {
        let interval = u64::try_from(health.interval_minutes)
            .unwrap_or(0)
            .saturating_mul(60);
        let last_checked = u64::try_from(health.last_checked).unwrap_or(0);
        let last_success = u64::try_from(health.last_success).unwrap_or(0);
        let age = now().saturating_sub(last_success);
        let stale = health.active
            && interval > 0
            && (last_success == 0 || age > interval.saturating_mul(2).saturating_add(300));
        Self {
            interval,
            last_checked,
            last_success,
            age,
            stale,
        }
    }
}

fn poll_age(health: PollingHealth<'_>, snapshot: PollSnapshot) -> f64 {
    if health.last_success == 0 {
        0.0
    } else {
        snapshot.age as f64
    }
}

fn record_poll_metrics(inner: &Instruments, health: PollingHealth<'_>, snapshot: PollSnapshot) {
    let attrs = [KeyValue::new("skills.source", health.source.to_owned())];
    inner.poll.interval.record(snapshot.interval, &attrs);
    inner
        .poll
        .last_checked
        .record(snapshot.last_checked, &attrs);
    inner
        .poll
        .last_success
        .record(snapshot.last_success, &attrs);
    inner.poll.age.record(poll_age(health, snapshot), &attrs);
    inner.poll.stale.record(u64::from(snapshot.stale), &attrs);
}

fn report_stale_transition(inner: &Instruments, health: PollingHealth<'_>, stale: bool) {
    let transition = inner.stale_states.lock().ok().and_then(|mut states| {
        let before = states.insert(health.source.to_owned(), stale);
        (before != Some(stale)).then_some((before, stale))
    });
    if let Some((before, stale)) = transition {
        if stale {
            report_stale(inner, health.source);
        } else if health.active && before == Some(true) {
            report_recovered(inner, health.source);
        }
    }
}

fn report_stale(inner: &Instruments, source: &str) {
    emit_diagnostic(
        &inner.logger,
        DiagnosticSeverity::Warning,
        "Skills Manager scheduled GitHub verification overdue",
        [("skills.source", source.to_owned())],
    );
}

fn report_recovered(inner: &Instruments, source: &str) {
    emit_diagnostic(
        &inner.logger,
        DiagnosticSeverity::Info,
        "Skills Manager scheduled GitHub verification recovered",
        [("skills.source", source.to_owned())],
    );
}

fn sync_attributes(event: SyncObservation<'_>) -> [KeyValue; 5] {
    [
        KeyValue::new("skills.source", event.source.to_owned()),
        KeyValue::new("skills.trigger", event.trigger.as_str()),
        KeyValue::new("skills.result", event.result.as_str()),
        KeyValue::new("skills.phase", event.phase.as_str()),
        KeyValue::new("skills.error.category", event.error_category),
    ]
}

fn record_sync_metrics(inner: &Instruments, event: SyncObservation<'_>, attrs: &[KeyValue; 5]) {
    inner.sync.attempts.add(1, attrs);
    inner
        .sync
        .duration
        .record(event.elapsed.as_secs_f64(), attrs);
    let epoch = now();
    let source_attrs = [KeyValue::new("skills.source", event.source.to_owned())];
    inner.sync.last_attempt.record(epoch, &source_attrs);
    if event.result != SyncResult::Failed {
        inner.sync.last_verified.record(epoch, &source_attrs);
    }
    if event.result == SyncResult::Updated {
        inner.sync.last_updated.record(epoch, &source_attrs);
    }
}

fn record_sync_span(
    inner: &Instruments,
    event: SyncObservation<'_>,
    attrs: &[KeyValue; 5],
) -> opentelemetry::trace::SpanContext {
    let started = SystemTime::now()
        .checked_sub(event.elapsed)
        .unwrap_or_else(SystemTime::now);
    let mut span = inner
        .tracer
        .span_builder("skills.sync")
        .with_start_time(started)
        .start(&inner.tracer);
    span.set_attributes(attrs.to_vec());
    if event.result == SyncResult::Failed {
        span.set_status(Status::error("GitHub sync failed"));
    }
    let context = span.span_context().clone();
    span.end();
    context
}

fn sync_diagnostic_summary(result: SyncResult) -> (DiagnosticSeverity, &'static str) {
    if result == SyncResult::Failed {
        (
            DiagnosticSeverity::Error,
            "Skills Manager GitHub synchronization failed",
        )
    } else {
        (
            DiagnosticSeverity::Info,
            "Skills Manager GitHub library updated",
        )
    }
}

fn sync_diagnostic_fields(event: SyncObservation<'_>) -> [(&'static str, String); 5] {
    [
        ("skills.source", event.source.to_owned()),
        ("skills.trigger", event.trigger.as_str().to_owned()),
        ("skills.result", event.result.as_str().to_owned()),
        ("skills.phase", event.phase.as_str().to_owned()),
        ("skills.error.category", event.error_category.to_owned()),
    ]
}

fn sync_diagnostic(
    event: SyncObservation<'_>,
) -> (
    DiagnosticSeverity,
    &'static str,
    [(&'static str, String); 5],
) {
    let (severity, message) = sync_diagnostic_summary(event.result);
    (severity, message, sync_diagnostic_fields(event))
}

fn emit_sync_diagnostic(
    inner: &Instruments,
    event: SyncObservation<'_>,
    span_context: opentelemetry::trace::SpanContext,
) {
    if event.result == SyncResult::Unchanged {
        return;
    }
    let _guard = Context::new()
        .with_remote_span_context(span_context)
        .attach();
    let (severity, message, fields) = sync_diagnostic(event);
    emit_diagnostic(&inner.logger, severity, message, fields);
}

impl SyncObserver for SyncTelemetry {
    fn observe(&self, event: SyncObservation<'_>) {
        if event.result == SyncResult::Failed {
            eprintln!(
                "Skills Manager GitHub sync failed: trigger={} phase={} category={}",
                event.trigger.as_str(),
                event.phase.as_str(),
                event.error_category
            );
        }
        let Some(inner) = &self.inner else { return };
        let attrs = sync_attributes(event);
        record_sync_metrics(inner, event, &attrs);
        let context = record_sync_span(inner, event, &attrs);
        emit_sync_diagnostic(inner, event, context);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_disabled_operations(observer: &SyncTelemetry) {
        observer.worker_tick("poll");
        observer.worker_error("webhook", "claim");
        observer.webhook_admission(401, Duration::from_millis(5));
        observer.polling_health(PollingHealth {
            source: "fixture",
            active: true,
            interval_minutes: 60,
            last_checked: 0,
            last_success: 0,
        });
        observer.observe(SyncObservation {
            source: "fixture",
            trigger: briareus_skills_registry::sync_observer::SyncTrigger::Manual,
            result: SyncResult::Failed,
            phase: briareus_skills_registry::sync_observer::SyncPhase::FetchHead,
            error_category: "unavailable",
            elapsed: Duration::from_millis(9),
        });
    }

    #[test]
    fn disabled_exporter_is_noop_for_background_operations() {
        record_disabled_operations(&SyncTelemetry::default());
    }
}

#[cfg(test)]
mod otlp_contract_tests {
    use super::*;
    use axum::{
        Router,
        body::Bytes,
        extract::{OriginalUri, State},
        routing::post,
    };
    use briareus_hand_core::TelemetryConfig;
    use briareus_skills_registry::sync_observer::{SyncPhase, SyncTrigger};
    use std::{collections::BTreeMap, sync::Mutex, time::Duration};

    type Observed = Arc<Mutex<BTreeMap<String, Vec<Vec<u8>>>>>;

    async fn record(OriginalUri(uri): OriginalUri, State(observed): State<Observed>, body: Bytes) {
        observed
            .lock()
            .unwrap()
            .entry(uri.path().to_owned())
            .or_default()
            .push(body.to_vec());
    }

    async fn start_collector() -> (Observed, String, tokio::task::JoinHandle<()>) {
        let observed: Observed = Arc::new(Mutex::new(BTreeMap::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v1/metrics", post(record))
            .route("/v1/traces", post(record))
            .route("/v1/logs", post(record))
            .with_state(observed.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (observed, endpoint, server)
    }

    async fn start_telemetry(endpoint: String) -> Telemetry {
        let config = TelemetryConfig {
            endpoint,
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "briareus-skills-manager".into(),
            scope: "skills-manager".into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(1),
        };
        tokio::task::spawn_blocking(move || Telemetry::start(config))
            .await
            .unwrap()
            .unwrap()
    }

    fn record_sync_outcomes(sync: &SyncTelemetry) {
        sync.observe(SyncObservation {
            source: "fixture",
            trigger: SyncTrigger::Manual,
            result: SyncResult::Updated,
            phase: SyncPhase::Persist,
            error_category: "none",
            elapsed: Duration::from_millis(32),
        });
        sync.observe(SyncObservation {
            source: "fixture",
            trigger: SyncTrigger::Poll,
            result: SyncResult::Failed,
            phase: SyncPhase::FetchHead,
            error_category: "unavailable",
            elapsed: Duration::from_millis(15),
        });
    }

    fn record_worker_events(sync: &SyncTelemetry) {
        sync.worker_tick("poll");
        sync.worker_error("webhook", "delivery_claim");
        sync.webhook_queue(2);
        sync.webhook_admission(202, Duration::from_millis(1));
    }

    fn record_polling_states(sync: &SyncTelemetry) {
        sync.polling_health(PollingHealth {
            source: "fixture",
            active: true,
            interval_minutes: 60,
            last_checked: 0,
            last_success: 0,
        });
        let current = now() as i64;
        sync.polling_health(PollingHealth {
            source: "fixture",
            active: true,
            interval_minutes: 60,
            last_checked: current,
            last_success: current,
        });
    }

    fn record_contract_events(sync: &SyncTelemetry) {
        record_sync_outcomes(sync);
        record_worker_events(sync);
        record_polling_states(sync);
    }

    fn assert_payload_contains(
        records: &BTreeMap<String, Vec<Vec<u8>>>,
        path: &str,
        expected: &str,
    ) {
        let bodies = records
            .get(path)
            .unwrap_or_else(|| panic!("missing {path}"));
        assert!(
            bodies
                .iter()
                .any(|body| String::from_utf8_lossy(body).contains(expected)),
            "expected {expected} in {path} payload"
        );
    }

    fn assert_sync_payloads(received: &BTreeMap<String, Vec<Vec<u8>>>) {
        assert_payload_contains(received, "/v1/metrics", "skills.sync.attempts");
        assert_payload_contains(received, "/v1/traces", "skills.sync");
        assert_payload_contains(received, "/v1/logs", "Skills Manager");
    }

    fn assert_poll_payloads(received: &BTreeMap<String, Vec<Vec<u8>>>) {
        assert!(received["/v1/metrics"].iter().any(|body| {
            let data = String::from_utf8_lossy(body);
            data.contains("skills.poll.stale") && data.contains("skills.webhook.queue_pending")
        }));
    }

    fn assert_recovery_log(received: &BTreeMap<String, Vec<Vec<u8>>>) {
        assert!(received["/v1/logs"].iter().any(|body| {
            String::from_utf8_lossy(body).contains("scheduled GitHub verification recovered")
        }));
    }

    fn assert_otlp_payloads(observed: &Observed) {
        let received = observed.lock().unwrap();
        assert_sync_payloads(&received);
        assert_poll_payloads(&received);
        assert_recovery_log(&received);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn emits_sync_metrics_traces_and_diagnostics_to_existing_otlp_transport() {
        let (observed, endpoint, server) = start_collector().await;
        let telemetry = start_telemetry(endpoint).await;
        assert!(telemetry.enabled());
        record_contract_events(&SyncTelemetry::new(&telemetry));
        tokio::time::sleep(Duration::from_millis(1450)).await;
        tokio::task::spawn_blocking(move || telemetry.shutdown())
            .await
            .unwrap();
        assert_otlp_payloads(&observed);
        server.abort();
    }
}
