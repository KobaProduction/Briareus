//! Gateway-owned HTTP admission metrics and sanitized spans.
use briareus_telemetry::{TelemetryConfig, TelemetryProviders};
use opentelemetry::{
    KeyValue,
    logs::{LogRecord, Logger},
    metrics::{Counter, Histogram},
    trace::{Span, SpanKind, Status, Tracer as _},
};
use opentelemetry_sdk::{logs::SdkLogger, trace::SdkTracer};
use std::{
    sync::Arc,
    time::{Instant, SystemTime},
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
        Ok(Self(Some(Arc::new(Inner {
            providers,
            tracer,
            logger,
            calls,
            failures,
            rejections,
            duration,
        }))))
    }

    pub(crate) fn record(&self, route: Route, status: u16, started: Instant) {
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
        if status >= 500 {
            span.set_status(Status::error("Gateway request failed"));
        }
        span.end_with_timestamp(now);
        // No raw paths, query strings, cookies, credentials, subject or provider text.
        if status >= 500 {
            let mut record = inner.logger.create_log_record();
            record.set_body("Gateway request failed".into());
            record.set_severity_number(opentelemetry::logs::Severity::Error);
            record.add_attributes([
                ("gateway.route", route.name()),
                ("gateway.outcome", outcome),
            ]);
            inner.logger.emit(record);
        }
    }

    pub(crate) fn shutdown(&self) {
        if let Some(inner) = &self.0 {
            inner.providers.shutdown();
        }
    }
}
