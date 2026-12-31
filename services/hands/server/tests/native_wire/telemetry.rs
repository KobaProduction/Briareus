use super::*;

#[derive(Clone, PartialEq, prost::Message)]
struct AnyValue {
    #[prost(string, tag = "1")]
    string_value: String,
}
#[derive(Clone, PartialEq, prost::Message)]
struct KeyValue {
    #[prost(string, tag = "1")]
    key: String,
    #[prost(message, optional, tag = "2")]
    value: Option<AnyValue>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Status {
    #[prost(int32, tag = "3")]
    code: i32,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Span {
    #[prost(bytes = "vec", tag = "1")]
    trace_id: Vec<u8>,
    #[prost(message, repeated, tag = "9")]
    attributes: Vec<KeyValue>,
    #[prost(message, optional, tag = "15")]
    status: Option<Status>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ScopeSpans {
    #[prost(message, repeated, tag = "2")]
    spans: Vec<Span>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ResourceSpans {
    #[prost(message, repeated, tag = "2")]
    scope_spans: Vec<ScopeSpans>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct TraceExport {
    #[prost(message, repeated, tag = "1")]
    resource_spans: Vec<ResourceSpans>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct LogRecord {
    #[prost(int32, tag = "2")]
    severity_number: i32,
    #[prost(string, tag = "3")]
    severity_text: String,
    #[prost(bytes = "vec", tag = "9")]
    trace_id: Vec<u8>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ScopeLogs {
    #[prost(message, repeated, tag = "2")]
    log_records: Vec<LogRecord>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ResourceLogs {
    #[prost(message, repeated, tag = "2")]
    scope_logs: Vec<ScopeLogs>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct LogExport {
    #[prost(message, repeated, tag = "1")]
    resource_logs: Vec<ResourceLogs>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct Metric {
    #[prost(string, tag = "1")]
    name: String,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ScopeMetrics {
    #[prost(message, repeated, tag = "2")]
    metrics: Vec<Metric>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct ResourceMetrics {
    #[prost(message, repeated, tag = "2")]
    scope_metrics: Vec<ScopeMetrics>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct MetricExport {
    #[prost(message, repeated, tag = "1")]
    resource_metrics: Vec<ResourceMetrics>,
}
fn trace_spans(state: &FixtureState) -> Vec<Span> {
    use prost::Message;
    state
        .otlp
        .get("/v1/traces")
        .into_iter()
        .flatten()
        .flat_map(|bytes| {
            TraceExport::decode(bytes.as_slice())
                .unwrap()
                .resource_spans
        })
        .flat_map(|resource| resource.scope_spans)
        .flat_map(|scope| scope.spans)
        .collect()
}

fn log_records(state: &FixtureState) -> Vec<LogRecord> {
    use prost::Message;
    state
        .otlp
        .get("/v1/logs")
        .into_iter()
        .flatten()
        .flat_map(|bytes| LogExport::decode(bytes.as_slice()).unwrap().resource_logs)
        .flat_map(|resource| resource.scope_logs)
        .flat_map(|scope| scope.log_records)
        .collect()
}

fn metric_names(state: &FixtureState) -> BTreeSet<String> {
    use prost::Message;
    state
        .otlp
        .get("/v1/metrics")
        .into_iter()
        .flatten()
        .flat_map(|bytes| {
            MetricExport::decode(bytes.as_slice())
                .unwrap()
                .resource_metrics
        })
        .flat_map(|resource| resource.scope_metrics)
        .flat_map(|scope| scope.metrics)
        .map(|metric| metric.name)
        .collect()
}

struct TelemetryEvidence {
    spans: Vec<Span>,
    logs: Vec<LogRecord>,
    metrics: BTreeSet<String>,
}

impl TelemetryEvidence {
    fn new(state: &FixtureState) -> Self {
        let (spans, logs, metrics) = decode_telemetry(state);
        Self {
            spans,
            logs,
            metrics,
        }
    }

    fn rejected_spans(&self) -> Vec<&Span> {
        self.spans
            .iter()
            .filter(|span| {
                span.attributes.iter().any(|attribute| {
                    attribute.key == "mcp.outcome"
                        && attribute
                            .value
                            .as_ref()
                            .is_some_and(|value| value.string_value == "caller_rejected")
                })
            })
            .collect()
    }

    fn correlated(&self, rejected: &[&Span]) -> bool {
        self.logs.iter().any(|record| {
            rejected
                .iter()
                .any(|span| !span.trace_id.is_empty() && span.trace_id == record.trace_id)
        })
    }

    fn required_signal_metadata(&self) -> bool {
        self.logs
            .iter()
            .any(|record| record.severity_text == "WARNING")
            && self
                .logs
                .iter()
                .any(|record| record.severity_text == "ERROR")
            && ["mcp.tool.calls", "mcp.tool.errors", "mcp.tool.rejections"]
                .iter()
                .all(|name| self.metrics.contains(*name))
    }

    fn complete(&self, rejected: &[&Span]) -> bool {
        !rejected.is_empty()
            && rejected
                .iter()
                .all(|span| span.status.as_ref().is_none_or(|status| status.code == 0))
            && self
                .spans
                .iter()
                .any(|span| span.status.as_ref().is_some_and(|status| status.code == 2))
            && self.required_signal_metadata()
            && self.correlated(rejected)
    }

    fn diagnostics(&self, rejected: &[&Span]) -> String {
        let errors = self
            .spans
            .iter()
            .any(|span| span.status.as_ref().is_some_and(|status| status.code == 2));
        let warning = self
            .logs
            .iter()
            .any(|record| record.severity_text == "WARNING");
        let error_log = self
            .logs
            .iter()
            .any(|record| record.severity_text == "ERROR");
        format!(
            "rejected={} errors={errors} WARN={warning} ERROR={error_log} metrics={:?} correlated={}",
            rejected.len(),
            self.metrics,
            self.correlated(rejected)
        )
    }
}

fn assert_telemetry_private(state: &FixtureState) {
    assert!(
        state.otlp.values().flatten().all(|body| !body
            .windows(b"wire-fixture".len())
            .any(|part| part == b"wire-fixture")),
        "private terminal payload exported"
    );
}

fn telemetry_observation(state: &FixtureState) -> (bool, String) {
    let evidence = TelemetryEvidence::new(state);
    let rejected = evidence.rejected_spans();
    let completed = evidence.complete(&rejected);
    if completed {
        assert_telemetry_private(state);
    }
    (completed, evidence.diagnostics(&rejected))
}

type DecodedTelemetry = (Vec<Span>, Vec<LogRecord>, BTreeSet<String>);

fn decode_telemetry(state: &FixtureState) -> DecodedTelemetry {
    (trace_spans(state), log_records(state), metric_names(state))
}
pub(super) async fn check_telemetry(shared: &Arc<Mutex<FixtureState>>) {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let (completed, diagnostics) = telemetry_observation(&shared.lock().unwrap());
        if completed {
            break;
        }
        assert!(Instant::now() < deadline, "OTLP incomplete: {diagnostics}");
        sleep(Duration::from_millis(80)).await;
    }
}
