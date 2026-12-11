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
    metrics::{Counter, Gauge, Histogram},
    trace::{Span, Status, TraceContextExt, Tracer as _},
};
use opentelemetry_sdk::{logs::SdkLogger, trace::SdkTracer};

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

#[derive(Clone, Default)]
pub(crate) struct SyncTelemetry {
    inner: Option<Arc<Instruments>>,
}
struct Instruments {
    tracer: SdkTracer,
    logger: SdkLogger,
    attempts: Counter<u64>,
    duration: Histogram<f64>,
    last_attempt: Gauge<u64>,
    last_verified: Gauge<u64>,
    last_updated: Gauge<u64>,
    webhook_admissions: Counter<u64>,
    webhook_queue_pending: Gauge<u64>,
    worker_heartbeat: Gauge<u64>,
    worker_errors: Counter<u64>,
    poll_last_checked: Gauge<u64>,
    poll_last_success: Gauge<u64>,
    poll_age: Gauge<f64>,
    poll_stale: Gauge<u64>,
    poll_interval: Gauge<u64>,
    stale_states: Mutex<HashMap<String, bool>>,
}

impl SyncTelemetry {
    pub(crate) fn new(telemetry: &Telemetry) -> Self {
        let Some((meter, tracer, logger)) = telemetry.owner_instruments("briareus.skills.sync")
        else {
            return Self::default();
        };
        let instruments = Instruments {
            tracer,
            logger,
            attempts: meter.u64_counter("skills.sync.attempts").build(),
            duration: meter
                .f64_histogram("skills.sync.duration")
                .with_unit("s")
                .build(),
            last_attempt: meter
                .u64_gauge("skills.sync.last_attempt_unix")
                .with_unit("s")
                .build(),
            last_verified: meter
                .u64_gauge("skills.sync.last_verified_unix")
                .with_unit("s")
                .build(),
            last_updated: meter
                .u64_gauge("skills.sync.last_applied_unix")
                .with_unit("s")
                .build(),
            webhook_admissions: meter.u64_counter("skills.webhook.admissions").build(),
            webhook_queue_pending: meter.u64_gauge("skills.webhook.queue_pending").build(),
            worker_heartbeat: meter
                .u64_gauge("skills.sync.worker_heartbeat_unix")
                .with_unit("s")
                .build(),
            worker_errors: meter.u64_counter("skills.sync.worker_errors").build(),
            poll_last_checked: meter
                .u64_gauge("skills.poll.last_checked_unix")
                .with_unit("s")
                .build(),
            poll_last_success: meter
                .u64_gauge("skills.poll.last_success_unix")
                .with_unit("s")
                .build(),
            poll_age: meter
                .f64_gauge("skills.poll.success_age")
                .with_unit("s")
                .build(),
            poll_stale: meter.u64_gauge("skills.poll.stale").build(),
            poll_interval: meter
                .u64_gauge("skills.poll.interval")
                .with_unit("s")
                .build(),
            stale_states: Mutex::new(HashMap::new()),
        };
        Self {
            inner: Some(Arc::new(instruments)),
        }
    }

    pub(crate) fn webhook_queue(&self, count: u64) {
        if let Some(inner) = &self.inner {
            inner.webhook_queue_pending.record(count, &[]);
        }
    }

    pub(crate) fn worker_tick(&self, worker: &'static str) {
        if let Some(inner) = &self.inner {
            inner
                .worker_heartbeat
                .record(now(), &[KeyValue::new("skills.worker", worker)]);
        }
    }

    pub(crate) fn worker_error(&self, worker: &'static str, stage: &'static str) {
        eprintln!("Skills Manager background failure: {worker}:{stage}");
        let Some(inner) = &self.inner else { return };
        let attrs = [
            KeyValue::new("skills.worker", worker),
            KeyValue::new("skills.phase", stage),
        ];
        inner.worker_errors.add(1, &attrs);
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

    pub(crate) fn webhook_admission(&self, status: u16, elapsed: Duration) {
        let Some(inner) = &self.inner else { return };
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
        let attrs = [
            KeyValue::new("skills.webhook.outcome", outcome),
            KeyValue::new("skills.error.category", category),
        ];
        inner.webhook_admissions.add(1, &attrs);
        // Admission is not a successful GitHub import. Sync metrics are emitted
        // only after the durable background job finishes its actual update.
        if outcome == "rejected" {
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
    }

    /// Recompute health from the one persisted current status, not from an
    /// in-memory timer that resets during a deployment. `stale` is explicit
    /// even when the first successful check never happened.
    pub(crate) fn polling_health(
        &self,
        source: &str,
        active: bool,
        interval_minutes: i64,
        last_checked: i64,
        last_success: i64,
    ) {
        let Some(inner) = &self.inner else { return };
        let attrs = [KeyValue::new("skills.source", source.to_owned())];
        let interval = u64::try_from(interval_minutes)
            .unwrap_or(0)
            .saturating_mul(60);
        inner.poll_interval.record(interval, &attrs);
        inner
            .poll_last_checked
            .record(u64::try_from(last_checked).unwrap_or(0), &attrs);
        inner
            .poll_last_success
            .record(u64::try_from(last_success).unwrap_or(0), &attrs);
        let age = now().saturating_sub(u64::try_from(last_success).unwrap_or(0));
        inner
            .poll_age
            .record(if last_success == 0 { 0.0 } else { age as f64 }, &attrs);
        let stale = active
            && interval > 0
            && (last_success == 0 || age > interval.saturating_mul(2).saturating_add(300));
        inner.poll_stale.record(u64::from(stale), &attrs);
        let transition = inner.stale_states.lock().ok().and_then(|mut states| {
            let before = states.insert(source.to_owned(), stale);
            (before != Some(stale)).then_some((before, stale))
        });
        if let Some((before, stale)) = transition {
            if stale {
                emit_diagnostic(
                    &inner.logger,
                    DiagnosticSeverity::Warning,
                    "Skills Manager scheduled GitHub verification overdue",
                    [("skills.source", source.to_owned())],
                );
            } else if active && before == Some(true) {
                emit_diagnostic(
                    &inner.logger,
                    DiagnosticSeverity::Info,
                    "Skills Manager scheduled GitHub verification recovered",
                    [("skills.source", source.to_owned())],
                );
            }
        }
    }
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
        let outcome = event.result.as_str();
        let attrs = [
            KeyValue::new("skills.source", event.source.to_owned()),
            KeyValue::new("skills.trigger", event.trigger.as_str()),
            KeyValue::new("skills.result", outcome),
            KeyValue::new("skills.phase", event.phase.as_str()),
            KeyValue::new("skills.error.category", event.error_category),
        ];
        inner.attempts.add(1, &attrs);
        inner.duration.record(event.elapsed.as_secs_f64(), &attrs);
        let epoch = now();
        let source_attrs = [KeyValue::new("skills.source", event.source.to_owned())];
        inner.last_attempt.record(epoch, &source_attrs);
        if event.result != SyncResult::Failed {
            inner.last_verified.record(epoch, &source_attrs);
        }
        if event.result == SyncResult::Updated {
            inner.last_updated.record(epoch, &source_attrs);
        }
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
        let span_context = span.span_context().clone();
        span.end();
        if event.result != SyncResult::Unchanged {
            let _guard = Context::new()
                .with_remote_span_context(span_context)
                .attach();
            emit_diagnostic(
                &inner.logger,
                if event.result == SyncResult::Failed {
                    DiagnosticSeverity::Error
                } else {
                    DiagnosticSeverity::Info
                },
                if event.result == SyncResult::Failed {
                    "Skills Manager GitHub synchronization failed"
                } else {
                    "Skills Manager GitHub library updated"
                },
                [
                    ("skills.source", event.source.to_owned()),
                    ("skills.trigger", event.trigger.as_str().to_owned()),
                    ("skills.result", outcome.to_owned()),
                    ("skills.phase", event.phase.as_str().to_owned()),
                    ("skills.error.category", event.error_category.to_owned()),
                ],
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_exporter_is_noop_for_background_operations() {
        let observer = SyncTelemetry::default();
        observer.worker_tick("poll");
        observer.worker_error("webhook", "claim");
        observer.webhook_admission(401, Duration::from_millis(5));
        observer.polling_health("fixture", true, 60, 0, 0);
        observer.observe(SyncObservation {
            source: "fixture",
            trigger: briareus_skills_registry::sync_observer::SyncTrigger::Manual,
            result: SyncResult::Failed,
            phase: briareus_skills_registry::sync_observer::SyncPhase::FetchHead,
            error_category: "unavailable",
            elapsed: Duration::from_millis(9),
        });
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn emits_sync_metrics_traces_and_diagnostics_to_existing_otlp_transport() {
        let observed: Observed = Arc::new(Mutex::new(BTreeMap::new()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/v1/metrics", post(record))
            .route("/v1/traces", post(record))
            .route("/v1/logs", post(record))
            .with_state(observed.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = TelemetryConfig {
            endpoint,
            bearer_token: String::new(),
            environment: "test".into(),
            service_name: "briareus-skills-manager".into(),
            scope: "skills-manager".into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(1),
        };
        let telemetry = tokio::task::spawn_blocking(move || Telemetry::start(config))
            .await
            .unwrap()
            .unwrap();
        assert!(telemetry.enabled());
        let sync = SyncTelemetry::new(&telemetry);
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
        sync.worker_tick("poll");
        sync.worker_error("webhook", "delivery_claim");
        sync.webhook_queue(2);
        sync.webhook_admission(202, Duration::from_millis(1));
        sync.polling_health("fixture", true, 60, 0, 0);
        let current = now() as i64;
        sync.polling_health("fixture", true, 60, current, current);
        tokio::time::sleep(Duration::from_millis(1450)).await;
        tokio::task::spawn_blocking(move || telemetry.shutdown())
            .await
            .unwrap();
        let received = observed.lock().unwrap();
        for (path, expected) in [
            ("/v1/metrics", "skills.sync.attempts"),
            ("/v1/traces", "skills.sync"),
            ("/v1/logs", "Skills Manager"),
        ] {
            let records = received
                .get(path)
                .unwrap_or_else(|| panic!("missing {path}"));
            assert!(
                records
                    .iter()
                    .any(|body| String::from_utf8_lossy(body).contains(expected)),
                "expected {expected} in {path} payload"
            );
        }
        assert!(received["/v1/metrics"].iter().any(|body| {
            let data = String::from_utf8_lossy(body);
            data.contains("skills.poll.stale") && data.contains("skills.webhook.queue_pending")
        }));
        assert!(received["/v1/logs"].iter().any(|body| {
            String::from_utf8_lossy(body).contains("scheduled GitHub verification recovered")
        }));
        drop(received);
        server.abort();
    }
}
