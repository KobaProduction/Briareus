//! Bounded telemetry queue. A failed collector never blocks panel operations.
use crate::admin::{AdminState, ApiError};
use axum::{Json, extract::State};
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
use zeroize::Zeroizing;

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
    url: Arc<str>,
    token: Arc<Zeroizing<String>>,
    http: reqwest::Client,
}
impl Telemetry {
    pub fn new(url: String, token: Zeroizing<String>) -> anyhow::Result<Self> {
        if !url.is_empty() {
            let u = url::Url::parse(&url)?;
            anyhow::ensure!(
                matches!(u.scheme(), "http" | "https")
                    && u.host_str().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
                    && u.fragment().is_none(),
                "invalid telemetry upstream"
            );
        }
        Ok(Self {
            queue: Arc::new(Mutex::new(VecDeque::new())),
            wake: Arc::new(Notify::new()),
            dropped: Arc::new(AtomicU64::new(0)),
            url: url.into(),
            token: Arc::new(token),
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(5))
                .build()?,
        })
    }
    pub async fn run(self) {
        loop {
            self.wake.notified().await;
            loop {
                let Some(batch) = self.queue.lock().await.pop_front() else {
                    break;
                };
                if self.url.is_empty() {
                    continue;
                }
                let mut req = self
                    .http
                    .post(self.url.as_ref())
                    .json(&json!({"version":1,"events":batch}));
                if !self.token.is_empty() {
                    req = req.bearer_auth(&***self.token);
                }
                if !req.send().await.is_ok_and(|r| r.status().is_success()) {
                    self.dropped.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            }
        }
    }
    async fn enqueue(&self, mut batch: Batch) -> Result<Value, ApiError> {
        if batch.events.is_empty() || batch.events.len() > 500 {
            return Err(ApiError::bad("invalid telemetry batch"));
        }
        for e in &mut batch.events {
            if e.attributes.values().any(|v| v.is_array() || v.is_object()) {
                return Err(ApiError::bad("invalid telemetry attribute"));
            }
            let mut v =
                serde_json::to_value(&*e).map_err(|_| ApiError::bad("invalid telemetry event"))?;
            crate::audit::redact_value(&mut v);
            *e = serde_json::from_value(v).map_err(|_| ApiError::bad("invalid telemetry event"))?;
        }
        let count = batch.events.len();
        let mut q = self.queue.lock().await;
        if q.len() >= 128 {
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        q.push_back(batch.events);
        self.wake.notify_one();
        Ok(
            json!({"accepted":count,"queued_batches":q.len(),"dropped_batches":self.dropped.load(Ordering::Relaxed)}),
        )
    }
}
pub async fn ingest(
    State(s): State<AdminState>,
    crate::admin::Input(p): crate::admin::Input<Batch>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(s.telemetry.enqueue(p).await?))
}
