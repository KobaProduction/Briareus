//! Browser events are projected to the same OTLP logs protocol and resource
//! identity as native API diagnostics. The API owns the bounded batch queue.
use super::{Event, Level, Value};
use briareus_telemetry::TelemetryConfig;
use chrono::{DateTime, Utc};
use opentelemetry_proto::tonic::{
    collector::logs::v1::ExportLogsServiceRequest,
    common::v1::{AnyValue, InstrumentationScope, KeyValue, any_value},
    logs::v1::{LogRecord, ResourceLogs, ScopeLogs, SeverityNumber},
    resource::v1::Resource,
};
use zeroize::Zeroizing;

pub(super) struct Target {
    pub url: String,
    pub token: Zeroizing<String>,
    resource: Resource,
}
fn attribute(key: &str, value: any_value::Value) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue { value: Some(value) }),
        ..Default::default()
    }
}
fn text_attribute(key: &str, value: &str) -> KeyValue {
    attribute(key, any_value::Value::StringValue(value.into()))
}
fn nanos(value: DateTime<Utc>) -> u64 {
    value
        .timestamp_nanos_opt()
        .and_then(|v| u64::try_from(v).ok())
        .unwrap_or_default()
}
fn severity(level: &Level) -> (SeverityNumber, &'static str) {
    match level {
        Level::Debug => (SeverityNumber::Debug, "DEBUG"),
        Level::Info => (SeverityNumber::Info, "INFO"),
        Level::Warn => (SeverityNumber::Warn, "WARNING"),
        Level::Error => (SeverityNumber::Error, "ERROR"),
    }
}

fn scalar_attribute(value: &Value) -> Option<any_value::Value> {
    match value {
        Value::String(value) => Some(any_value::Value::StringValue(value.clone())),
        Value::Number(value) => value
            .as_i64()
            .map(any_value::Value::IntValue)
            .or_else(|| value.as_f64().map(any_value::Value::DoubleValue)),
        _ => None,
    }
}

fn additional_attributes(event: &Event) -> Vec<KeyValue> {
    let mut attributes = Vec::new();
    for (key, value) in &event.attributes {
        if key == "duration_ms" && event.duration_ms.is_some() {
            continue;
        }
        if let Some(value) = scalar_attribute(value) {
            attributes.push(attribute(&format!("frontend.{key}"), value));
        }
    }
    attributes
}

fn frontend_attributes(event: &Event) -> Vec<KeyValue> {
    let mut attributes = vec![
        text_attribute("frontend.event", &event.name),
        text_attribute("frontend.route", &event.route),
    ];
    if let Some(duration) = event.duration_ms {
        attributes.push(attribute(
            "frontend.duration_ms",
            any_value::Value::DoubleValue(duration),
        ));
    }
    attributes.extend(additional_attributes(event));
    attributes
}

fn log(event: Event, observed: u64) -> LogRecord {
    let (severity, text) = severity(&event.level);
    let attributes = frontend_attributes(&event);
    LogRecord {
        time_unix_nano: event
            .occurred_at
            .parse::<DateTime<Utc>>()
            .map(nanos)
            .unwrap_or_default(),
        observed_time_unix_nano: observed,
        severity_number: severity as i32,
        severity_text: text.into(),
        body: Some(AnyValue {
            value: Some(any_value::Value::StringValue(event.name)),
        }),
        attributes,
        ..Default::default()
    }
}
impl Target {
    pub(super) fn from_config(config: &TelemetryConfig) -> anyhow::Result<Option<Self>> {
        if config.endpoint.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            url: config.signal_url("logs")?,
            token: Zeroizing::new(config.bearer_token.clone()),
            resource: Resource {
                attributes: vec![
                    text_attribute("service.name", &config.service_name),
                    text_attribute("deployment.environment.name", &config.environment),
                    text_attribute("service.namespace", &config.namespace),
                    text_attribute("service.version", env!("CARGO_PKG_VERSION")),
                ],
                ..Default::default()
            },
        }))
    }
    pub(super) fn request(&self, batch: Vec<Event>) -> ExportLogsServiceRequest {
        let observed = nanos(Utc::now());
        ExportLogsServiceRequest {
            resource_logs: vec![ResourceLogs {
                resource: Some(self.resource.clone()),
                scope_logs: vec![ScopeLogs {
                    scope: Some(InstrumentationScope {
                        name: "briareus.frontend".into(),
                        ..Default::default()
                    }),
                    log_records: batch
                        .into_iter()
                        .map(|event| log(event, observed))
                        .collect(),
                    ..Default::default()
                }],
                ..Default::default()
            }],
        }
    }
}
