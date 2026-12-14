//! Gateway-owned HTTP admission metrics and sanitized spans.
use super::discovery::DiscoveryFailure;
use briareus_telemetry::{
    DiagnosticSeverity, TelemetryConfig, TelemetryProviders, emit_diagnostic,
};
use opentelemetry::{
    KeyValue,
    metrics::{Counter, Histogram},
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

fn token_failure_severity(reason: &str) -> Option<DiagnosticSeverity> {
    matches!(
        reason,
        "provider_unavailable"
            | "discovery_failed"
            | "introspection_failed"
            | "invalid_issuer"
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
    calls: Counter<u64>,
    failures: Counter<u64>,
    rejections: Counter<u64>,
    duration: Histogram<f64>,
    phase_duration: Histogram<f64>,
    mcp_tool_calls: Counter<u64>,
    mcp_tool_duration: Histogram<f64>,
}

impl GatewayTelemetry {
    pub(crate) fn start(
        config: TelemetryConfig,
    ) -> Result<Self, briareus_telemetry::TelemetryError> {
        let Some(providers) = TelemetryProviders::start(config, env!("CARGO_PKG_VERSION"), vec![])?
        else {
            return Ok(Self::default());
        };
        let tracer = providers.tracer("briareus.gateway");
        let logger = providers.logger("briareus.gateway");
        let meter = providers.meter("briareus.gateway");
        let calls = meter.u64_counter("gateway.requests").build();
        let failures = meter.u64_counter("gateway.request.errors").build();
        let rejections = meter.u64_counter("gateway.request.rejections").build();
        let duration = meter
            .f64_histogram("gateway.request.duration")
            .with_unit("ms")
            .build();
        let phase_duration = meter
            .f64_histogram("gateway.mcp.phase.duration")
            .with_unit("ms")
            .build();
        let mcp_tool_calls = meter.u64_counter("gateway.mcp.tool.calls").build();
        let mcp_tool_duration = meter
            .f64_histogram("gateway.mcp.tool.duration")
            .with_unit("ms")
            .build();
        Ok(Self(Some(Arc::new(Inner {
            providers,
            tracer,
            logger,
            calls,
            failures,
            rejections,
            duration,
            phase_duration,
            mcp_tool_calls,
            mcp_tool_duration,
        }))))
    }

    pub(crate) fn record(
        &self,
        route: Route,
        status: u16,
        started: Instant,
        failure: Option<ProxyFailure>,
        phases: Option<McpPhases>,
    ) {
        let Some(inner) = &self.0 else { return };
        let elapsed = started.elapsed();
        let outcome = if status >= 500 {
            "error"
        } else if status >= 400 {
            "rejected"
        } else {
            "success"
        };
        let attrs = [
            KeyValue::new("gateway.route", route.name()),
            KeyValue::new("http.response.status_code", i64::from(status)),
            KeyValue::new("gateway.outcome", outcome),
        ];
        inner.calls.add(1, &attrs);
        inner.duration.record(elapsed.as_secs_f64() * 1000., &attrs);
        if status >= 500 {
            inner.failures.add(1, &attrs);
        } else if status >= 400 {
            inner.rejections.add(1, &attrs);
        }
        let now = SystemTime::now();
        let mut span = inner
            .tracer
            .span_builder(format!("gateway.{}", route.name()))
            .with_kind(SpanKind::Server)
            .with_start_time(now.checked_sub(elapsed).unwrap_or(now))
            .start(&inner.tracer);
        span.set_attributes(attrs.to_vec());
        if let Some(phases) = phases {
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
                    let ms = duration.as_secs_f64() * 1000.;
                    span.set_attribute(KeyValue::new(attribute, ms));
                    inner.phase_duration.record(
                        ms,
                        &[
                            KeyValue::new("gateway.mcp.phase", phase),
                            KeyValue::new("gateway.outcome", outcome),
                        ],
                    );
                }
            }
        }

        let failure = failure.map_or("unclassified", ProxyFailure::name);
        if status >= 500 {
            span.set_attribute(KeyValue::new("gateway.failure", failure));
            span.set_status(Status::error("Gateway request failed"));
        }
        span.end_with_timestamp(now);
        // No raw paths, query strings, cookies, credentials, subject or provider text.
        if status >= 500 {
            emit_diagnostic(
                &inner.logger,
                DiagnosticSeverity::Error,
                "Gateway request failed",
                [
                    ("gateway.route", route.name()),
                    ("gateway.outcome", outcome),
                    ("gateway.failure", failure),
                ],
            );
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
        let outcome = if matches!(severity, DiagnosticSeverity::Error) {
            "error"
        } else {
            "rejected"
        };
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

    // Passive semantic completion observation; this is not yet a durable audit record.
    pub(crate) fn record_mcp_tool_result(
        &self,
        service: &str,
        status: u16,
        started: Instant,
        tool: &str,
        outcome: &str,
    ) {
        let Some(inner) = &self.0 else { return };
        let attrs = [
            KeyValue::new("gateway.mcp.service", service.to_owned()),
            KeyValue::new("gateway.mcp.tool.outcome", outcome.to_owned()),
            KeyValue::new("http.response.status_code", i64::from(status)),
        ];
        inner.mcp_tool_calls.add(1, &attrs);
        let duration = started.elapsed();
        inner
            .mcp_tool_duration
            .record(duration.as_secs_f64() * 1000., &attrs);
        let now = SystemTime::now();
        let mut span = inner
            .tracer
            .span_builder("gateway.mcp.tool")
            .with_kind(SpanKind::Internal)
            .with_start_time(now.checked_sub(duration).unwrap_or(now))
            .start(&inner.tracer);
        span.set_attributes(attrs.to_vec());
        span.set_attribute(KeyValue::new("mcp.tool.name", tool.to_owned()));
        if matches!(outcome, "rpc_error" | "tool_error") {
            span.set_status(Status::error("MCP tool reported failure"));
        }
        span.end_with_timestamp(now);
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

        for reason in [
            "provider_unavailable",
            "discovery_failed",
            "introspection_failed",
            "invalid_issuer",
            "invalid_machine_credential",
        ] {
            assert!(matches!(
                token_failure_severity(reason),
                Some(DiagnosticSeverity::Error)
            ));
        }
        for reason in [
            "invalid_token",
            "invalid_claims",
            "invalid_signature",
            "expired",
        ] {
            assert!(token_failure_severity(reason).is_none());
        }
    }
}
