//! Hand-specific telemetry instruments on the shared bounded OTLP runtime.
use crate::HandError;
pub use briareus_telemetry::TelemetryConfig;
use briareus_telemetry::{DiagnosticSeverity, TelemetryProviders, emit_diagnostic};
use opentelemetry::{
    Context, KeyValue,
    metrics::{Counter, Gauge, Histogram, Meter},
    trace::{Span, SpanKind, TraceContextExt, Tracer as _},
};
use opentelemetry_sdk::{logs::SdkLogger, trace::SdkTracer};
use std::{
    sync::{Arc, Mutex},
    time::{Instant, SystemTime},
};

mod outcome;
pub use outcome::{DiagnosticPolicy, ToolOutcome};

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
        .try_with(|active| (active.scope == scope).then(|| active.provider_span(method)))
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
    meters: ToolMeters,
}

struct ToolMeters {
    calls: Counter<u64>,
    failures: Counter<u64>,
    rejections: Counter<u64>,
    duration: Histogram<f64>,
    runtime_up: Gauge<u64>,
}

impl ToolMeters {
    fn start(meter: &Meter, scope: &str) -> Self {
        let instruments = Self::instruments(meter);
        meter
            .u64_counter("mcp.runtime.started")
            .build()
            .add(1, &[KeyValue::new("mcp.scope", scope.to_owned())]);
        instruments
            .runtime_up
            .record(1, &[KeyValue::new("mcp.scope", scope.to_owned())]);
        instruments
    }

    fn instruments(meter: &Meter) -> Self {
        Self {
            calls: meter.u64_counter("mcp.tool.calls").build(),
            failures: meter.u64_counter("mcp.tool.errors").build(),
            rejections: meter.u64_counter("mcp.tool.rejections").build(),
            duration: meter
                .f64_histogram("mcp.tool.duration")
                .with_unit("ms")
                .build(),
            runtime_up: meter.u64_gauge("mcp.runtime.up").build(),
        }
    }
}

impl TelemetryInner {
    fn start(providers: TelemetryProviders, scope: &str) -> Self {
        let tracer = providers.tracer("briareus.hand");
        let meters = ToolMeters::start(&providers.meter("briareus.hand"), scope);
        let logger = providers.logger("briareus.hand");
        Self {
            providers,
            tracer,
            logger,
            meters,
        }
    }

    fn record_playwright_flow_span(&self, attrs: &[(&'static str, String); 9]) {
        let mut span = self
            .tracer
            .span_builder("mcp.playwright.flow")
            .with_kind(SpanKind::Internal)
            .with_attributes(
                attrs
                    .iter()
                    .map(|(key, value)| KeyValue::new(*key, value.clone()))
                    .collect::<Vec<_>>(),
            )
            .start(&self.tracer);
        span.end();
    }

    fn observe_playwright_flow(&self, flow: &PlaywrightFlowRecord<'_>) {
        let attrs = flow.attributes();
        self.record_playwright_flow_span(&attrs);
        emit_diagnostic(
            &self.logger,
            DiagnosticSeverity::Info,
            "Playwright MCP flow",
            attrs,
        );
    }
}

impl ActiveToolTrace {
    fn start(inner: &TelemetryInner, scope: &'static str, tool: &str, started: Instant) -> Self {
        let now = SystemTime::now();
        let start = now.checked_sub(started.elapsed()).unwrap_or(now);
        let span = inner
            .tracer
            .span_builder(format!("mcp.tool.{tool}"))
            .with_start_time(start)
            .start(&inner.tracer);
        Self {
            scope,
            context: Context::current_with_span(span),
            tracer: inner.tracer.clone(),
            response_shape: Mutex::new(None),
        }
    }

    fn provider_span(&self, method: &str) -> opentelemetry_sdk::trace::Span {
        self.tracer
            .span_builder(format!("provider.{}.http", self.scope))
            .with_kind(SpanKind::Client)
            .with_attributes(vec![
                KeyValue::new("provider", self.scope),
                KeyValue::new("http.request.method", method.to_owned()),
            ])
            .start_with_context(&self.tracer, &self.context)
    }
}

fn safe_flow_text(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

impl PlaywrightFlowRecord<'_> {
    fn valid_identity(&self) -> bool {
        self.call_id.len() == 32
            && self.call_id.bytes().all(|b| b.is_ascii_hexdigit())
            && matches!(
                self.route,
                "internal" | "legacy_external" | "managed" | "managed_catalog" | "catalog"
            )
            && (self.session_id.is_empty()
                || (self.session_id.starts_with("bs_") && safe_flow_text(self.session_id, 64)))
    }

    fn valid(&self) -> bool {
        self.valid_identity()
            && (self.tool == "tools/list" || safe_flow_text(self.tool, 100))
            && safe_flow_text(self.stage, 64)
            && safe_flow_text(self.outcome, 40)
            && safe_flow_text(self.detail, 100)
    }

    fn attributes(&self) -> [(&'static str, String); 9] {
        [
            ("mcp.flow.id", self.call_id.to_owned()),
            ("mcp.flow.route", self.route.to_owned()),
            ("mcp.flow.session_id", self.session_id.to_owned()),
            ("mcp.flow.page_target", self.page_target.to_owned()),
            ("mcp.flow.new_tab", self.new_tab.to_owned()),
            ("mcp.tool", self.tool.to_owned()),
            ("mcp.flow.stage", self.stage.to_owned()),
            ("mcp.flow.outcome", self.outcome.to_owned()),
            ("mcp.flow.detail", self.detail.to_owned()),
        ]
    }
}

impl Telemetry {
    pub fn start(config: TelemetryConfig) -> Result<Self, HandError> {
        let scope = config.scope.clone();
        let providers = TelemetryProviders::start(
            config,
            env!("CARGO_PKG_VERSION"),
            vec![KeyValue::new("mcp.scope", scope.clone())],
        )
        .map_err(|_| HandError::Configuration)?;
        Ok(Self {
            inner: providers.map(|provider| Arc::new(TelemetryInner::start(provider, &scope))),
        })
    }

    pub fn enabled(&self) -> bool {
        self.inner.is_some()
    }

    /// A bounded internal failure, independent of user-requested MCP outcomes.
    /// Callers choose only fixed component and failure codes, never error text.
    pub fn record_background_failure(&self, component: &'static str, reason: &'static str) {
        if let Some(inner) = &self.inner {
            emit_diagnostic(
                &inner.logger,
                DiagnosticSeverity::Error,
                "Hand background operation failed",
                [
                    ("service.component", component),
                    ("service.failure", reason),
                ],
            );
        }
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
        let active = ActiveToolTrace::start(inner, scope, tool, started);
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
        // Defense in depth: no future dynamic selector or payload may enter OTLP.
        if !flow.valid() {
            return;
        }
        if let Some(inner) = &self.inner {
            inner.observe_playwright_flow(&flow);
        }
    }

    pub fn record_outcome(
        &self,
        scope: &'static str,
        tool: &str,
        started: Instant,
        outcome: Result<(), &HandError>,
    ) {
        self.record_outcome_core(
            ToolOutcome::new(scope, tool, started, outcome),
            DiagnosticPolicy::All,
            None,
        );
    }

    /// Retains the V1 Hand telemetry contract while native callers upgrade.
    /// The two flags independently control expected denials and other failures.
    pub fn record_outcome_with_diagnostics(
        &self,
        scope: &'static str,
        tool: &str,
        started: Instant,
        outcome: Result<(), &HandError>,
        report_rejection: bool,
        report_failure: bool,
    ) {
        let policy = DiagnosticPolicy::from_legacy_flags((report_rejection, report_failure));
        self.record_outcome_with_policy(ToolOutcome::new(scope, tool, started, outcome), policy);
    }

    /// Retained for older native callers that override rejection diagnostics.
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

    /// Typed replacement for the positional diagnostic flags.
    pub fn record_outcome_with_policy(
        &self,
        call: ToolOutcome<'_>,
        diagnostic_policy: DiagnosticPolicy,
    ) {
        self.record_outcome_core(call, diagnostic_policy, None);
    }

    /// Retains the V1 safe diagnostic detail interface.
    pub fn record_outcome_with_safe_details(
        &self,
        scope: &'static str,
        tool: &str,
        started: Instant,
        outcome: Result<(), &HandError>,
        failure_detail: Option<(&'static str, &'static str)>,
    ) {
        self.record_outcome_with_safe_details_typed(
            ToolOutcome::new(scope, tool, started, outcome),
            failure_detail,
        );
    }

    /// Typed replacement for source-defined diagnostic details.
    pub fn record_outcome_with_safe_details_typed(
        &self,
        call: ToolOutcome<'_>,
        failure_detail: Option<(&'static str, &'static str)>,
    ) {
        self.record_outcome_core(call, DiagnosticPolicy::FailuresOnly, failure_detail);
    }

    fn record_outcome_core(
        &self,
        call: ToolOutcome<'_>,
        policy: DiagnosticPolicy,
        failure_detail: Option<(&'static str, &'static str)>,
    ) {
        if let Some(inner) = &self.inner {
            inner.record_outcome(call, policy, failure_detail);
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
    }

    #[test]
    fn configuration_rejects_invalid_scope_and_metric_interval() {
        let mut bad_scope = base("http://localhost:4318");
        bad_scope.scope = "other\nsecret".into();
        assert!(bad_scope.validate().is_err());
        let mut invalid = base("http://localhost:4318");
        invalid.metric_interval = Duration::from_millis(10);
        assert!(invalid.validate().is_err());
    }

    fn valid_flow(detail: &str) -> PlaywrightFlowRecord<'_> {
        PlaywrightFlowRecord {
            call_id: "0123456789abcdef0123456789abcdef",
            route: "internal",
            session_id: "bs_valid",
            page_target: "omitted",
            new_tab: "unspecified",
            tool: "browser_pages",
            stage: "request.completed",
            outcome: "success",
            detail,
        }
    }

    #[test]
    fn playwright_flow_rejects_untrusted_details_and_routes() {
        let mut flow = valid_flow("completed");
        assert!(flow.valid());
        flow.detail = "https://private.example/token=secret";
        assert!(!flow.valid());
        flow.detail = "completed";
        flow.route = "unexpected";
        assert!(!flow.valid());
        flow.route = "catalog";
        flow.call_id = "not-a-call-id";
        assert!(!flow.valid());
    }

    #[test]
    fn playwright_flow_rejects_untrusted_session_and_tool_names() {
        let mut flow = valid_flow("completed");
        flow.session_id = "bs_unsafe/name";
        assert!(!flow.valid());
        flow.session_id = "";
        flow.tool = "tools/list";
        assert!(flow.valid());
        flow.tool = "browser/../secret";
        assert!(!flow.valid());
    }
}
