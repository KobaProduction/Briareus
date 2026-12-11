//! Private provider discovery and MCP transport. The API does not own provider state.
use briareus_service_discovery_rs::{DiscoveryConfig, DiscoveryReader, ServiceIdentity};
use futures_util::{StreamExt, stream};
use rmcp::{
    ServiceExt,
    model::CallToolRequestParams,
    service::{RoleClient, RunningService},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::sync::{Mutex, Semaphore};

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("service unavailable")]
    Unavailable,
    #[error("provider request failed")]
    Failed,
}
#[derive(Clone, Debug, Serialize)]
pub struct Availability {
    #[serde(flatten)]
    pub identity: ServiceIdentity,
    pub mcp_path: String,
    pub connected: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    service: ServiceIdentity,
    environment: String,
    ready: bool,
}

type CachedAvailability = Option<(Instant, Vec<Availability>)>;

#[derive(Clone)]
pub struct Directory {
    known: Arc<Vec<ServiceIdentity>>,
    reader: Option<DiscoveryReader>,
    environment: Arc<str>,
    http: reqwest::Client,
    cached: Arc<Mutex<CachedAvailability>>,
    #[cfg(any(test, feature = "local-ui-dev"))]
    fixture: Option<Arc<Mutex<BTreeSet<String>>>>,
}
impl Directory {
    pub fn new(config: DiscoveryConfig) -> anyhow::Result<Self> {
        Ok(Self {
            known: Arc::new(briareus_service_catalog::builtin_services()?),
            reader: if config.enabled {
                Some(DiscoveryReader::new(&config)?)
            } else {
                None
            },
            environment: config.environment.into(),
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_millis(750))
                .build()?,
            cached: Arc::new(Mutex::new(None)),
            #[cfg(any(test, feature = "local-ui-dev"))]
            fixture: None,
        })
    }
    #[cfg(any(test, feature = "local-ui-dev"))]
    pub(crate) fn fixture(active: Arc<Mutex<BTreeSet<String>>>) -> Self {
        let config = DiscoveryConfig {
            enabled: false,
            valkey_url: "redis://localhost:6379/0".into(),
            username: "fixture".into(),
            password: "fixture".into(),
            namespace: "fixture".into(),
            environment: "fixture".into(),
        };
        let mut directory = Self::new(config).unwrap();
        directory.fixture = Some(active);
        directory
    }

    async fn probe(&self, id: &ServiceIdentity) -> bool {
        let Ok(mut r) = self
            .http
            .get(format!("{}/health/discovery", id.internal_origin()))
            .send()
            .await
        else {
            return false;
        };
        if !r.status().is_success() {
            return false;
        }
        let mut b = Vec::new();
        loop {
            match r.chunk().await {
                Ok(Some(c)) if b.len() + c.len() <= 4096 => b.extend_from_slice(&c),
                Ok(None) => break,
                _ => return false,
            }
        }
        serde_json::from_slice::<Probe>(&b)
            .is_ok_and(|p| p.ready && p.environment == *self.environment && p.service == *id)
    }
    pub async fn snapshot(&self) -> Vec<Availability> {
        #[cfg(any(test, feature = "local-ui-dev"))]
        if let Some(active) = &self.fixture {
            let active = active.lock().await;
            return self
                .known
                .iter()
                .cloned()
                .map(|identity| Availability {
                    mcp_path: identity.mcp_path(),
                    connected: active.contains(&identity.id),
                    identity,
                })
                .collect();
        }

        let mut cache = self.cached.lock().await;
        if let Some((at, v)) = cache.as_ref()
            && at.elapsed() < Duration::from_secs(5)
        {
            return v.clone();
        }
        let mut candidates: BTreeMap<_, _> = self
            .known
            .iter()
            .cloned()
            .map(|s| (s.id.clone(), s))
            .collect();
        let mut active = BTreeSet::new();
        if let Some(reader) = &self.reader
            && let (Ok(a), Ok(inventory)) =
                tokio::join!(reader.active_services(), reader.inventory())
        {
            active = a;
            for service in inventory {
                if briareus_service_catalog::is_retired_service_id(&service.id) {
                    continue;
                }
                candidates.entry(service.id.clone()).or_insert(service);
            }
        }
        let mut v: Vec<_> = stream::iter(candidates.into_values().take(1024))
            .map(|identity| async {
                let connected = active.contains(&identity.id) && self.probe(&identity).await;
                Availability {
                    mcp_path: identity.mcp_path(),
                    identity,
                    connected,
                }
            })
            .buffer_unordered(12)
            .collect()
            .await;
        v.sort_by(|a, b| a.identity.id.cmp(&b.identity.id));
        *cache = Some((Instant::now(), v.clone()));
        v
    }
    pub async fn connected(&self, id: &str) -> bool {
        self.snapshot()
            .await
            .iter()
            .any(|a| a.identity.id == id && a.connected)
    }
}
type Session = RunningService<RoleClient, ()>;
#[derive(Clone)]
struct Backend {
    url: Arc<str>,
    http: reqwest::Client,
    slot: Arc<Mutex<Option<Arc<Session>>>>,
    limit: Arc<Semaphore>,
    timeout: Duration,
}
impl Backend {
    fn new(url: &str, seconds: u64) -> anyhow::Result<Self> {
        Ok(Self {
            url: url.into(),
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .build()?,
            slot: Arc::new(Mutex::new(None)),
            limit: Arc::new(Semaphore::new(8)),
            timeout: Duration::from_secs(seconds),
        })
    }
    async fn session(&self) -> Result<Arc<Session>, ProviderError> {
        let mut slot = self.slot.lock().await;
        if let Some(s) = slot.as_ref().filter(|s| !s.is_closed()) {
            return Ok(s.clone());
        }
        let transport = StreamableHttpClientTransport::with_client(
            self.http.clone(),
            StreamableHttpClientTransportConfig::with_uri(self.url.clone())
                .max_concurrent_requests(8)
                .reinit_on_expired_session(false),
        );
        let s = tokio::time::timeout(Duration::from_secs(10), ().serve(transport))
            .await
            .map_err(|_| ProviderError::Unavailable)?
            .map_err(|_| ProviderError::Unavailable)?;
        let s = Arc::new(s);
        *slot = Some(s.clone());
        Ok(s)
    }
    async fn call(&self, tool: &str, args: Value) -> Result<Value, ProviderError> {
        let _permit = self
            .limit
            .try_acquire()
            .map_err(|_| ProviderError::Unavailable)?;
        let s = self.session().await?;
        let args: Map<String, Value> = args.as_object().cloned().ok_or(ProviderError::Failed)?;
        let request = CallToolRequestParams::new(tool.to_owned()).with_arguments(args);
        let result = tokio::time::timeout(self.timeout, s.peer().call_tool(request)).await;
        let result = match result {
            Ok(Ok(v)) => v,
            _ => {
                let mut slot = self.slot.lock().await;
                if slot.as_ref().is_some_and(|v| Arc::ptr_eq(v, &s)) {
                    *slot = None;
                }
                return Err(ProviderError::Failed);
            }
        };
        if result.is_error == Some(true) {
            return Err(ProviderError::Failed);
        }
        let mut v = result
            .structured_content
            .or_else(|| {
                result
                    .content
                    .iter()
                    .find_map(|c| c.as_text().and_then(|t| serde_json::from_str(&t.text).ok()))
            })
            .ok_or(ProviderError::Failed)?;
        for _ in 0..8 {
            if v.get("error")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                return Err(ProviderError::Failed);
            }
            if let Some(inner) = v.get("result").or_else(|| v.get("data")) {
                v = inner.clone();
                continue;
            }
            if let Some(s) = v.as_str()
                && let Ok(parsed) = serde_json::from_str(s)
            {
                v = parsed;
                continue;
            }
            return Ok(v);
        }
        Err(ProviderError::Failed)
    }
}
#[derive(Clone)]
pub struct Hands {
    directory: Directory,
    server: Backend,
    analysis_g: Backend,
    browser: Backend,
}
impl Hands {
    pub fn new(directory: Directory) -> anyhow::Result<Self> {
        Ok(Self {
            directory,
            server: Backend::new("http://server-mcp-hand:8000/mcp", 30)?,
            analysis_g: Backend::new("http://analysis-g-mcp-hand:8000/mcp", 180)?,
            browser: Backend::new("http://playwright-mcp-hand:8000/mcp", 30)?,
        })
    }
    #[cfg(any(test, feature = "local-ui-dev"))]
    pub(crate) fn fixture(directory: Directory, url: &str) -> Self {
        Self {
            directory,
            server: Backend::new(url, 5).unwrap(),
            analysis_g: Backend::new(url, 5).unwrap(),
            browser: Backend::new(url, 5).unwrap(),
        }
    }

    pub async fn connected(&self, id: &str) -> bool {
        self.directory.connected(id).await
    }
    pub async fn call(&self, id: &str, tool: &str, args: Value) -> Result<Value, ProviderError> {
        let (backend, guard) = match id {
            "server" => (&self.server, "server"),
            "analysis-g" => (&self.analysis_g, "ghidra"),
            "browser" => (&self.browser, "playwright"),
            _ => return Err(ProviderError::Unavailable),
        };
        if !self.directory.connected(guard).await {
            return Err(ProviderError::Unavailable);
        }
        let result = backend.call(tool, args).await?;
        if let Some(contract) = crate::wire::tool_contract(tool)
            && !crate::wire::valid(contract, &result)
        {
            return Err(ProviderError::Failed);
        }
        Ok(result)
    }
}
