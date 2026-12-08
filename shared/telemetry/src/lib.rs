//! Shared bounded OpenTelemetry SDK runtime, independent of application or Hand contracts.
use opentelemetry::{
    KeyValue,
    logs::{LogRecord, Logger, LoggerProvider as _, Severity},
    metrics::{Meter, MeterProvider as _},
    trace::TracerProvider as _,
};
use opentelemetry_otlp::{Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    logs::{BatchConfigBuilder as LogBatchConfig, BatchLogProcessor, SdkLogger, SdkLoggerProvider},
    metrics::{PeriodicReader, SdkMeterProvider},
    trace::{
        BatchConfigBuilder as SpanBatchConfig, BatchSpanProcessor, SdkTracer, SdkTracerProvider,
    },
};
use std::{collections::HashMap, time::Duration};
use url::Url;

#[derive(Debug, thiserror::Error)]
#[error("Invalid telemetry configuration or exporter initialization")]
pub struct TelemetryError;

const TRACE_QUEUE_MAX: usize = 64;
const LOG_QUEUE_MAX: usize = 32;
const EXPORT_BATCH_MAX: usize = 16;
const EXPORT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct TelemetryConfig {
    pub endpoint: String,
    pub bearer_token: String,
    pub environment: String,
    pub service_name: String,
    pub scope: String,
    pub namespace: String,
    pub metric_interval: Duration,
}

impl TelemetryConfig {
    pub fn validate(&self) -> Result<(), TelemetryError> {
        if self.endpoint.is_empty() {
            return Ok(());
        }
        let url = Url::parse(&self.endpoint).map_err(|_| TelemetryError)?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || self.environment.is_empty()
            || self.environment.len() > 63
            || self.service_name.is_empty()
            || self.service_name.len() > 128
            || self.scope.is_empty()
            || self.scope.len() > 64
            || self.metric_interval < Duration::from_secs(1)
            || self.metric_interval > Duration::from_secs(300)
            || !self
                .scope
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            || !self.environment.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            })
        {
            return Err(TelemetryError);
        }
        Ok(())
    }

    pub fn signal_url(&self, signal: &str) -> Result<String, TelemetryError> {
        self.validate()?;
        if !matches!(signal, "traces" | "metrics" | "logs") {
            return Err(TelemetryError);
        }
        let mut base = self.endpoint.trim_end_matches('/').to_owned();
        for path in ["/v1/traces", "/v1/logs", "/v1/metrics"] {
            if base.ends_with(path) {
                base.truncate(base.len() - path.len());
                break;
            }
        }
        Ok(format!("{base}/v1/{signal}"))
    }
}

/// Stable diagnostic severities shared by native services. Set both OTLP
/// fields: collectors and existing alert filters may use the textual field.
#[derive(Clone, Copy)]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Error,
}

/// Emit a bounded, static diagnostic. Consumers own outcome classification;
/// the common exporter owns the wire-level severity representation.
pub fn emit_diagnostic<const N: usize>(
    logger: &SdkLogger,
    severity: DiagnosticSeverity,
    message: &'static str,
    attributes: [(&'static str, impl Into<opentelemetry::logs::AnyValue>); N],
) {
    let (number, text) = match severity {
        DiagnosticSeverity::Info => (Severity::Info, "INFO"),
        DiagnosticSeverity::Warning => (Severity::Warn, "WARNING"),
        DiagnosticSeverity::Error => (Severity::Error, "ERROR"),
    };
    let mut record = logger.create_log_record();
    record.set_body(message.into());
    record.set_severity_number(number);
    record.set_severity_text(text);
    record.add_attributes(attributes.map(|(key, value)| (key, value.into())));
    logger.emit(record);
}

pub struct TelemetryProviders {
    tracer_provider: SdkTracerProvider,
    meter_provider: SdkMeterProvider,
    logger_provider: SdkLoggerProvider,
}

impl TelemetryProviders {
    /// Initialize on a blocking worker; no exporters exist for an empty endpoint.
    pub fn start(
        config: TelemetryConfig,
        version: &'static str,
        attributes: Vec<KeyValue>,
    ) -> Result<Option<Self>, TelemetryError> {
        config.validate()?;
        if config.endpoint.is_empty() {
            return Ok(None);
        }
        let headers = if config.bearer_token.is_empty() {
            HashMap::new()
        } else {
            HashMap::from([(
                "Authorization".to_owned(),
                format!("Bearer {}", config.bearer_token),
            )])
        };
        // The OTLP bearer token must never follow a collector 3xx redirect.
        // Reuse one very small connection pool across all three exporters.
        let collector = reqwest_otlp::blocking::Client::builder()
            .timeout(EXPORT_TIMEOUT)
            .pool_max_idle_per_host(2)
            .no_proxy()
            .redirect(reqwest_otlp::redirect::Policy::none())
            .build()
            .map_err(|_| TelemetryError)?;
        let traces_url = config.signal_url("traces")?;
        let metrics_url = config.signal_url("metrics")?;
        let logs_url = config.signal_url("logs")?;

        let resource = Resource::builder_empty()
            .with_attributes(
                vec![
                    KeyValue::new("service.name", config.service_name),
                    KeyValue::new("deployment.environment.name", config.environment),
                    KeyValue::new("service.namespace", config.namespace),
                    KeyValue::new("service.version", version),
                ]
                .into_iter()
                .chain(attributes),
            )
            .build();

        let spans = opentelemetry_otlp::SpanExporter::builder()
            .with_http()
            .with_http_client(collector.clone())
            .with_endpoint(traces_url)
            .with_protocol(Protocol::HttpBinary)
            .with_headers(headers.clone())
            .with_timeout(EXPORT_TIMEOUT)
            .with_max_request_body_size(1024 * 1024)
            .build()
            .map_err(|_| TelemetryError)?;
        let span_batch = SpanBatchConfig::default()
            .with_max_queue_size(TRACE_QUEUE_MAX)
            .with_max_export_batch_size(EXPORT_BATCH_MAX)
            .with_scheduled_delay(Duration::from_millis(500))
            .build();
        let tracer_provider = SdkTracerProvider::builder()
            .with_resource(resource.clone())
            .with_span_processor(
                BatchSpanProcessor::builder(spans)
                    .with_batch_config(span_batch)
                    .build(),
            )
            .build();
        let metrics = opentelemetry_otlp::MetricExporter::builder()
            .with_http()
            .with_http_client(collector.clone())
            .with_endpoint(metrics_url)
            .with_protocol(Protocol::HttpBinary)
            .with_headers(headers.clone())
            .with_timeout(EXPORT_TIMEOUT)
            .with_max_request_body_size(1024 * 1024)
            .build()
            .map_err(|_| TelemetryError)?;
        let meter_provider = SdkMeterProvider::builder()
            .with_resource(resource.clone())
            .with_reader(
                PeriodicReader::builder(metrics)
                    .with_interval(config.metric_interval)
                    .build(),
            )
            .build();
        let logs = opentelemetry_otlp::LogExporter::builder()
            .with_http()
            .with_http_client(collector)
            .with_endpoint(logs_url)
            .with_protocol(Protocol::HttpBinary)
            .with_headers(headers)
            .with_timeout(EXPORT_TIMEOUT)
            .with_max_request_body_size(1024 * 1024)
            .build()
            .map_err(|_| TelemetryError)?;
        let log_batch = LogBatchConfig::default()
            .with_max_queue_size(LOG_QUEUE_MAX)
            .with_max_export_batch_size(EXPORT_BATCH_MAX)
            .with_scheduled_delay(Duration::from_millis(500))
            .build();
        let logger_provider = SdkLoggerProvider::builder()
            .with_resource(resource)
            .with_log_processor(
                BatchLogProcessor::builder(logs)
                    .with_batch_config(log_batch)
                    .build(),
            )
            .build();
        Ok(Some(Self {
            tracer_provider,
            meter_provider,
            logger_provider,
        }))
    }

    pub fn tracer(&self, instrumentation: &'static str) -> SdkTracer {
        self.tracer_provider.tracer(instrumentation)
    }

    pub fn meter(&self, instrumentation: &'static str) -> Meter {
        self.meter_provider.meter(instrumentation)
    }

    pub fn logger(&self, instrumentation: &'static str) -> SdkLogger {
        self.logger_provider.logger(instrumentation)
    }

    /// Shutdown off the async worker. Exporter timeouts remain bounded.
    pub fn shutdown(&self) {
        let _ = self.tracer_provider.shutdown_with_timeout(EXPORT_TIMEOUT);
        let _ = self.meter_provider.shutdown();
        let _ = self.logger_provider.shutdown_with_timeout(EXPORT_TIMEOUT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(endpoint: &str) -> TelemetryConfig {
        TelemetryConfig {
            endpoint: endpoint.into(),
            bearer_token: "synthetic-collector".into(),
            environment: "test".into(),
            service_name: "briareus-test".into(),
            scope: "gateway".into(),
            namespace: "briareus".into(),
            metric_interval: Duration::from_secs(1),
        }
    }

    #[test]
    fn disabled_has_no_sdk_workers() {
        assert!(
            TelemetryProviders::start(config(""), "test", vec![])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn validates_collector_boundary() {
        assert_eq!(
            config("http://127.0.0.1:4318/v1/logs")
                .signal_url("traces")
                .unwrap(),
            "http://127.0.0.1:4318/v1/traces"
        );
        for bad in [
            "http://user:pass@localhost",
            "https://example.test?token=x",
            "file:///tmp/file",
        ] {
            assert!(config(bad).validate().is_err());
        }
    }
}
