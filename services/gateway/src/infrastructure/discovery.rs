//! Gateway-owned dynamic Valkey and private HTTP discovery. No caller authorization here.
//! Discovery is never a substitute for JWT issuer/audience/node-role verification.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};

use crate::config::DirectoryConfig;
use briareus_service_discovery_rs::{DiscoveryReader, ServiceIdentity};
use reqwest::{Client, redirect::Policy};
use serde::Deserialize;
use tokio::sync::{Mutex, OnceCell, Semaphore};
use url::Url;

const SNAPSHOT_TTL: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_PROBE_BYTES: usize = 4096;
const MAX_CONCURRENT_PROBES: usize = 12;

/// Bounded, credential-free reason for a known Hand's unavailable state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DiscoveryFailure {
    RegistryUnavailable,
    LeaseMissing,
    ProbeConnect,
    ProbeTimeout,
    ProbeTransport,
    ProbeHttp,
    ProbeInvalidResponse,
    IdentityMismatch,
    NotReady,
    SnapshotExpired,
    ProbeUnavailable,
}

impl DiscoveryFailure {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::RegistryUnavailable => "discovery_registry_unavailable",
            Self::LeaseMissing => "discovery_lease_missing",
            Self::ProbeConnect => "discovery_probe_connect",
            Self::ProbeTimeout => "discovery_probe_timeout",
            Self::ProbeTransport => "discovery_probe_transport",
            Self::ProbeHttp => "discovery_probe_http",
            Self::ProbeInvalidResponse => "discovery_probe_invalid_response",
            Self::IdentityMismatch => "discovery_identity_mismatch",
            Self::NotReady => "discovery_not_ready",
            Self::SnapshotExpired => "discovery_snapshot_expired",
            Self::ProbeUnavailable => "discovery_probe_unavailable",
        }
    }

    fn from_request(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::ProbeTimeout
        } else if error.is_connect() {
            Self::ProbeConnect
        } else {
            Self::ProbeTransport
        }
    }
}

/// Enforce the limit while reading, including chunked responses without a
/// declared length. Never accumulate an oversized readiness body.
async fn read_probe_body(mut reply: reqwest::Response) -> Result<Vec<u8>, DiscoveryFailure> {
    if !reply.status().is_success() {
        return Err(DiscoveryFailure::ProbeHttp);
    }
    if reply
        .content_length()
        .is_some_and(|bytes| bytes > MAX_PROBE_BYTES as u64)
    {
        return Err(DiscoveryFailure::ProbeInvalidResponse);
    }
    let mut body = Vec::new();
    while let Some(chunk) = reply
        .chunk()
        .await
        .map_err(DiscoveryFailure::from_request)?
    {
        if chunk.len() > MAX_PROBE_BYTES - body.len() {
            return Err(DiscoveryFailure::ProbeInvalidResponse);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Clone, Debug)]
pub(crate) struct ServiceAvailability {
    pub(crate) identity: ServiceIdentity,
    pub(crate) failure: Option<DiscoveryFailure>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProbeHealth {
    service: ServiceIdentity,
    environment: String,
    ready: bool,
}

struct Candidate {
    identity: ServiceIdentity,
    leased: bool,
    ready: OnceCell<Result<(), DiscoveryFailure>>,
}

struct CachedSnapshot {
    valid_until: Instant,
    registry_available: bool,
    services: BTreeMap<String, Candidate>,
}

#[derive(Clone)]
pub struct GatewayDirectory {
    known: Arc<Vec<ServiceIdentity>>,
    reader: Option<DiscoveryReader>,
    environment: String,
    http: Client,
    targets: Arc<BTreeMap<String, Url>>,
    // Only membership refresh holds the global lock. A readiness probe belongs
    // to the requested Hand and never blocks another Hand's lookup.
    snapshot: Arc<Mutex<Option<Arc<CachedSnapshot>>>>,
    probes: Arc<Semaphore>,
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
            probes: Arc::new(Semaphore::new(MAX_CONCURRENT_PROBES)),
        })
    }

    async fn probe(&self, identity: &ServiceIdentity) -> Result<(), DiscoveryFailure> {
        let _permit = self
            .probes
            .acquire()
            .await
            .map_err(|_| DiscoveryFailure::ProbeUnavailable)?;
        let url = self.targets.get(&identity.id).cloned().unwrap_or_else(|| {
            Url::parse(&identity.internal_origin()).expect("trusted service origin")
        });
        let path = url
            .join("health/discovery")
            .map_err(|_| DiscoveryFailure::ProbeInvalidResponse)?;
        let reply = self
            .http
            .get(path)
            .send()
            .await
            .map_err(DiscoveryFailure::from_request)?;
        // A private readiness response is not a public authorization proof.
        let body = read_probe_body(reply).await?;
        let health: ProbeHealth =
            serde_json::from_slice(&body).map_err(|_| DiscoveryFailure::ProbeInvalidResponse)?;
        if health.environment != self.environment || health.service != *identity {
            return Err(DiscoveryFailure::IdentityMismatch);
        }
        if !health.ready {
            return Err(DiscoveryFailure::NotReady);
        }
        Ok(())
    }

    async fn snapshot(&self) -> Arc<CachedSnapshot> {
        let mut cache = self.snapshot.lock().await;
        if let Some(snapshot) = cache.as_ref()
            && snapshot.valid_until > Instant::now()
        {
            return snapshot.clone();
        }
        let mut candidates = BTreeMap::<String, ServiceIdentity>::new();
        for service in self.known.iter() {
            candidates.insert(service.id.clone(), service.clone());
        }
        let (active, registry_available) = if let Some(reader) = &self.reader {
            let (registered, inventory) =
                tokio::join!(reader.active_services(), reader.inventory());
            if let (Ok(active), Ok(inventory)) = (registered, inventory) {
                for service in inventory {
                    if briareus_service_catalog::is_retired_service_id(&service.id) {
                        continue;
                    }
                    // Match Control Panel: stale inventory must not override a canonical route.
                    candidates.entry(service.id.clone()).or_insert(service);
                }
                (active, true)
            } else {
                (BTreeSet::new(), false) // No stale availability on Valkey failure.
            }
        } else {
            (BTreeSet::new(), false)
        };
        let services = candidates
            .into_values()
            .take(1024)
            .map(|identity| {
                (
                    identity.mcp_path(),
                    Candidate {
                        leased: active.contains(&identity.id),
                        identity,
                        ready: OnceCell::new(),
                    },
                )
            })
            .collect();
        let snapshot = Arc::new(CachedSnapshot {
            valid_until: Instant::now() + SNAPSHOT_TTL,
            registry_available,
            services,
        });
        *cache = Some(snapshot.clone());
        snapshot
    }

    /// Public resource metadata describes a registered identity, not readiness.
    /// Never probe a Hand merely to answer OAuth resource discovery.
    pub async fn lookup_identity(&self, path: &str) -> Option<ServiceIdentity> {
        self.snapshot()
            .await
            .services
            .get(path)
            .map(|service| service.identity.clone())
    }

    pub fn backend_mcp_url(&self, identity: &ServiceIdentity) -> String {
        let origin = self.targets.get(&identity.id).cloned().unwrap_or_else(|| {
            Url::parse(&identity.internal_origin()).expect("validated identity")
        });
        origin.join("mcp").expect("validated origin").to_string()
    }

    pub async fn lookup(&self, path: &str) -> Option<ServiceAvailability> {
        let snapshot = self.snapshot().await;
        let candidate = snapshot.services.get(path)?;
        let failure = if self.reader.is_none() {
            None // Preserve the explicitly unconfigured local fixture contract.
        } else if !snapshot.registry_available {
            Some(DiscoveryFailure::RegistryUnavailable)
        } else if !candidate.leased {
            Some(DiscoveryFailure::LeaseMissing)
        } else {
            match *candidate
                .ready
                .get_or_init(|| self.probe(&candidate.identity))
                .await
            {
                Err(failure) => Some(failure),
                Ok(()) if snapshot.valid_until <= Instant::now() => {
                    Some(DiscoveryFailure::SnapshotExpired)
                }
                Ok(()) => None,
            }
        };
        Some(ServiceAvailability {
            identity: candidate.identity.clone(),
            failure,
        })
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
    use futures_util::{StreamExt, stream};
    use std::convert::Infallible;

    #[tokio::test]
    async fn known_routes_fail_closed_without_a_live_registry() {
        let port = {
            let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            socket.local_addr().unwrap().port()
        };
        let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
        let directory = GatewayDirectory::new(
            vec![identity.clone()],
            DirectoryConfig {
                environment: "test".into(),
                discovery: Some(briareus_service_discovery_rs::DiscoveryConfig {
                    enabled: true,
                    valkey_url: format!("redis://127.0.0.1:{port}/0"),
                    username: "default".into(),
                    password: "fixture".into(),
                    namespace: "briareus:v1".into(),
                    environment: "test".into(),
                }),
                targets: BTreeMap::new(),
            },
        )
        .unwrap();
        assert_eq!(
            directory.lookup_identity("/svc/github/mcp").await.unwrap(),
            identity
        );
        assert_eq!(
            directory.backend_mcp_url(&identity),
            "http://github-mcp-hand:8000/mcp"
        );
        let available =
            tokio::time::timeout(Duration::from_secs(6), directory.lookup("/svc/github/mcp"))
                .await
                .expect("registry outage must be bounded")
                .unwrap();
        assert_eq!(
            available.failure,
            Some(DiscoveryFailure::RegistryUnavailable)
        );
        assert!(directory.lookup("/svc/unknown/mcp").await.is_none());
    }

    #[tokio::test]
    async fn private_probe_cannot_substitute_another_service_identity() {
        let identity = ServiceIdentity::new("github", "GitHub", "svc").unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let provider = Router::new().route(
            "/health/discovery",
            get(|| async {
                axum::Json(serde_json::json!({
                    "service":{"id":"gitlab","name":"GitLab","group":"svc"},
                    "environment":"test","ready":true
                }))
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
        let directory = GatewayDirectory::new(
            vec![identity.clone()],
            DirectoryConfig {
                environment: "test".into(),
                discovery: None,
                targets: BTreeMap::from([("github".into(), Url::parse(&origin).unwrap())]),
            },
        )
        .unwrap();
        assert_eq!(
            directory.probe(&identity).await,
            Err(DiscoveryFailure::IdentityMismatch)
        );
        task.abort();
    }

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
            assert_eq!(
                read_probe_body(response).await,
                Err(DiscoveryFailure::ProbeInvalidResponse)
            );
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
