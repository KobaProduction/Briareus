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
            Self::IdentityMismatch => "discovery_identity_mismatch",
            Self::NotReady => "discovery_not_ready",
            Self::SnapshotExpired => "discovery_snapshot_expired",
            probe => probe.probe_name(),
        }
    }

    fn probe_name(self) -> &'static str {
        match self {
            Self::ProbeConnect => "discovery_probe_connect",
            Self::ProbeTimeout => "discovery_probe_timeout",
            Self::ProbeTransport => "discovery_probe_transport",
            Self::ProbeHttp => "discovery_probe_http",
            Self::ProbeInvalidResponse => "discovery_probe_invalid_response",
            Self::ProbeUnavailable => "discovery_probe_unavailable",
            _ => unreachable!("non-probe status"),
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
fn validate_probe_headers(reply: &reqwest::Response) -> Result<(), DiscoveryFailure> {
    if !reply.status().is_success() {
        return Err(DiscoveryFailure::ProbeHttp);
    }
    if reply
        .content_length()
        .is_some_and(|bytes| bytes > MAX_PROBE_BYTES as u64)
    {
        return Err(DiscoveryFailure::ProbeInvalidResponse);
    }
    Ok(())
}

async fn read_probe_body(mut reply: reqwest::Response) -> Result<Vec<u8>, DiscoveryFailure> {
    validate_probe_headers(&reply)?;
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

impl Candidate {
    fn new(identity: ServiceIdentity, active: &BTreeSet<String>) -> Self {
        Self {
            leased: active.contains(&identity.id),
            identity,
            ready: OnceCell::new(),
        }
    }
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

fn classify_probe_outcome(
    readiness: &Result<(), DiscoveryFailure>,
    valid_until: Instant,
) -> Option<DiscoveryFailure> {
    match readiness {
        Err(failure) => Some(*failure),
        Ok(()) if valid_until <= Instant::now() => Some(DiscoveryFailure::SnapshotExpired),
        Ok(()) => None,
    }
}

fn probe_client() -> anyhow::Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .connect_timeout(PROBE_TIMEOUT)
        .timeout(PROBE_TIMEOUT)
        .pool_max_idle_per_host(8)
        .build()?)
}

impl GatewayDirectory {
    pub fn new(known: Vec<ServiceIdentity>, config: DirectoryConfig) -> anyhow::Result<Self> {
        let reader = config
            .discovery
            .as_ref()
            .map(DiscoveryReader::new)
            .transpose()?;
        Ok(Self {
            known: Arc::new(known),
            reader,
            environment: config.environment,
            http: probe_client()?,
            targets: Arc::new(config.targets),
            snapshot: Arc::new(Mutex::new(None)),
            probes: Arc::new(Semaphore::new(MAX_CONCURRENT_PROBES)),
        })
    }

    fn target_origin(&self, identity: &ServiceIdentity) -> Url {
        self.targets.get(&identity.id).cloned().unwrap_or_else(|| {
            Url::parse(&identity.internal_origin()).expect("validated service origin")
        })
    }

    fn probe_url(&self, identity: &ServiceIdentity) -> Result<Url, DiscoveryFailure> {
        self.target_origin(identity)
            .join("health/discovery")
            .map_err(|_| DiscoveryFailure::ProbeInvalidResponse)
    }

    fn validate_probe_health(
        &self,
        identity: &ServiceIdentity,
        bytes: &[u8],
    ) -> Result<(), DiscoveryFailure> {
        // Private readiness is neither public authorization nor a substitute identity.
        let health: ProbeHealth =
            serde_json::from_slice(bytes).map_err(|_| DiscoveryFailure::ProbeInvalidResponse)?;
        if health.environment != self.environment || health.service != *identity {
            return Err(DiscoveryFailure::IdentityMismatch);
        }
        if !health.ready {
            return Err(DiscoveryFailure::NotReady);
        }
        Ok(())
    }

    async fn probe(&self, identity: &ServiceIdentity) -> Result<(), DiscoveryFailure> {
        let _permit = self
            .probes
            .acquire()
            .await
            .map_err(|_| DiscoveryFailure::ProbeUnavailable)?;
        let reply = self
            .http
            .get(self.probe_url(identity)?)
            .send()
            .await
            .map_err(DiscoveryFailure::from_request)?;
        let body = read_probe_body(reply).await?;
        self.validate_probe_health(identity, &body)
    }

    fn known_candidates(&self) -> BTreeMap<String, ServiceIdentity> {
        self.known
            .iter()
            .map(|service| (service.id.clone(), service.clone()))
            .collect()
    }

    async fn registry_candidates(
        &self,
        candidates: &mut BTreeMap<String, ServiceIdentity>,
    ) -> (BTreeSet<String>, bool) {
        let Some(reader) = &self.reader else {
            return (BTreeSet::new(), false);
        };
        let Ok((active, inventory)) = reader.live_snapshot().await else {
            return (BTreeSet::new(), false); // A Valkey failure cannot retain stale leases.
        };
        briareus_service_catalog::extend_live(candidates, inventory, &active);
        (active, true)
    }

    fn build_snapshot(
        candidates: BTreeMap<String, ServiceIdentity>,
        active: &BTreeSet<String>,
        registry_available: bool,
    ) -> Arc<CachedSnapshot> {
        let services = candidates
            .into_values()
            .take(briareus_service_catalog::MAX_ROUTES)
            .map(|identity| (identity.mcp_path(), Candidate::new(identity, active)))
            .collect();
        Arc::new(CachedSnapshot {
            valid_until: Instant::now() + SNAPSHOT_TTL,
            registry_available,
            services,
        })
    }

    async fn snapshot(&self) -> Arc<CachedSnapshot> {
        let mut cache = self.snapshot.lock().await;
        if let Some(snapshot) = cache.as_ref()
            && snapshot.valid_until > Instant::now()
        {
            return snapshot.clone();
        }
        let mut candidates = self.known_candidates();
        let (active, available) = self.registry_candidates(&mut candidates).await;
        let snapshot = Self::build_snapshot(candidates, &active, available);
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
        self.target_origin(identity)
            .join("mcp")
            .expect("validated origin")
            .to_string()
    }

    async fn lookup_failure(
        &self,
        snapshot: &CachedSnapshot,
        candidate: &Candidate,
    ) -> Option<DiscoveryFailure> {
        self.reader.as_ref()?; // Explicitly unconfigured local fixture.
        if !snapshot.registry_available {
            return Some(DiscoveryFailure::RegistryUnavailable);
        }
        if !candidate.leased {
            return Some(DiscoveryFailure::LeaseMissing);
        }
        let readiness = candidate
            .ready
            .get_or_init(|| self.probe(&candidate.identity))
            .await;
        classify_probe_outcome(readiness, snapshot.valid_until)
    }

    pub async fn lookup(&self, path: &str) -> Option<ServiceAvailability> {
        let snapshot = self.snapshot().await;
        let candidate = snapshot.services.get(path)?;
        let failure = self.lookup_failure(&snapshot, candidate).await;
        Some(ServiceAvailability {
            identity: candidate.identity.clone(),
            failure,
        })
    }
}

#[cfg(test)]
#[path = "../../test_support/discovery.rs"]
mod tests;
