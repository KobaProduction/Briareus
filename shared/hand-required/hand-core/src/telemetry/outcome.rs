//! Classification, metrics and single-shot diagnostics for a Hand tool outcome.
//! Caller-facing failures never supply arbitrary labels to OTLP.
use super::{ACTIVE_TOOL, ResponseShapeMismatch, TelemetryInner};
use crate::HandError;
use briareus_telemetry::{DiagnosticSeverity, emit_diagnostic_iter};
use opentelemetry::{
    Context, KeyValue,
    trace::{Span, SpanContext, Status, TraceContextExt, Tracer as _},
};
use std::time::{Duration, Instant, SystemTime};

/// The report contains a catalog-validated tool label, not untrusted arguments.
#[derive(Clone, Copy)]
pub struct ToolOutcome<'a> {
    pub scope: &'static str,
    pub tool: &'a str,
    pub started: Instant,
    pub outcome: Result<(), &'a HandError>,
}

impl<'a> ToolOutcome<'a> {
    pub fn new(
        scope: &'static str,
        tool: &'a str,
        started: Instant,
        outcome: Result<(), &'a HandError>,
    ) -> Self {
        Self {
            scope,
            tool,
            started,
            outcome,
        }
    }
}

/// A backend-owned diagnostic is not repeated by its native MCP facade.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiagnosticPolicy {
    All,
    FailuresOnly,
    RejectionsOnly,
    AlreadyReported,
}

impl DiagnosticPolicy {
    pub fn from_backend_reported(reported: bool) -> Self {
        if reported {
            Self::AlreadyReported
        } else {
            Self::All
        }
    }

    #[cfg(test)]
    pub(super) fn from_legacy_flags(flags: (bool, bool)) -> Self {
        match flags {
            (true, true) => Self::All,
            (false, true) => Self::FailuresOnly,
            (true, false) => Self::RejectionsOnly,
            (false, false) => Self::AlreadyReported,
        }
    }

    fn permits(self, rejected: bool) -> bool {
        match self {
            Self::All => true,
            Self::FailuresOnly => !rejected,
            Self::RejectionsOnly => rejected,
            Self::AlreadyReported => false,
        }
    }
}

struct OutcomeObservation<'a> {
    call: ToolOutcome<'a>,
    policy: DiagnosticPolicy,
    elapsed: Duration,
    rejected: bool,
    error_type: Option<String>,
    response_shape: Option<ResponseShapeMismatch>,
    failure_detail: Option<(&'static str, &'static str)>,
}

impl<'a> OutcomeObservation<'a> {
    fn new(
        call: ToolOutcome<'a>,
        policy: DiagnosticPolicy,
        failure_detail: Option<(&'static str, &'static str)>,
    ) -> Self {
        let root_error = call.outcome.err().map(HandError::root_cause);
        let response_shape = matches!(root_error, Some(HandError::InvalidResponse))
            .then(|| active_response_shape(call.scope))
            .flatten();
        Self {
            call,
            policy,
            elapsed: call.started.elapsed(),
            rejected: call.outcome.is_err_and(HandError::is_caller_rejection),
            error_type: root_error.map(safe_error_type),
            response_shape,
            failure_detail: failure_detail.filter(|_| call.outcome.is_err()),
        }
    }

    fn status(&self) -> &'static str {
        if self.call.outcome.is_ok() {
            "success"
        } else {
            "error"
        }
    }

    fn outcome_name(&self) -> &'static str {
        if self.rejected {
            "caller_rejected"
        } else {
            self.status()
        }
    }

    fn failed(&self) -> bool {
        self.call.outcome.is_err() && !self.rejected
    }

    fn metric_attributes(&self) -> [KeyValue; 4] {
        [
            KeyValue::new("mcp.scope", self.call.scope),
            KeyValue::new("mcp.tool", self.call.tool.to_owned()),
            KeyValue::new("mcp.status", self.status()),
            KeyValue::new("mcp.outcome", self.outcome_name()),
        ]
    }

    fn span_attributes(&self) -> Vec<KeyValue> {
        let mut attrs = self.metric_attributes().to_vec();
        if let Some(shape) = self.response_shape {
            attrs.extend(shape.fields().map(|(key, value)| KeyValue::new(key, value)));
        }
        if let Some(kind) = &self.error_type {
            attrs.push(KeyValue::new("error.type", kind.clone()));
        }
        if let Some((stage, category)) = self.failure_detail {
            attrs.extend([
                KeyValue::new("mcp.failure.stage", stage),
                KeyValue::new("mcp.failure.category", category),
            ]);
        }
        attrs
    }

    fn diagnostic(&self) -> Option<(DiagnosticSeverity, &'static str, &str)> {
        let error_type = self.error_type.as_deref()?;
        if !self.policy.permits(self.rejected) {
            return None;
        }
        let (severity, message) = if self.rejected {
            (DiagnosticSeverity::Warning, "Rust Hand tool call rejected")
        } else {
            (DiagnosticSeverity::Error, "Rust Hand tool call failed")
        };
        Some((severity, message, error_type))
    }

    fn diagnostic_attributes(&self, error_type: &str) -> Vec<(&'static str, String)> {
        let mut attrs = vec![
            ("mcp.scope", self.call.scope.to_owned()),
            ("mcp.tool", self.call.tool.to_owned()),
            ("mcp.outcome", self.outcome_name().to_owned()),
            ("error.type", error_type.to_owned()),
        ];
        if let Some(shape) = self.response_shape {
            attrs.extend(shape.fields().map(|(key, value)| (key, value.to_owned())));
        }
        if let Some((stage, category)) = self.failure_detail {
            attrs.extend([
                ("mcp.failure.stage", stage.to_owned()),
                ("mcp.failure.category", category.to_owned()),
            ]);
        }
        attrs
    }
}

impl ResponseShapeMismatch {
    fn fields(self) -> [(&'static str, &'static str); 3] {
        [
            ("provider.response.stage", self.stage),
            ("provider.response.expected_shape", self.expected),
            ("provider.response.observed_shape", self.observed),
        ]
    }
}

fn active_response_shape(scope: &'static str) -> Option<ResponseShapeMismatch> {
    ACTIVE_TOOL
        .try_with(|active| {
            if active.scope != scope {
                return None;
            }
            active.response_shape.lock().ok().and_then(|entry| *entry)
        })
        .ok()
        .flatten()
}

fn safe_error_type(error: &HandError) -> String {
    match error.root_cause() {
        HandError::Invalid(_) => "caller_rejected".into(),
        HandError::AccountUnavailable => "AccountUnavailable".into(),
        HandError::Unauthorized => "Unauthorized".into(),
        HandError::Forbidden => "Forbidden".into(),
        HandError::UpstreamStatus(code) => code.to_string(),
        HandError::Transport => "Transport".into(),
        HandError::InvalidResponse => "InvalidResponse".into(),
        HandError::Configuration => "Configuration".into(),
        HandError::MissingToken => "MissingToken".into(),
        HandError::Runtime(_) | HandError::GitRuntime { .. } => "Runtime".into(),
        HandError::Provisioning { .. } | HandError::ProviderRejected { .. } => {
            unreachable!("root cause is unwrapped")
        }
    }
}

fn end_active_span(
    active: &super::ActiveToolTrace,
    observation: &OutcomeObservation<'_>,
    attributes: &[KeyValue],
    now: SystemTime,
) -> SpanContext {
    let span = active.context.span();
    for attribute in attributes {
        span.set_attribute(attribute.clone());
    }
    if observation.failed() {
        span.set_status(Status::error("Hand tool failed"));
    }
    let context = span.span_context().clone();
    span.end_with_timestamp(now);
    context
}

fn complete_active_span(
    observation: &OutcomeObservation<'_>,
    attributes: &[KeyValue],
    now: SystemTime,
) -> Option<SpanContext> {
    ACTIVE_TOOL
        .try_with(|active| {
            (active.scope == observation.call.scope)
                .then(|| end_active_span(active, observation, attributes, now))
        })
        .ok()
        .flatten()
}

impl TelemetryInner {
    pub(super) fn record_outcome(
        &self,
        call: ToolOutcome<'_>,
        policy: DiagnosticPolicy,
        failure_detail: Option<(&'static str, &'static str)>,
    ) {
        let observation = OutcomeObservation::new(call, policy, failure_detail);
        self.record_metrics(&observation);
        let trace_context = self.record_trace(&observation);
        self.record_diagnostic(&observation, trace_context);
    }

    fn record_metrics(&self, observation: &OutcomeObservation<'_>) {
        let attributes = observation.metric_attributes();
        self.meters.calls.add(1, &attributes);
        self.meters.runtime_up.record(1, &attributes[..1]);
        self.meters
            .duration
            .record(observation.elapsed.as_secs_f64() * 1000., &attributes);
        if observation.call.outcome.is_err() {
            if observation.rejected {
                self.meters.rejections.add(1, &attributes);
            } else {
                self.meters.failures.add(1, &attributes);
            }
        }
    }

    fn record_trace(&self, observation: &OutcomeObservation<'_>) -> SpanContext {
        let now = SystemTime::now();
        let attributes = observation.span_attributes();
        complete_active_span(observation, &attributes, now)
            .unwrap_or_else(|| self.detached_span(observation, attributes, now))
    }

    fn detached_span(
        &self,
        observation: &OutcomeObservation<'_>,
        attributes: Vec<KeyValue>,
        now: SystemTime,
    ) -> SpanContext {
        let started_at = now.checked_sub(observation.elapsed).unwrap_or(now);
        let mut span = self
            .tracer
            .span_builder(format!("mcp.tool.{}", observation.call.tool))
            .with_start_time(started_at)
            .start(&self.tracer);
        span.set_attributes(attributes);
        if observation.failed() {
            span.set_status(Status::error("Hand tool failed"));
        }
        let context = span.span_context().clone();
        span.end_with_timestamp(now);
        context
    }

    fn record_diagnostic(&self, observation: &OutcomeObservation<'_>, context: SpanContext) {
        let Some((severity, message, error_type)) = observation.diagnostic() else {
            return;
        };
        // Attach synchronously only; no task-local guard crosses an await.
        let _guard = Context::new().with_remote_span_context(context).attach();
        emit_diagnostic_iter(
            &self.logger,
            severity,
            message,
            observation.diagnostic_attributes(error_type),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caller_rejection_retains_error_status_and_warning_policy() {
        let error = HandError::Invalid("safe argument error".into());
        let call = ToolOutcome::new("test", "tool", Instant::now(), Err(&error));
        let observation = OutcomeObservation::new(call, DiagnosticPolicy::All, None);
        assert!(observation.rejected);
        assert_eq!(observation.status(), "error");
        assert_eq!(observation.outcome_name(), "caller_rejected");
        assert!(matches!(
            observation.diagnostic(),
            Some((DiagnosticSeverity::Warning, _, _))
        ));
    }

    #[test]
    fn backend_diagnostic_ownership_suppresses_only_the_duplicate_log() {
        let error = HandError::Transport;
        let call = ToolOutcome::new("analysis-g", "tool", Instant::now(), Err(&error));
        let observation =
            OutcomeObservation::new(call, DiagnosticPolicy::from_backend_reported(true), None);
        assert_eq!(observation.status(), "error");
        assert!(observation.failed());
        assert_eq!(observation.error_type.as_deref(), Some("Transport"));
        assert!(observation.diagnostic().is_none());
    }

    #[test]
    fn safe_failure_details_do_not_attach_to_success_or_rejections() {
        let call = ToolOutcome::new("playwright", "tool", Instant::now(), Ok(()));
        let details = Some(("dispatch", "known"));
        let successful = OutcomeObservation::new(call, DiagnosticPolicy::FailuresOnly, details);
        assert!(successful.failure_detail.is_none());
        let error = HandError::Invalid("safe".into());
        let rejected = ToolOutcome::new("playwright", "tool", Instant::now(), Err(&error));
        let rejected = OutcomeObservation::new(rejected, DiagnosticPolicy::FailuresOnly, details);
        assert!(rejected.diagnostic().is_none());
        assert_eq!(rejected.failure_detail, details);
    }

    #[test]
    fn legacy_diagnostic_flags_preserve_independent_warning_and_error_policies() {
        for (flags, rejection, failure) in [
            ((true, true), true, true),
            ((false, true), false, true),
            ((true, false), true, false),
            ((false, false), false, false),
        ] {
            let policy = DiagnosticPolicy::from_legacy_flags(flags);
            assert_eq!(policy.permits(true), rejection, "{flags:?}");
            assert_eq!(policy.permits(false), failure, "{flags:?}");
        }
    }

    #[test]
    fn wrapped_errors_use_fixed_root_cause_and_numeric_http_status() {
        let error = HandError::UpstreamStatus(429).at_provisioning_phase("safe_phase", "safe_hint");
        let observation = OutcomeObservation::new(
            ToolOutcome::new("gitlab", "tool", Instant::now(), Err(&error)),
            DiagnosticPolicy::All,
            None,
        );
        assert_eq!(observation.error_type.as_deref(), Some("429"));
        assert!(observation.response_shape.is_none());
    }
}
