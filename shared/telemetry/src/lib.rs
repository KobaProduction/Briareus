//! Shared bounded OpenTelemetry SDK runtime, independent of application or Hand contracts.
use opentelemetry::{
    KeyValue,
    logs::{LogRecord, Logger, LoggerProvider as _, Severity},
    metrics::{Meter, MeterProvider as _},
    trace::TracerProvider as _,
};
use opentelemetry_sdk::{
    logs::{SdkLogger, SdkLoggerProvider},
    metrics::SdkMeterProvider,
    trace::{SdkTracer, SdkTracerProvider},
};
use std::time::Duration;
use url::Url;

mod exporters;
use exporters::{OtlpConnection, service_resource};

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

fn valid_collector_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

impl TelemetryConfig {
    fn valid_labels(&self) -> bool {
        (1..=128).contains(&self.service_name.len())
            && (1..=64).contains(&self.scope.len())
            && (1..=63).contains(&self.environment.len())
            && self
                .scope
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            && self.environment.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-')
            })
    }

    pub fn validate(&self) -> Result<(), TelemetryError> {
        if self.endpoint.is_empty() {
            return Ok(());
        }
        let url = Url::parse(&self.endpoint).map_err(|_| TelemetryError)?;
        let interval = Duration::from_secs(1)..=Duration::from_secs(300);
        if valid_collector_url(&url)
            && self.valid_labels()
            && interval.contains(&self.metric_interval)
        {
            Ok(())
        } else {
            Err(TelemetryError)
        }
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

impl DiagnosticSeverity {
    fn wire(self) -> (Severity, &'static str) {
        match self {
            Self::Info => (Severity::Info, "INFO"),
            Self::Warning => (Severity::Warn, "WARNING"),
            Self::Error => (Severity::Error, "ERROR"),
        }
    }
}

/// Emit a bounded, static diagnostic. Consumers own outcome classification;
/// the common exporter owns the wire-level severity representation.
pub fn emit_diagnostic<const N: usize>(
    logger: &SdkLogger,
    severity: DiagnosticSeverity,
    message: &'static str,
    attributes: [(&'static str, impl Into<opentelemetry::logs::AnyValue>); N],
) {
    emit_diagnostic_iter(logger, severity, message, attributes);
}

/// Emit the same bounded diagnostic with a variable number of safe owner fields.
/// Dynamic data must still be validated by the caller before it reaches OTLP.
pub fn emit_diagnostic_iter<V: Into<opentelemetry::logs::AnyValue>>(
    logger: &SdkLogger,
    severity: DiagnosticSeverity,
    message: &'static str,
    attributes: impl IntoIterator<Item = (&'static str, V)>,
) {
    let (number, text) = severity.wire();
    let mut record = logger.create_log_record();
    record.set_body(message.into());
    record.set_severity_number(number);
    record.set_severity_text(text);
    record.add_attributes(
        attributes
            .into_iter()
            .map(|(key, value)| (key, value.into())),
    );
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
        let transport = OtlpConnection::new(&config)?;
        let resource = service_resource(&config, version, attributes);
        Ok(Some(Self {
            tracer_provider: transport.trace_provider(resource.clone())?,
            meter_provider: transport.metric_provider(resource.clone(), config.metric_interval)?,
            logger_provider: transport.log_provider(resource)?,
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

    #[test]
    fn interval_boundaries_and_scope_labels_remain_checked() {
        let mut settings = config("http://127.0.0.1:4318");
        settings.metric_interval = Duration::from_secs(300);
        assert!(settings.validate().is_ok());
        settings.metric_interval = Duration::from_secs(301);
        assert!(settings.validate().is_err());
        settings.metric_interval = Duration::from_secs(1);
        settings.scope = "invalid/scope".into();
        assert!(settings.validate().is_err());
        settings.scope = "valid_scope".into();
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn invalid_environment_and_embedded_collector_secrets_fail_closed() {
        let mut settings = config("http://localhost:4318");
        settings.environment = "INVALID".into();
        assert!(settings.validate().is_err());
        settings.environment = "prod.eu_2".into();
        assert!(settings.validate().is_ok());
        for endpoint in ["https://example.test/#secret", "http://user@localhost"] {
            settings.endpoint = endpoint.into();
            assert!(settings.validate().is_err());
        }
    }
}
