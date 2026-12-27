//! Optional, bounded read of the owner aggregate. Never reads the raw table.
use super::McpGateway;
use crate::config::ClickHouseConfig;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

const QUERY: &str = r"SELECT toUInt8(grouping(hand)) AS timeline, toUInt32(intDiv(toUnixTimestamp(bucket), {step:UInt32}) * {step:UInt32}) AS slot, hand, tool,
toUInt32(sum(calls)) AS amount, toUInt32(sum(errors)) AS failures,
round(sum(avg_ms * calls) / sum(calls), 2) AS mean_ms, max(p95_ms) AS peak_p95_ms
FROM briareus_history.mcp_metrics_5m
WHERE node_id = {node:String} AND bucket >= toDateTime(intDiv(toUnixTimestamp(now()), {step:UInt32}) * {step:UInt32}) - toIntervalHour({hours:UInt32})
GROUP BY GROUPING SETS ((slot), (hand, tool))
ORDER BY amount DESC, hand, tool
LIMIT 32 BY timeline SETTINGS max_threads=1,max_execution_time=4,max_memory_usage=134217728 FORMAT JSON";
const MAX_BYTES: usize = 96 * 1024;

pub(super) struct Reader {
    url: String,
    username: String,
    password: String,
    node: String,
    cache: Mutex<Vec<(u32, Instant, Value)>>,
}

impl Reader {
    pub(super) fn new(config: &ClickHouseConfig) -> Self {
        Self {
            url: config.url.clone(),
            username: config.user.clone(),
            password: config.password.clone(),
            node: config.node.clone(),
            cache: Mutex::new(Vec::new()),
        }
    }

    async fn query(
        &self,
        http: &reqwest::Client,
        step: u32,
        hours: u32,
    ) -> Result<reqwest::Response, ()> {
        http.post(&self.url)
            .basic_auth(&self.username, Some(&self.password))
            .query(&[
                ("param_node", self.node.as_str()),
                ("param_step", &step.to_string()),
                ("param_hours", &hours.to_string()),
            ])
            .body(QUERY)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| ())?
            .error_for_status()
            .map_err(|_| ())
    }
    async fn rows(mut response: reqwest::Response) -> Result<Value, ()> {
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
            if bytes.len() + chunk.len() > MAX_BYTES {
                return Err(());
            }
            bytes.extend_from_slice(&chunk);
        }
        let mut result: Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
        let data = result["data"].take();
        if data.as_array().is_none_or(|rows| rows.len() > 64) {
            return Err(());
        }

        Ok(data)
    }

    async fn read(&self, http: &reqwest::Client, days: u32) -> Result<Value, ()> {
        let step = match days {
            1 => 3600,
            7 => 21600,
            30 => 86400,
            _ => return Err(()),
        };
        let mut cache = self.cache.lock().await;
        cache.retain(|(_, t, _)| t.elapsed() < Duration::from_secs(60));
        if let Some((_, _, value)) = cache.iter().find(|(d, _, _)| *d == days) {
            return Ok(value.clone());
        }
        let hours = days * 24 - step / 3600;
        let response = self.query(http, step, hours).await?;
        let data = Self::rows(response).await?;
        let value =
            json!({"days":days,"step":step,"as_of":chrono::Utc::now().timestamp(),"rows":data});
        cache.push((days, Instant::now(), value.clone()));
        Ok(value)
    }
}

impl McpGateway {
    pub(crate) async fn call_metrics(&self, days: u32) -> Result<Value, ()> {
        let reader = self.metrics_reader.as_ref().ok_or(())?;
        tokio::time::timeout(Duration::from_secs(6), reader.read(&self.client, days))
            .await
            .map_err(|_| ())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::Query, routing::post};
    use std::{
        collections::BTreeMap,
        sync::Arc,
        sync::atomic::{AtomicUsize, Ordering},
    };

    fn metrics_route(calls: Arc<AtomicUsize>) -> axum::routing::MethodRouter {
        post(
            move |Query(params): Query<BTreeMap<String, String>>, body: String| async move {
                calls.fetch_add(1, Ordering::SeqCst);
                assert_eq!(params["param_node"], "fixture");
                assert_eq!(params["param_hours"], "23");
                assert_eq!(params["param_step"], "3600");
                assert!(body.contains("mcp_metrics_5m"));
                assert!(!body.contains("mcp_call_events"));
                Json(json!({"data":[{"timeline":1,"amount":42}]}))
            },
        )
    }
    async fn fixture(count: Arc<AtomicUsize>) -> (String, tokio::task::JoinHandle<()>) {
        let route = metrics_route(count);
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", socket.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(socket, Router::new().route("/", route))
                .await
                .unwrap()
        });

        (url, server)
    }
    #[tokio::test]
    async fn aggregate_is_node_scoped_bounded_and_cached() {
        let count = Arc::new(AtomicUsize::new(0));
        let (url, server) = fixture(count.clone()).await;
        let reader = Reader::new(&ClickHouseConfig {
            url,
            user: "fixture".into(),
            password: "local".into(),
            node: "fixture".into(),
        });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(reader.read(&client, 90).await.is_err());
        let response = reader.read(&client, 1).await.unwrap();
        assert_eq!(response["rows"][0]["amount"], 42);
        assert_eq!(reader.read(&client, 1).await.unwrap(), response);
        assert_eq!(count.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
