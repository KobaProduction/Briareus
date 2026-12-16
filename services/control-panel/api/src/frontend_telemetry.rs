//! Bounded telemetry queue. A failed collector never blocks panel operations.
use crate::admin::{AdminState, ApiError};
use axum::{Json, extract::State};
use briareus_telemetry::TelemetryConfig;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceResponse;
use prost::Message;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Mutex, Notify};

mod otlp;
mod projection;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    id: String,
    name: String,
    level: Level,
    #[serde(rename = "occurredAt")]
    occurred_at: String,
    #[serde(rename = "durationMs", skip_serializing_if = "Option::is_none")]
    duration_ms: Option<f64>,
    route: String,
    #[serde(default)]
    attributes: BTreeMap<String, Value>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Level {
    Debug,
    Info,
    Warn,
    Error,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    events: Vec<Event>,
}
#[derive(Clone)]
pub struct Telemetry {
    queue: Arc<Mutex<VecDeque<Vec<Event>>>>,
    wake: Arc<Notify>,
    dropped: Arc<AtomicU64>,
    target: Option<Arc<otlp::Target>>,
    http: reqwest::Client,
    forwarded: Arc<AtomicU64>,
}
impl Telemetry {
    pub fn new(config: &TelemetryConfig) -> anyhow::Result<Self> {
        config.validate()?;
        Ok(Self {
            target: otlp::Target::from_config(config)?.map(Arc::new),
            queue: Arc::new(Mutex::new(VecDeque::new())),
            wake: Arc::new(Notify::new()),
            dropped: Arc::new(AtomicU64::new(0)),
            forwarded: Arc::new(AtomicU64::new(0)),
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()?,
        })
    }

    fn collector_request(
        &self,
        target: &otlp::Target,
        batch: Vec<Event>,
    ) -> reqwest::RequestBuilder {
        let request = target.request(batch);
        let mut builder = self
            .http
            .post(&target.url)
            .header("Content-Type", "application/x-protobuf")
            .body(request.encode_to_vec());
        if !target.token.is_empty() {
            builder = builder.bearer_auth(&*target.token);
        }
        builder
    }

    fn complete_collector_delivery(bytes: &[u8]) -> bool {
        ExportLogsServiceResponse::decode(bytes).is_ok_and(|ack| {
            ack.partial_success
                .is_none_or(|part| part.rejected_log_records == 0)
        })
    }

    async fn collector_ack(mut response: reqwest::Response) -> bool {
        if response.status() != reqwest::StatusCode::OK {
            return false;
        }
        // Never retain an arbitrarily large or untrusted collector response.
        let mut bytes = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if chunk.len() <= (16 * 1024usize).saturating_sub(bytes.len()) => {
                    bytes.extend_from_slice(&chunk)
                }
                Ok(None) => break,
                _ => return false,
            }
        }
        Self::complete_collector_delivery(&bytes)
    }

    async fn forward(&self, batch: Vec<Event>) -> bool {
        let Some(target) = &self.target else {
            return false;
        };
        let request = self.collector_request(target, batch);
        let Ok(response) = request.send().await else {
            return false;
        };
        Self::collector_ack(response).await
    }

    pub async fn run(self) {
        loop {
            self.wake.notified().await;
            loop {
                let Some(batch) = self.queue.lock().await.pop_front() else {
                    break;
                };
                if self.forward(batch).await {
                    self.forwarded.fetch_add(1, Ordering::Relaxed);
                } else {
                    // Partial or ambiguous outcomes are not replayed.
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }
    fn sanitized_events(mut batch: Batch) -> Result<Vec<Event>, ApiError> {
        if batch.events.is_empty() || batch.events.len() > 100 {
            return Err(ApiError::bad("invalid telemetry batch"));
        }
        for event in &mut batch.events {
            if event
                .attributes
                .values()
                .any(|value| value.is_array() || value.is_object())
            {
                return Err(ApiError::bad("invalid telemetry attribute"));
            }
            projection::sanitize(event)?;
        }
        Ok(batch.events)
    }

    fn forwarding_disabled_ack(count: usize) -> Value {
        json!({"accepted":count,"queued_batches":0,"dropped_batches":0,
            "forwarded_batches":0,"forwarding_configured":false})
    }

    async fn queue_events(&self, events: Vec<Event>) -> Value {
        let count = events.len();
        let mut queue = self.queue.lock().await;
        if queue.len() >= 128 {
            queue.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        queue.push_back(events);
        self.wake.notify_one();
        json!({"accepted":count,"queued_batches":queue.len(),
            "dropped_batches":self.dropped.load(Ordering::Relaxed),
            "forwarded_batches":self.forwarded.load(Ordering::Relaxed),
            "forwarding_configured":true})
    }

    async fn enqueue(&self, batch: Batch) -> Result<Value, ApiError> {
        let events = Self::sanitized_events(batch)?;
        if self.target.is_none() {
            return Ok(Self::forwarding_disabled_ack(events.len()));
        }
        Ok(self.queue_events(events).await)
    }
}
pub async fn ingest(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<Batch>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(s.telemetry.enqueue(p).await?))
}

#[cfg(test)]
mod tests;
