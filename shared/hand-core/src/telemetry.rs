//! Hand-specific telemetry instruments on the shared bounded OTLP runtime.
use crate::HandError;
pub use briareus_telemetry::TelemetryConfig;
use briareus_telemetry::{DiagnosticSeverity, TelemetryProviders, emit_diagnostic};
use opentelemetry::{
    Context, KeyValue,
    metrics::{Counter, Gauge, Histogram},
    trace::{Span, SpanKind, Status, TraceContextExt, Tracer as _},
};
use opentelemetry_sdk::{logs::SdkLogger, trace::SdkTracer};
use std::{
    sync::{Arc, Mutex},
    time::{Instant, SystemTime},
};

// A task-local parent is retained across async awaits without attaching an
// OpenTelemetry thread-local guard to a movable Tokio task.
#[derive(Clone, Copy)]
struct ResponseShapeMismatch {
    stage: &'static str,
    expected: &'static str,
    observed: &'static str,
}

struct ActiveToolTrace {
    scope: &'static str,
    context: Context,
    tracer: SdkTracer,
    response_shape: Mutex<Option<ResponseShapeMismatch>>,
}
tokio::task_local! { static ACTIVE_TOOL: ActiveToolTrace; }

/// Record only fixed, source-defined response-shape labels for an active tool.
/// Never pass provider payloads, object keys, URLs, credentials or user input.
pub fn note_response_shape_mismatch(
    scope: &'static str,
    stage: &'static str,
    expected: &'static str,
    observed: &'static str,
) {
    let _ = ACTIVE_TOOL.try_with(|active| {
        if active.scope == scope
            && let Ok(mut current) = active.response_shape.lock()
        {
            *current = Some(ResponseShapeMismatch {
                stage,
                expected,
                observed,
            });
        }
    });
}

pub(crate) fn provider_span(
    scope: &'static str,
    method: &str,
) -> Option<opentelemetry_sdk::trace::Span> {
    ACTIVE_TOOL
        .try_with(|active| {
            if active.scope != scope {
                return None;
            }
            Some(
                active
                    .tracer
                    .span_builder(format!("provider.{scope}.http"))
                    .with_kind(SpanKind::Client)
                    .with_attributes(vec![
                        KeyValue::new("provider", scope),
                        KeyValue::new("http.request.method", method.to_owned()),
                    ])
                    .start_with_context(&active.tracer, &active.context),
            )
        })
        .ok()
        .flatten()
}

/// Non-sensitive, validated MCP flow attributes. Keeping them together
/// prevents positional argument swaps between independent Hand callers.
pub struct PlaywrightFlowRecord<'a> {
    pub call_id: &'a str,
    pub route: &'static str,
    pub session_id: &'a str,
    pub page_target: &'static str,
    pub new_tab: &'static str,
    pub tool: &'a str,
    pub stage: &'static str,
    pub outcome: &'static str,
    pub detail: &'a str,
}

#[derive(Clone)]
pub struct Telemetry {
    inner: Option<Arc<TelemetryInner>>,
}

struct TelemetryInner {
    providers: TelemetryProviders,
    tracer: SdkTracer,
    logger: SdkLogger,
    calls: Counter<u64>,
    failures: Counter<u64>,
    rejections: Counter<u64>,
    duration: Histogram<f64>,
    runtime_up: Gauge<u64>,
}

impl Telemetry {
    pub fn start(config: TelemetryConfig) -> Result<Self, HandError> {
        let scope = config.scope.clone();
        let Some(providers) = TelemetryProviders::start(
            config,
            env!("CARGO_PKG_VERSION"),
            vec![KeyValue::new("mcp.scope", scope.clone())],
        )
        .map_err(|_| HandError::Configuration)?
        else {
            return Ok(Self { inner: None });
        };
        let tracer = providers.tracer("briareus.hand");
        let meter = providers.meter("briareus.hand");
        let calls = meter.u64_counter("mcp.tool.calls").build();
        let failures = meter.u64_counter("mcp.tool.errors").build();
        let rejections = meter.u64_counter("mcp.tool.rejections").build();
        let duration = meter
            .f64_histogram("mcp.tool.duration")
            .with_unit("ms")
            .build();
        meter
            .u64_counter("mcp.runtime.started")
            .build()
            .add(1, &[KeyValue::new("mcp.scope", scope.clone())]);
        let runtime_up = meter.u64_gauge("mcp.runtime.up").build();
        runtime_up.record(1, &[KeyValue::new("mcp.scope", scope)]);

        let logger = providers.logger("briareus.hand");

        Ok(Self {
            inner: Some(Arc::new(TelemetryInner {
                providers,
                tracer,
                logger,
                calls,
                failures,
                rejections,
                duration,
                runtime_up,
            })),
        })
    }

    pub fn enabled(&self) -> bool {
        self.inner.is_some()
    }

    /// Owner-specific instruments share the same bounded OTLP providers and
    /// shutdown lifecycle as MCP tool telemetry. No second exporter is created.
    pub fn owner_instruments(
        &self,
        name: &'static str,
    ) -> Option<(opentelemetry::metrics::Meter, SdkTracer, SdkLogger)> {
        self.inner.as_ref().map(|inner| {
            (
                inner.providers.meter(name),
                inner.providers.tracer(name),
                inner.providers.logger(name),
            )
        })
    }

    /// Start the tool span before dispatch so provider HTTP exchanges become
    /// children of the actual invocation. Existing callers of record_outcome
    /// can retain their independent timing-only span.
    pub async fn instrument_tool<T>(
        &self,
        scope: &'static str,
        tool: &str,
        started: Instant,
        future: impl std::future::Future<Output = Result<T, HandError>>,
    ) -> Result<T, HandError> {
        let Some(inner) = &self.inner else {
            return future.await;
        };
        let now = SystemTime::now();
        let start = now.checked_sub(started.elapsed()).unwrap_or(now);
        let span = inner
            .tracer
            .span_builder(format!("mcp.tool.{tool}"))
            .with_start_time(start)
            .start(&inner.tracer);
        let active = ActiveToolTrace {
            scope,
            context: Context::current_with_span(span),
            tracer: inner.tracer.clone(),
            response_shape: Mutex::new(None),
        };
        ACTIVE_TOOL
            .scope(active, async {
                let result = future.await;
                self.record_outcome(scope, tool, started, result.as_ref().map(|_| ()));
                result
            })
            .await
    }

    /// Correlated, bounded audit of every Playwright MCP route and upstream stage.
    /// A fixed call identifier ties short stage spans/logs together even when
    /// an upstream approval continues in a spawned task. The values contain
    /// no URL, page content, selector, request body, provider token or secret.
    pub fn record_playwright_flow(&self, flow: PlaywrightFlowRecord<'_>) {
        let PlaywrightFlowRecord {
            call_id,
            route,
            session_id,
            page_target,
            new_tab,
            tool,
            stage,
            outcome,
            detail,
        } = flow;
        let safe_text = |text: &str, max: usize| {
            !text.is_empty()
                && text.len() <= max
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        };
        // Apply the boundary at the exporter too, not only at the Playwright
        // caller. No future dynamic URL, selector or provider payload can
        // accidentally become a high-cardinality or sensitive OTLP attribute.
        if call_id.len() != 32
            || !call_id.bytes().all(|b| b.is_ascii_hexdigit())
            || !matches!(
                route,
                "internal" | "legacy_external" | "managed" | "managed_catalog" | "catalog"
            )
            || (!session_id.is_empty()
                && (!session_id.starts_with("bs_") || !safe_text(session_id, 64)))
            || (tool != "tools/list" && !safe_text(tool, 100))
            || !safe_text(stage, 64)
            || !safe_text(outcome, 40)
            || !safe_text(detail, 100)
        {
            return;
        }
        let Some(inner) = &self.inner else { return };
        let attrs = [
            ("mcp.flow.id", call_id.to_owned()),
            ("mcp.flow.route", route.to_owned()),
            ("mcp.flow.session_id", session_id.to_owned()),
            ("mcp.flow.page_target", page_target.to_owned()),
            ("mcp.flow.new_tab", new_tab.to_owned()),
            ("mcp.tool", tool.to_owned()),
            ("mcp.flow.stage", stage.to_owned()),
            ("mcp.flow.outcome", outcome.to_owned()),
            ("mcp.flow.detail", detail.to_owned()),
        ];
        let span_attrs = attrs
            .iter()
            .map(|(key, value)| KeyValue::new(*key, value.clone()))
            .collect::<Vec<_>>();
        let mut span = inner
            .tracer
            .span_builder("mcp.playwright.flow")
            .with_kind(SpanKind::Internal)
            .with_attributes(span_attrs)
            .start(&inner.tracer);
        span.end();
        emit_diagnostic(
            &inner.logger,
            DiagnosticSeverity::Info,
            "Playwright MCP flow",
            attrs,
        );
    }

    pub fn record_outcome(
        &self,
        scope: &'static str,
        tool: &str,
        started: Instant,
        outcome: Result<(), &HandError>,
    ) {
        self.record_outcome_with_rejection_warning(scope, tool, started, outcome, true);
    }

    /// The caller must pass a bounded, validated catalog tool name.
    /// A native backend may already have reported an expected caller rejection.
    pub fn record_outcome_with_rejection_warning(
        &self,
        scope: &'static str,
        tool: &str,
        started: Instant,
        outcome: Result<(), &HandError>,
        report_rejection: bool,
    ) {
        self.record_outcome_with_diagnostics(scope, tool, started, outcome, report_rejection, true);
    }

    /// A private backend with an explicit classified result owns its diagnostic.
    /// The public proxy still owns its metrics, spans and invocation audit.
    /// Unclassified or local failures must not suppress their own diagnostic.
    pub fn record_outcome_with_diagnostics(
        &self,
        scope: &'static str,
        tool: &str,
        started: Instant,
        outcome: Result<(), &HandError>,
        report_rejection: bool,
        report_failure: bool,
    ) {
        self.record_outcome_core(
            scope,
            tool,
            started,
            outcome,
            (report_rejection, report_failure),
            None,
        );
    }

    /// Enrich the existing OTLP span and single ERROR with fixed source-defined
    /// failure stage/category labels, without a second event or untrusted data.
    /// Expected caller rejections are not emitted as warnings by this API.
    pub fn record_outcome_with_safe_details(
        &self,
        scope: &'static str,
        tool: &str,
        started: Instant,
        outcome: Result<(), &HandError>,
        failure_detail: Option<(&'static str, &'static str)>,
    ) {
        self.record_outcome_core(scope, tool, started, outcome, (false, true), failure_detail);
    }

    fn record_outcome_core(
        &self,
        scope: &'static str,
        tool: &str,
        started: Instant,
        outcome: Result<(), &HandError>,
        diagnostic_policy: (bool, bool),
        failure_detail: Option<(&'static str, &'static str)>,
    ) {
        let (report_rejection, report_failure) = diagnostic_policy;
        let Some(inner) = &self.inner else { return };
        let elapsed = started.elapsed();
        let rejected = matches!(outcome, Err(error) if error.is_caller_rejection());
        let status = if outcome.is_ok() { "success" } else { "error" };
        let outcome_name = if rejected { "caller_rejected" } else { status };
        let attrs = [
            KeyValue::new("mcp.scope", scope),
            KeyValue::new("mcp.tool", tool.to_owned()),
            KeyValue::new("mcp.status", status),
            KeyValue::new("mcp.outcome", outcome_name),
        ];
        inner.calls.add(1, &attrs);
        inner.runtime_up.record(1, &attrs[..1]);
        inner.duration.record(elapsed.as_secs_f64() * 1000., &attrs);
        if outcome.is_err() {
            if rejected {
                inner.rejections.add(1, &attrs);
            } else {
                inner.failures.add(1, &attrs);
            }
        }

        // Only fixed classifications and a bounded numeric HTTP status are
        // exported, never the provider response or caller-controlled text.
        let error_type = outcome.err().map(|error| match error.root_cause() {
            HandError::Invalid(_) => "caller_rejected".to_owned(),
            HandError::AccountUnavailable => "AccountUnavailable".to_owned(),
            HandError::Unauthorized => "Unauthorized".to_owned(),
            HandError::Forbidden => "Forbidden".to_owned(),
            HandError::UpstreamStatus(code) => code.to_string(),
            HandError::Transport => "Transport".to_owned(),
            HandError::InvalidResponse => "InvalidResponse".to_owned(),
            HandError::Configuration => "Configuration".to_owned(),
            HandError::MissingToken => "MissingToken".to_owned(),
            HandError::Runtime(_) | HandError::GitRuntime { .. } => "Runtime".to_owned(),
            HandError::Provisioning { .. } | HandError::ProviderRejected { .. } => {
                unreachable!("root cause is unwrapped")
            }
        });
        // A provider's HTTP 200 can still violate its JSON contract. Preserve
        // the existing single tool-error event, enriched with safe shape labels.
        let response_shape = if matches!(
            outcome,
            Err(error) if matches!(error.root_cause(), HandError::InvalidResponse)
        ) {
            ACTIVE_TOOL
                .try_with(|active| {
                    (active.scope == scope)
                        .then(|| active.response_shape.lock().ok().and_then(|entry| *entry))
                        .flatten()
                })
                .ok()
                .flatten()
        } else {
            None
        };
        let mut span_attrs = attrs.to_vec();
        if let Some(detail) = response_shape {
            span_attrs.extend([
                KeyValue::new("provider.response.stage", detail.stage),
                KeyValue::new("provider.response.expected_shape", detail.expected),
                KeyValue::new("provider.response.observed_shape", detail.observed),
            ]);
        }
        if let Some(kind) = &error_type {
            span_attrs.push(KeyValue::new("error.type", kind.clone()));
        }
        let failure_detail = failure_detail.filter(|_| outcome.is_err());
        if let Some((stage, category)) = failure_detail {
            span_attrs.extend([
                KeyValue::new("mcp.failure.stage", stage),
                KeyValue::new("mcp.failure.category", category),
            ]);
        }
        let now = SystemTime::now();
        let started_at = now.checked_sub(elapsed).unwrap_or(now);
        let trace_context = ACTIVE_TOOL
            .try_with(|active| {
                if active.scope != scope {
                    return None;
                }
                let span = active.context.span();
                for attr in &span_attrs {
                    span.set_attribute(attr.clone());
                }
                if outcome.is_err() && !rejected {
                    span.set_status(Status::error("Hand tool failed"));
                }
                let context = span.span_context().clone();
                span.end_with_timestamp(now);
                Some(context)
            })
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                let mut span = inner
                    .tracer
                    .span_builder(format!("mcp.tool.{tool}"))
                    .with_start_time(started_at)
                    .start(&inner.tracer);
                span.set_attributes(span_attrs);
                if outcome.is_err() && !rejected {
                    span.set_status(Status::error("Hand tool failed"));
                }
                let context = span.span_context().clone();
                span.end_with_timestamp(now);
                context
            });

        if let Some(error_type) = error_type.filter(|_| {
            if rejected {
                report_rejection
            } else {
                report_failure
            }
        }) {
            let (severity, message) = if rejected {
                (DiagnosticSeverity::Warning, "Rust Hand tool call rejected")
            } else {
                (DiagnosticSeverity::Error, "Rust Hand tool call failed")
            };
            // The SDK copies the active span context into its log record.
            // Attach only during synchronous emission; never across an await.
            let _guard = Context::new()
                .with_remote_span_context(trace_context)
                .attach();
            let diagnostic_attrs = [
                ("mcp.scope", scope.to_owned()),
                ("mcp.tool", tool.to_owned()),
                ("mcp.outcome", outcome_name.to_owned()),
                ("error.type", error_type),
            ];
            match (response_shape, failure_detail) {
                (Some(detail), Some((stage, category))) => {
                    let [scope, tool, outcome, error] = diagnostic_attrs;
                    emit_diagnostic(
                        &inner.logger,
                        severity,
                        message,
                        [
                            scope,
                            tool,
                            outcome,
                            error,
                            ("provider.response.stage", detail.stage.to_owned()),
                            (
                                "provider.response.expected_shape",
                                detail.expected.to_owned(),
                            ),
                            (
                                "provider.response.observed_shape",
                                detail.observed.to_owned(),
                            ),
                            ("mcp.failure.stage", stage.to_owned()),
                            ("mcp.failure.category", category.to_owned()),
                        ],
                    );
                }
                (Some(detail), None) => {
                    let [scope, tool, outcome, error] = diagnostic_attrs;
                    emit_diagnostic(
                        &inner.logger,
                        severity,
                        message,
                        [
                            scope,
                            tool,
                            outcome,
                            error,
                            ("provider.response.stage", detail.stage.to_owned()),
                            (
                                "provider.response.expected_shape",
                                detail.expected.to_owned(),
                            ),
                            (
                                "provider.response.observed_shape",
                                detail.observed.to_owned(),
                            ),
                        ],
                    );
                }
                (None, Some((stage, category))) => {
                    let [scope, tool, outcome, error] = diagnostic_attrs;
                    emit_diagnostic(
                        &inner.logger,
                        severity,
                        message,
                        [
                            scope,
                            tool,
                            outcome,
                            error,
                            ("mcp.failure.stage", stage.to_owned()),
                            ("mcp.failure.category", category.to_owned()),
                        ],
                    );
                }
                (None, None) => {
                    emit_diagnostic(&inner.logger, severity, message, diagnostic_attrs);
                }
            }
        }
    }

    /// Forces bounded export on shutdown. Call off the Tokio worker thread.
    pub fn shutdown(&self) {
        let Some(inner) = &self.inner else { return };
        inner.providers.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn base(endpoint: &str) -> TelemetryConfig {
        TelemetryConfig {
            endpoint: endpoint.into(),
            bearer_token: "synthetic-secret".into(),
            environment: "test".into(),
            service_name: "briareus-test".into(),
            scope: "signoz".into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(1),
        }
    }

    #[test]
    fn disabled_has_no_allocated_exporters() {
        let telemetry = Telemetry::start(base("")).unwrap();
        assert!(!telemetry.enabled());
        telemetry.record_outcome("signoz", "signoz_sources", Instant::now(), Ok(()));
    }

    #[test]
    fn signal_path_is_canonical_and_url_is_bounded() {
        assert_eq!(
            base("http://127.0.0.1:4318/v1/logs")
                .signal_url("traces")
                .unwrap(),
            "http://127.0.0.1:4318/v1/traces"
        );
        for forbidden in [
            "http://user:pass@localhost",
            "file:///tmp/foo",
            "https://example.com?token=secret",
        ] {
            assert!(base(forbidden).validate().is_err());
        }
        let mut bad_scope = base("http://localhost:4318");
        bad_scope.scope = "other
secret"
            .into();
        assert!(bad_scope.validate().is_err());
        let mut invalid = base("http://localhost:4318");
        invalid.metric_interval = Duration::from_millis(10);
        assert!(invalid.validate().is_err());
    }
}
