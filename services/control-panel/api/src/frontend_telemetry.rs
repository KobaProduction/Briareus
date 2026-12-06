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

    async fn forward(&self, batch: Vec<Event>) -> bool {
        let Some(target) = &self.target else {
            return false;
        };
        let request = target.request(batch);
        let mut req = self
            .http
            .post(&target.url)
            .header("Content-Type", "application/x-protobuf")
            .body(request.encode_to_vec());
        if !target.token.is_empty() {
            req = req.bearer_auth(&*target.token);
        }
        let Ok(mut response) = req.send().await else {
            return false;
        };
        if response.status() != reqwest::StatusCode::OK {
            return false;
        }
        // Never retain an arbitrarily large or untrusted collector response.
        let mut bytes = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if bytes.len() + chunk.len() <= 16 * 1024 => {
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                _ => return false,
            }
        }
        ExportLogsServiceResponse::decode(bytes.as_slice()).is_ok_and(|ack| {
            ack.partial_success
                .is_none_or(|part| part.rejected_log_records == 0)
        })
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
    async fn enqueue(&self, mut batch: Batch) -> Result<Value, ApiError> {
        if batch.events.is_empty() || batch.events.len() > 100 {
            return Err(ApiError::bad("invalid telemetry batch"));
        }
        for e in &mut batch.events {
            if e.attributes.values().any(|v| v.is_array() || v.is_object()) {
                return Err(ApiError::bad("invalid telemetry attribute"));
            }
            projection::sanitize(e)?;
        }
        let count = batch.events.len();
        if self.target.is_none() {
            return Ok(
                json!({"accepted":count,"queued_batches":0,"dropped_batches":0,
                "forwarded_batches":0,"forwarding_configured":false}),
            );
        }
        let mut q = self.queue.lock().await;
        if q.len() >= 128 {
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        q.push_back(batch.events);
        self.wake.notify_one();
        Ok(
            json!({"accepted":count,"queued_batches":q.len(),"dropped_batches":self.dropped.load(Ordering::Relaxed),"forwarded_batches":self.forwarded.load(Ordering::Relaxed),"forwarding_configured":true}),
        )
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
