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
        let mut q = self.queue.lock().await;
        if q.len() >= 128 {
            q.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        q.push_back(batch.events);
        self.wake.notify_one();
        Ok(
            json!({"accepted":count,"queued_batches":q.len(),"dropped_batches":self.dropped.load(Ordering::Relaxed),"forwarding_configured":!self.url.is_empty()}),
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
mod tests {
    use super::*;
    use axum::{Router, http::HeaderMap, routing::post};

    #[tokio::test]
    async fn collector_receives_only_projected_diagnostics() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let app = Router::new().route(
            "/",
            post(move |headers: HeaderMap, Json(body): Json<Value>| {
                let tx = tx.clone();
                async move {
                    assert_eq!(headers["authorization"], "Bearer fixture-token");
                    tx.send(body).await.unwrap();
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let telemetry = Telemetry::new(
            format!("http://{address}"),
            Zeroizing::new("fixture-token".into()),
        )
        .unwrap();
        let batch = serde_json::from_value(json!({"events":[{
            "id":"SECRET","name":"api.request","level":"info","occurredAt":"2026-01-01T00:00:00Z",
            "route":"#git/github/SECRET","attributes":{"path":"/api/accounts/SECRET?token=SECRET",
                "method":"GET","status":200,"error_message":"SECRET","request_id":"SECRET","api_key":"SECRET"}
        }]})).unwrap();
        let ack = telemetry.enqueue(batch).await.unwrap();
        assert_eq!(ack["accepted"], 1);
        assert_eq!(ack["forwarding_configured"], true);
        let worker = tokio::spawn(telemetry.run());
        let body = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!body.to_string().contains("SECRET"));
        assert_eq!(
            body["events"][0]["attributes"],
            json!({"path":"/api/accounts","method":"GET","status":200})
        );
        assert_eq!(body["events"][0]["route"], "git");
        worker.abort();
        server.abort();
    }
}
