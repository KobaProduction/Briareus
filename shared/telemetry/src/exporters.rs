//! Fixed, bounded OTLP/HTTP transports for trace, metric and log providers.
//! Each signal shares one no-proxy/no-redirect collector connection pool.
use super::{EXPORT_BATCH_MAX, EXPORT_TIMEOUT, LOG_QUEUE_MAX, TRACE_QUEUE_MAX};
use crate::{TelemetryConfig, TelemetryError};
use opentelemetry::KeyValue;
use opentelemetry_otlp::{Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    logs::{BatchConfigBuilder as LogBatchConfig, BatchLogProcessor, SdkLoggerProvider},
    metrics::{PeriodicReader, SdkMeterProvider},
    trace::{BatchConfigBuilder as SpanBatchConfig, BatchSpanProcessor, SdkTracerProvider},
};
use std::{collections::HashMap, time::Duration};

const MAX_EXPORT_BYTES: usize = 1024 * 1024;

pub(super) struct OtlpConnection {
    client: reqwest_otlp::blocking::Client,
    headers: HashMap<String, String>,
    trace_endpoint: String,
    metric_endpoint: String,
    log_endpoint: String,
}

fn collector_headers(token: &str) -> HashMap<String, String> {
    if token.is_empty() {
        HashMap::new()
    } else {
        HashMap::from([("Authorization".into(), format!("Bearer {token}"))])
    }
}

fn collector_client() -> Result<reqwest_otlp::blocking::Client, TelemetryError> {
    reqwest_otlp::blocking::Client::builder()
        .timeout(EXPORT_TIMEOUT)
        .pool_max_idle_per_host(2)
        .no_proxy()
        .redirect(reqwest_otlp::redirect::Policy::none())
        .build()
        .map_err(|_| TelemetryError)
}

impl OtlpConnection {
    pub(super) fn new(config: &TelemetryConfig) -> Result<Self, TelemetryError> {
        Ok(Self {
            client: collector_client()?,
            headers: collector_headers(&config.bearer_token),
            trace_endpoint: config.signal_url("traces")?,
            metric_endpoint: config.signal_url("metrics")?,
            log_endpoint: config.signal_url("logs")?,
        })
    }

    fn trace_exporter(&self) -> Result<opentelemetry_otlp::SpanExporter, TelemetryError> {
        opentelemetry_otlp::SpanExporter::builder()
            .with_http()
            .with_http_client(self.client.clone())
            .with_endpoint(self.trace_endpoint.clone())
            .with_protocol(Protocol::HttpBinary)
            .with_headers(self.headers.clone())
            .with_timeout(EXPORT_TIMEOUT)
            .with_max_request_body_size(MAX_EXPORT_BYTES)
            .build()
            .map_err(|_| TelemetryError)
    }

    pub(super) fn trace_provider(
        &self,
        resource: Resource,
    ) -> Result<SdkTracerProvider, TelemetryError> {
        let span_batch = SpanBatchConfig::default()
            .with_max_queue_size(TRACE_QUEUE_MAX)
            .with_max_export_batch_size(EXPORT_BATCH_MAX)
            .with_scheduled_delay(Duration::from_millis(500))
            .build();
        Ok(SdkTracerProvider::builder()
            .with_resource(resource)
            .with_span_processor(
                BatchSpanProcessor::builder(self.trace_exporter()?)
                    .with_batch_config(span_batch)
                    .build(),
            )
            .build())
    }

    fn metric_exporter(&self) -> Result<opentelemetry_otlp::MetricExporter, TelemetryError> {
        opentelemetry_otlp::MetricExporter::builder()
            .with_http()
            .with_http_client(self.client.clone())
            .with_endpoint(self.metric_endpoint.clone())
            .with_protocol(Protocol::HttpBinary)
            .with_headers(self.headers.clone())
            .with_timeout(EXPORT_TIMEOUT)
            .with_max_request_body_size(MAX_EXPORT_BYTES)
            .build()
            .map_err(|_| TelemetryError)
    }

    pub(super) fn metric_provider(
        &self,
        resource: Resource,
        interval: Duration,
    ) -> Result<SdkMeterProvider, TelemetryError> {
        Ok(SdkMeterProvider::builder()
            .with_resource(resource)
            .with_reader(
                PeriodicReader::builder(self.metric_exporter()?)
                    .with_interval(interval)
                    .build(),
            )
            .build())
    }

    fn log_exporter(&self) -> Result<opentelemetry_otlp::LogExporter, TelemetryError> {
        opentelemetry_otlp::LogExporter::builder()
            .with_http()
            .with_http_client(self.client.clone())
            .with_endpoint(self.log_endpoint.clone())
            .with_protocol(Protocol::HttpBinary)
            .with_headers(self.headers.clone())
            .with_timeout(EXPORT_TIMEOUT)
            .with_max_request_body_size(MAX_EXPORT_BYTES)
            .build()
            .map_err(|_| TelemetryError)
    }

    pub(super) fn log_provider(
        &self,
        resource: Resource,
    ) -> Result<SdkLoggerProvider, TelemetryError> {
        let log_batch = LogBatchConfig::default()
            .with_max_queue_size(LOG_QUEUE_MAX)
            .with_max_export_batch_size(EXPORT_BATCH_MAX)
            .with_scheduled_delay(Duration::from_millis(500))
            .build();
        Ok(SdkLoggerProvider::builder()
            .with_resource(resource)
            .with_log_processor(
                BatchLogProcessor::builder(self.log_exporter()?)
                    .with_batch_config(log_batch)
                    .build(),
            )
            .build())
    }
}

pub(super) fn service_resource(
    config: &TelemetryConfig,
    version: &'static str,
    attributes: Vec<KeyValue>,
) -> Resource {
    Resource::builder_empty()
        .with_attributes(
            vec![
                KeyValue::new("service.name", config.service_name.clone()),
                KeyValue::new("deployment.environment.name", config.environment.clone()),
                KeyValue::new("service.namespace", config.namespace.clone()),
                KeyValue::new("service.version", version),
            ]
            .into_iter()
            .chain(attributes),
        )
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collector_authorization_is_absent_without_token() {
        assert!(collector_headers("").is_empty());
        assert_eq!(
            collector_headers("fixture")
                .get("Authorization")
                .map(String::as_str),
            Some("Bearer fixture"),
        );
    }
}
