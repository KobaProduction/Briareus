//! Gateway-owned dynamic Valkey and private HTTP discovery. No caller authorization here.
//! Discovery is never a substitute for JWT issuer/audience/node-role verification.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

use crate::config::DirectoryConfig;
use briareus_service_discovery_rs::{DiscoveryReader, ServiceIdentity};
use futures_util::{StreamExt, stream};
use reqwest::{Client, redirect::Policy};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use url::Url;

const SNAPSHOT_TTL: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_PROBE_BYTES: usize = 4096;

/// Enforce the limit while reading, including chunked responses without a
/// declared length. Never accumulate an oversized readiness body.
async fn read_probe_body(mut reply: reqwest::Response) -> Option<Vec<u8>> {
    if !reply.status().is_success()
        || reply
            .content_length()
            .is_some_and(|bytes| bytes > MAX_PROBE_BYTES as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = reply.chunk().await.ok()? {
        if chunk.len() > MAX_PROBE_BYTES - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

#[derive(Clone, Debug, Serialize)]
pub struct ServiceAvailability {
    #[serde(flatten)]
    pub identity: ServiceIdentity,
    pub mcp_path: String,
    pub connected: bool,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeHealth {
    service: ServiceIdentity,
    environment: String,
    ready: bool,
}

struct CachedSnapshot {
    valid_until: Instant,
    services: Vec<ServiceAvailability>,
}

#[derive(Clone)]
pub struct GatewayDirectory {
    known: Arc<Vec<ServiceIdentity>>,
    reader: Option<DiscoveryReader>,
    environment: String,
    http: Client,
    targets: Arc<BTreeMap<String, Url>>,
    // A short-lived snapshot avoids per-request Valkey traffic and matches Python's TTL.
    snapshot: Arc<Mutex<Option<CachedSnapshot>>>,
}

impl GatewayDirectory {
    pub fn new(known: Vec<ServiceIdentity>, config: DirectoryConfig) -> anyhow::Result<Self> {
        let reader = config
            .discovery
            .as_ref()
            .map(DiscoveryReader::new)
            .transpose()?;
        let environment = config.environment;
        let targets = config.targets;
        let http = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(PROBE_TIMEOUT)
            .timeout(PROBE_TIMEOUT)
            .pool_max_idle_per_host(8)
            .build()?;
        Ok(Self {
            known: Arc::new(known),
            reader,
            environment,
            http,
            targets: Arc::new(targets),
            snapshot: Arc::new(Mutex::new(None)),
        })
    }

    async fn probe(&self, identity: &ServiceIdentity) -> bool {
        let url = self.targets.get(&identity.id).cloned().unwrap_or_else(|| {
            Url::parse(&identity.internal_origin()).expect("trusted service origin")
        });
        let Ok(path) = url.join("health/discovery") else {
            return false;
        };
        let Ok(reply) = self.http.get(path).send().await else {
            return false;
        };
        // A private readiness response is not a public authorization proof.
        let Some(body) = read_probe_body(reply).await else {
            return false;
        };
        let Ok(health) = serde_json::from_slice::<ProbeHealth>(&body) else {
            return false;
        };
        health.ready && health.environment == self.environment && health.service == *identity
    }

    pub async fn snapshot(&self) -> Vec<ServiceAvailability> {
        let mut cache = self.snapshot.lock().await;
        if let Some(snapshot) = cache.as_ref()
            && snapshot.valid_until > Instant::now()
        {
            return snapshot.services.clone();
        }
        let mut candidates = BTreeMap::<String, ServiceIdentity>::new();
        for service in self.known.iter() {
            candidates.insert(service.id.clone(), service.clone());
        }
        let active: BTreeSet<String> = if let Some(reader) = &self.reader {
            let (registered, inventory) =
                tokio::join!(reader.active_services(), reader.inventory());
            if let (Ok(active), Ok(inventory)) = (registered, inventory) {
                for service in inventory {
                    candidates.insert(service.id.clone(), service);
                }
                active
            } else {
                BTreeSet::new() // No stale availability on Valkey failure.
            }
        } else {
            BTreeSet::new()
        };
        // Small V1 catalog: probe only explicitly leased candidates, with bounded total.
        let services: Vec<ServiceAvailability> = stream::iter(candidates.into_values().take(1024))
            .map(|identity| async {
                let connected = active.contains(&identity.id) && self.probe(&identity).await;
                ServiceAvailability {
                    mcp_path: identity.mcp_path(),
                    identity,
                    connected,
                }
            })
            .buffer_unordered(12)
            .collect()
            .await;
        *cache = Some(CachedSnapshot {
            valid_until: Instant::now() + SNAPSHOT_TTL,
            services: services.clone(),
        });
        services
    }

    pub fn backend_mcp_url(&self, identity: &ServiceIdentity) -> String {
        let origin = self.targets.get(&identity.id).cloned().unwrap_or_else(|| {
            Url::parse(&identity.internal_origin()).expect("validated identity")
        });
        origin.join("mcp").expect("validated origin").to_string()
    }

    pub fn discovery_configured(&self) -> bool {
        self.reader.is_some()
    }

    pub async fn lookup(&self, path: &str) -> Option<ServiceAvailability> {
        self.snapshot()
            .await
            .into_iter()
            .find(|service| service.mcp_path == path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Router,
        body::{Body, Bytes},
        routing::get,
    };
    use std::convert::Infallible;

    #[tokio::test]
    async fn chunked_probe_stops_at_limit_without_waiting_for_eof() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = Router::new()
            .route(
                "/oversized",
                get(|| async {
                    let chunks = stream::iter([
                        Ok::<_, Infallible>(Bytes::from(vec![b' '; MAX_PROBE_BYTES])),
                        Ok(Bytes::from_static(b"x")),
                    ])
                    .chain(stream::pending());
                    Body::from_stream(chunks)
                }),
            )
            .route(
                "/at-limit",
                get(|| async {
                    Body::from_stream(stream::iter([
                        Ok::<_, Infallible>(Bytes::from(vec![b' '; MAX_PROBE_BYTES / 2])),
                        Ok(Bytes::from(vec![b' '; MAX_PROBE_BYTES / 2])),
                    ]))
                }),
            );
        let task = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let client = Client::builder().no_proxy().build().unwrap();
        let result = tokio::time::timeout(Duration::from_secs(2), async {
            let response = client
                .get(format!("{base}/oversized"))
                .send()
                .await
                .unwrap();
            assert!(response.content_length().is_none());
            assert!(read_probe_body(response).await.is_none());
            let response = client.get(format!("{base}/at-limit")).send().await.unwrap();
            assert!(response.content_length().is_none());
            assert_eq!(
                read_probe_body(response).await.unwrap().len(),
                MAX_PROBE_BYTES
            );
        })
        .await;
        task.abort();
        result.expect("oversized chunked response must be rejected before EOF");
    }
}
