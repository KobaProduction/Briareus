//! Gateway-owned HTTP admission metrics and sanitized spans.
use super::discovery::DiscoveryFailure;
use briareus_telemetry::{
    DiagnosticSeverity, TelemetryConfig, TelemetryProviders, emit_diagnostic,
};
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram, Meter},
    trace::{Span, SpanKind, Status, Tracer as _},
};
use opentelemetry_sdk::{logs::SdkLogger, trace::SdkTracer};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy)]
pub(crate) enum Route {
    Identity,
    BrowserIdentity,
    ControlPanelApi,
    ControlPanelUi,
    WebSocket,
    Mcp,
    Metadata,
    Other,
}

impl Route {
    fn name(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::BrowserIdentity => "browser_identity",
            Self::ControlPanelApi => "control_panel_api",
            Self::ControlPanelUi => "control_panel_ui",
            Self::WebSocket => "websocket",
            Self::Mcp => "mcp",
            Self::Metadata => "resource_metadata",
            Self::Other => "other",
        }
    }
}

/// Bounded diagnostic source for an HTTP proxy failure. Never contains
/// upstream URLs, response content or provider error strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ProxyFailure {
    Connect,
    Timeout,
    Transport,
    ResponseBuild,
    UpstreamHttp,
    Discovery(DiscoveryFailure),
    McpExchangeCapacity,
    McpSurfaceCapacity,
    McpSessionUnavailable,
    McpSessionConflict,
    McpBoundaryInvalidated,
    McpAuditUnavailable,
}

impl ProxyFailure {
    fn name(self) -> &'static str {
        match self {
            Self::Connect => "proxy_connect",
            Self::Timeout => "proxy_timeout",
            Self::Transport => "proxy_transport",
            Self::ResponseBuild => "proxy_response_build",
            Self::UpstreamHttp => "upstream_http",
            Self::Discovery(failure) => failure.name(),
            Self::McpExchangeCapacity => "mcp_exchange_capacity",
            Self::McpSurfaceCapacity => "mcp_surface_capacity",
            Self::McpSessionUnavailable => "mcp_session_unavailable",
            Self::McpSessionConflict => "mcp_session_conflict",
            Self::McpBoundaryInvalidated => "mcp_boundary_invalidated",
            Self::McpAuditUnavailable => "mcp_audit_unavailable",
        }
    }
}

/// Request-local phase measurements. Relay includes the Hand's response
/// preparation; it is not pure proxy overhead or tool completion latency.
#[derive(Clone, Copy, Default)]
pub(crate) struct McpPhases {
    pub(crate) discovery: Option<Duration>,
    pub(crate) authorization: Option<Duration>,
    pub(crate) relay: Option<Duration>,
}

fn oidc_failure_severity(code: &str) -> DiagnosticSeverity {
    if matches!(code, "providerUnavailable" | "verificationFailed") {
        DiagnosticSeverity::Error
    } else {
        DiagnosticSeverity::Warning
    }
}

fn oidc_outcome(severity: DiagnosticSeverity) -> &'static str {
    if matches!(severity, DiagnosticSeverity::Error) {
        "error"
    } else {
        "rejected"
    }
}

fn token_failure_severity(reason: &str) -> Option<DiagnosticSeverity> {
    matches!(
        reason,
        "provider_unavailable"
            | "discovery_failed"
            | "introspection_failed"
            | "invalid_machine_credential"
    )
    .then_some(DiagnosticSeverity::Error)
}

#[derive(Clone, Default)]
pub(crate) struct GatewayTelemetry(Option<Arc<Inner>>);

struct Inner {
    providers: TelemetryProviders,
    tracer: SdkTracer,
    logger: SdkLogger,
    request: RequestInstruments,
    tool: ToolInstruments,
}

struct RequestInstruments {
    calls: Counter<u64>,
    failures: Counter<u64>,
    rejections: Counter<u64>,
    duration: Histogram<f64>,
    phase_duration: Histogram<f64>,
}

struct ToolInstruments {
    calls: Counter<u64>,
    duration: Histogram<f64>,
}

#[derive(Clone, Copy)]
pub(crate) struct RequestTelemetry {
    pub route: Route,
    pub status: u16,
    pub started: Instant,
    pub failure: Option<ProxyFailure>,
    pub phases: Option<McpPhases>,
}

#[derive(Clone, Copy)]
pub(crate) struct McpToolTelemetry<'a> {
    pub service: &'a str,
    pub status: u16,
    pub started: Instant,
    pub tool: &'a str,
    pub outcome: &'a str,
}

impl RequestInstruments {
    fn new(meter: &Meter) -> Self {
        Self {
            calls: meter.u64_counter("gateway.requests").build(),
            failures: meter.u64_counter("gateway.request.errors").build(),
            rejections: meter.u64_counter("gateway.request.rejections").build(),
            duration: meter
                .f64_histogram("gateway.request.duration")
                .with_unit("ms")
                .build(),
            phase_duration: meter
                .f64_histogram("gateway.mcp.phase.duration")
                .with_unit("ms")
                .build(),
        }
    }
}

impl ToolInstruments {
    fn new(meter: &Meter) -> Self {
        Self {
            calls: meter.u64_counter("gateway.mcp.tool.calls").build(),
            duration: meter
                .f64_histogram("gateway.mcp.tool.duration")
                .with_unit("ms")
                .build(),
        }
    }
}

impl Inner {
    fn new(providers: TelemetryProviders) -> Self {
        let tracer = providers.tracer("briareus.gateway");
        let logger = providers.logger("briareus.gateway");
        let meter = providers.meter("briareus.gateway");
        Self {
            providers,
            tracer,
            logger,
            request: RequestInstruments::new(&meter),
            tool: ToolInstruments::new(&meter),
        }
    }
}

impl RequestTelemetry {
    fn outcome(self) -> &'static str {
        if self.status >= 500 {
            "error"
        } else if self.status >= 400 {
            "rejected"
        } else {
            "success"
        }
    }
}

fn request_attributes(request: RequestTelemetry) -> [KeyValue; 3] {
    [
        KeyValue::new("gateway.route", request.route.name()),
        KeyValue::new("http.response.status_code", i64::from(request.status)),
        KeyValue::new("gateway.outcome", request.outcome()),
    ]
}

fn tool_attributes(result: McpToolTelemetry<'_>) -> [KeyValue; 3] {
    [
        KeyValue::new("gateway.mcp.service", result.service.to_owned()),
        KeyValue::new("gateway.mcp.tool.outcome", result.outcome.to_owned()),
        KeyValue::new("http.response.status_code", i64::from(result.status)),
    ]
}

impl Inner {
    fn record_request_metrics(
        &self,
        request: RequestTelemetry,
        elapsed: Duration,
        attrs: &[KeyValue],
    ) {
        self.request.calls.add(1, attrs);
        self.request
            .duration
            .record(elapsed.as_secs_f64() * 1000., attrs);
        if request.status >= 500 {
            self.request.failures.add(1, attrs);
        } else if request.status >= 400 {
            self.request.rejections.add(1, attrs);
        }
    }

    fn record_phase(
        &self,
        span: &mut impl Span,
        phase: (&'static str, &'static str),
        duration: Duration,
        outcome: &'static str,
    ) {
        let ms = duration.as_secs_f64() * 1000.;
        span.set_attribute(KeyValue::new(phase.1, ms));
        self.request.phase_duration.record(
            ms,
            &[
                KeyValue::new("gateway.mcp.phase", phase.0),
                KeyValue::new("gateway.outcome", outcome),
            ],
        );
    }

    fn record_phases(&self, span: &mut impl Span, phases: McpPhases, outcome: &'static str) {
        for (phase, attribute, duration) in [
            ("discovery", "gateway.mcp.discovery_ms", phases.discovery),
            (
                "authorization",
                "gateway.mcp.authorization_ms",
                phases.authorization,
            ),
            ("relay", "gateway.mcp.relay_ms", phases.relay),
        ] {
            if let Some(duration) = duration {
                self.record_phase(span, (phase, attribute), duration, outcome);
            }
        }
    }

    fn request_span(&self, request: RequestTelemetry, elapsed: Duration, attrs: &[KeyValue]) {
        let now = SystemTime::now();
        let mut span = self
            .tracer
            .span_builder(format!("gateway.{}", request.route.name()))
            .with_kind(SpanKind::Server)
            .with_start_time(now.checked_sub(elapsed).unwrap_or(now))
            .start(&self.tracer);
        span.set_attributes(attrs.to_vec());
        if let Some(phases) = request.phases {
            self.record_phases(&mut span, phases, request.outcome());
        }
        if request.status >= 500 {
            span.set_attribute(KeyValue::new("gateway.failure", request.failure_name()));
            span.set_status(Status::error("Gateway request failed"));
        }
        span.end_with_timestamp(now);
    }

    fn log_request_failure(&self, request: RequestTelemetry) {
        if request.status < 500 {
            return;
        }
        emit_diagnostic(
            &self.logger,
            DiagnosticSeverity::Error,
            "Gateway request failed",
            [
                ("gateway.route", request.route.name()),
                ("gateway.outcome", request.outcome()),
                ("gateway.failure", request.failure_name()),
            ],
        );
    }

    fn record_request(&self, request: RequestTelemetry) {
        let elapsed = request.started.elapsed();
        let attrs = request_attributes(request);
        self.record_request_metrics(request, elapsed, &attrs);
        self.request_span(request, elapsed, &attrs);
        self.log_request_failure(request);
    }

    fn record_tool(&self, result: McpToolTelemetry<'_>) {
        let attrs = tool_attributes(result);
        self.tool.calls.add(1, &attrs);
        let duration = result.started.elapsed();
        self.tool
            .duration
            .record(duration.as_secs_f64() * 1000., &attrs);
        self.trace_tool(result, duration, &attrs);
    }

    fn trace_tool(&self, result: McpToolTelemetry<'_>, duration: Duration, attrs: &[KeyValue]) {
        let now = SystemTime::now();
        let mut span = self
            .tracer
            .span_builder("gateway.mcp.tool")
            .with_kind(SpanKind::Internal)
            .with_start_time(now.checked_sub(duration).unwrap_or(now))
            .start(&self.tracer);
        span.set_attributes(attrs.to_vec());
        span.set_attribute(KeyValue::new("mcp.tool.name", result.tool.to_owned()));
        if matches!(result.outcome, "rpc_error" | "tool_error") {
            span.set_status(Status::error("MCP tool reported failure"));
        }
        span.end_with_timestamp(now);
    }
}

impl RequestTelemetry {
    fn failure_name(self) -> &'static str {
        self.failure.map_or("unclassified", ProxyFailure::name)
    }
}

impl GatewayTelemetry {
    pub(crate) fn start(
        config: TelemetryConfig,
    ) -> Result<Self, briareus_telemetry::TelemetryError> {
        let Some(providers) = TelemetryProviders::start(config, env!("CARGO_PKG_VERSION"), vec![])?
        else {
            return Ok(Self::default());
        };
        Ok(Self(Some(Arc::new(Inner::new(providers)))))
    }

    pub(crate) fn record(&self, request: RequestTelemetry) {
        if let Some(inner) = &self.0 {
            inner.record_request(request);
        }
    }

    pub(crate) fn record_startup_failure(&self, component: &'static str, failure: &'static str) {
        let Some(inner) = &self.0 else { return };
        emit_diagnostic(
            &inner.logger,
            DiagnosticSeverity::Error,
            "Gateway startup failed",
            [
                ("gateway.component", component),
                ("gateway.failure", failure),
                ("gateway.outcome", "error"),
            ],
        );
    }

    pub(crate) fn record_oidc_failure(&self, code: &'static str, reason: &'static str) {
        let Some(inner) = &self.0 else { return };
        let severity = oidc_failure_severity(code);
        let outcome = oidc_outcome(severity);
        emit_diagnostic(
            &inner.logger,
            severity,
            "Gateway OIDC flow failed",
            [
                ("gateway.component", "oidc_client"),
                ("gateway.failure", "callback"),
                ("gateway.outcome", outcome),
                ("gateway.identity.code", code),
                ("gateway.reason", reason),
            ],
        );
    }

    pub(crate) fn record_token_verification_failure(&self, reason: &'static str) {
        let Some(severity) = token_failure_severity(reason) else {
            return;
        };
        let Some(inner) = &self.0 else { return };
        emit_diagnostic(
            &inner.logger,
            severity,
            "Gateway OIDC token verification failed",
            [
                ("gateway.component", "oidc_verifier"),
                ("gateway.failure", reason),
                ("gateway.outcome", "error"),
            ],
        );
    }

    // Passive semantic completion observation, not a durable audit record.
    pub(crate) fn record_mcp_tool_result(&self, result: McpToolTelemetry<'_>) {
        if let Some(inner) = &self.0 {
            inner.record_tool(result);
        }
    }

    pub(crate) fn shutdown(&self) {
        if let Some(inner) = &self.0 {
            inner.providers.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oidc_caller_rejections_are_warnings_and_provider_failures_are_errors() {
        for code in [
            "accessDenied",
            "loginRequired",
            "interactionRequired",
            "callback",
        ] {
            assert!(matches!(
                oidc_failure_severity(code),
                DiagnosticSeverity::Warning
            ));
        }
        for code in ["providerUnavailable", "verificationFailed"] {
            assert!(matches!(
                oidc_failure_severity(code),
                DiagnosticSeverity::Error
            ));
        }
    }

    #[test]
    fn token_provider_outages_are_diagnostics() {
        for reason in [
            "provider_unavailable",
            "discovery_failed",
            "introspection_failed",
            "invalid_machine_credential",
        ] {
            assert!(matches!(
                token_failure_severity(reason),
                Some(DiagnosticSeverity::Error)
            ));
        }
    }

    #[test]
    fn token_rejections_do_not_log_provider_failures() {
        for reason in [
            "invalid_token",
            "invalid_claims",
            "invalid_signature",
            "invalid_issuer",
            "expired",
        ] {
            assert!(token_failure_severity(reason).is_none());
        }
    }
}
