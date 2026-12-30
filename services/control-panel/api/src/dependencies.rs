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
    #[error("Ghidra could not save the project before closing")]
    SaveRefused,
    #[error("Ghidra project is busy or its session changed")]
    ProjectConflict,
    #[error("Ghidra rejected the edit")]
    EditRejected,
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

    async fn read_probe(mut response: reqwest::Response) -> Option<Probe> {
        if !response.status().is_success() {
            return None;
        }
        let mut bytes = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if chunk.len() <= 4096usize.saturating_sub(bytes.len()) => {
                    bytes.extend_from_slice(&chunk)
                }
                Ok(None) => break,
                _ => return None,
            }
        }
        serde_json::from_slice::<Probe>(&bytes).ok()
    }

    async fn probe(&self, identity: &ServiceIdentity) -> bool {
        let response = self
            .http
            .get(format!("{}/health/discovery", identity.internal_origin()))
            .send()
            .await;
        let Ok(response) = response else {
            return false;
        };
        Self::read_probe(response).await.is_some_and(|probe| {
            probe.ready && probe.environment == *self.environment && probe.service == *identity
        })
    }

    fn known_candidates(&self) -> BTreeMap<String, ServiceIdentity> {
        self.known
            .iter()
            .cloned()
            .map(|service| (service.id.clone(), service))
            .collect()
    }

    fn extend_candidates(
        candidates: &mut BTreeMap<String, ServiceIdentity>,
        inventory: Vec<ServiceIdentity>,
    ) {
        for service in inventory {
            if !briareus_service_catalog::is_retired_service_id(&service.id) {
                candidates.entry(service.id.clone()).or_insert(service);
            }
        }
    }

    async fn discovery_candidates(&self) -> (BTreeMap<String, ServiceIdentity>, BTreeSet<String>) {
        let mut candidates = self.known_candidates();
        let mut active = BTreeSet::new();
        if let Some(reader) = &self.reader
            && let (Ok(ready), Ok(inventory)) =
                tokio::join!(reader.active_services(), reader.inventory())
        {
            active = ready;
            Self::extend_candidates(&mut candidates, inventory);
        }
        (candidates, active)
    }

    async fn refresh_snapshot(&self) -> Vec<Availability> {
        let (candidates, active) = self.discovery_candidates().await;
        let mut availability: Vec<_> = stream::iter(candidates.into_values().take(1024))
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
        availability.sort_by(|a, b| a.identity.id.cmp(&b.identity.id));
        availability
    }

    #[cfg(any(test, feature = "local-ui-dev"))]
    fn fixture_snapshot(&self, active: &BTreeSet<String>) -> Vec<Availability> {
        self.known
            .iter()
            .cloned()
            .map(|identity| Availability {
                mcp_path: identity.mcp_path(),
                connected: active.contains(&identity.id),
                identity,
            })
            .collect()
    }

    pub async fn snapshot(&self) -> Vec<Availability> {
        #[cfg(any(test, feature = "local-ui-dev"))]
        if let Some(active) = &self.fixture {
            return self.fixture_snapshot(&*active.lock().await);
        }
        // Hold the single node-wide cache gate during reconciliation.
        let mut cache = self.cached.lock().await;
        if let Some((at, availability)) = cache.as_ref()
            && at.elapsed() < Duration::from_secs(5)
        {
            return availability.clone();
        }
        let availability = self.refresh_snapshot().await;
        *cache = Some((Instant::now(), availability.clone()));
        availability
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
    async fn invalidate_failed_session(&self, session: &Arc<Session>) {
        let mut slot = self.slot.lock().await;
        if slot
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, session))
        {
            *slot = None;
        }
    }

    async fn perform_call(
        &self,
        session: &Arc<Session>,
        request: CallToolRequestParams,
    ) -> Result<rmcp::model::CallToolResult, ProviderError> {
        match tokio::time::timeout(self.timeout, session.peer().call_tool(request)).await {
            Ok(Ok(response)) => Ok(response),
            _ => {
                // Unknown provider outcome: invalidate only this session.
                // Never retry a mutation after an ambiguous acknowledgement.
                self.invalidate_failed_session(session).await;
                Err(ProviderError::Failed)
            }
        }
    }

    fn structured_result(response: rmcp::model::CallToolResult) -> Result<Value, ProviderError> {
        if response.is_error == Some(true) {
            return Err(ProviderError::Failed);
        }
        response
            .structured_content
            .or_else(|| {
                response.content.iter().find_map(|part| {
                    part.as_text()
                        .and_then(|text| serde_json::from_str(&text.text).ok())
                })
            })
            .ok_or(ProviderError::Failed)
    }

    fn next_result_layer(value: &Value) -> Option<Value> {
        if let Some(inner) = value.get("result").or_else(|| value.get("data")) {
            return Some(inner.clone());
        }
        value
            .as_str()
            .and_then(|text| serde_json::from_str(text).ok())
    }

    fn unwrap_result(mut value: Value) -> Result<Value, ProviderError> {
        for _ in 0..8 {
            if value
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|error| !error.is_empty())
            {
                return Err(ProviderError::Failed);
            }
            let Some(inner) = Self::next_result_layer(&value) else {
                return Ok(value);
            };
            value = inner;
        }
        Err(ProviderError::Failed)
    }

    fn check_release(
        tool: &str,
        response: &rmcp::model::CallToolResult,
    ) -> Result<(), ProviderError> {
        if tool != "release_project_session" || response.is_error != Some(true) {
            return Ok(());
        }
        let Some(details) = &response.structured_content else {
            return Ok(());
        };
        if matches!(
            details["failure_category"].as_str(),
            Some("save_failed" | "read_only")
        ) {
            return Err(ProviderError::SaveRefused);
        }
        if details["error_code"] == "caller_rejected" {
            return Err(ProviderError::ProjectConflict);
        }
        Ok(())
    }

    async fn call(&self, tool: &str, args: Value) -> Result<Value, ProviderError> {
        let _permit = self
            .limit
            .try_acquire()
            .map_err(|_| ProviderError::Unavailable)?;
        let session = self.session().await?;
        let args: Map<String, Value> = args.as_object().cloned().ok_or(ProviderError::Failed)?;
        let request = CallToolRequestParams::new(tool.to_owned()).with_arguments(args);
        let response = self.perform_call(&session, request).await?;
        Self::check_release(tool, &response)?;
        if is_rejected_edit(tool, &response) {
            return Err(ProviderError::EditRejected);
        }
        Self::unwrap_result(Self::structured_result(response)?)
    }
}
const EDIT_TOOLS: &[&str] = &[
    "save_program",
    "set_comment",
    "rename_function",
    "annotate_function",
    "rename_variables",
    "create_label",
    "set_function_prototype",
    "set_variable_type",
];

fn is_rejected_edit(tool: &str, response: &rmcp::model::CallToolResult) -> bool {
    if !EDIT_TOOLS.contains(&tool) || response.is_error != Some(true) {
        return false;
    }
    let code = response
        .structured_content
        .as_ref()
        .and_then(|v| v["error_code"].as_str());
    matches!(
        code,
        Some("caller_rejected" | "engine_rejected" | "invalid_argument")
    )
}

#[derive(Clone)]
pub struct Hands {
    directory: Directory,
    server: Backend,
    ghidra: Backend,
    pub(crate) ghidra_admin: reqwest::Url,
    #[cfg(feature = "local-ui-dev")]
    local_ghidra_token: Option<crate::identity::ServiceToken>,
    browser: Backend,
}
impl Hands {
    // A cold JVM can spend several seconds loading the first program. The
    // isolated editor acceptance client exercises the same timeout as production.
    const GHIDRA_TIMEOUT: u64 = 180;

    pub fn new(directory: Directory) -> anyhow::Result<Self> {
        Ok(Self {
            directory,
            server: Backend::new("http://server-mcp-hand:8000/mcp", 30)?,
            ghidra: Backend::new("http://ghidra-mcp-hand:8000/mcp", Self::GHIDRA_TIMEOUT)?,
            ghidra_admin: reqwest::Url::parse("http://ghidra-mcp-hand:8000/internal/ghidra/v1/")?,
            #[cfg(feature = "local-ui-dev")]
            local_ghidra_token: None,
            browser: Backend::new("http://playwright-mcp-hand:8000/mcp", 30)?,
        })
    }
    #[cfg(any(test, feature = "local-ui-dev"))]
    pub(crate) fn fixture(directory: Directory, url: &str) -> Self {
        Self {
            directory,
            server: Backend::new(url, 5).unwrap(),
            ghidra: Backend::new(url, Self::GHIDRA_TIMEOUT).unwrap(),
            ghidra_admin: reqwest::Url::parse(url)
                .unwrap()
                .join("/internal/ghidra/v1/")
                .unwrap(),
            #[cfg(feature = "local-ui-dev")]
            local_ghidra_token: None,
            browser: Backend::new(url, 5).unwrap(),
        }
    }

    #[cfg(feature = "local-ui-dev")]
    pub(crate) fn use_local_ghidra(
        &mut self,
        port: std::num::NonZeroU16,
        token: &str,
    ) -> anyhow::Result<()> {
        self.local_ghidra_token = Some(crate::identity::ServiceToken::new(token)?);
        let origin = format!("http://127.0.0.1:{port}");
        self.ghidra = Backend::new(&format!("{origin}/mcp"), Self::GHIDRA_TIMEOUT)?;
        self.ghidra_admin = reqwest::Url::parse(&format!("{origin}/internal/ghidra/v1/"))?;
        Ok(())
    }

    pub(crate) fn ghidra_token<'a>(
        &'a self,
        default: &'a crate::identity::ServiceToken,
    ) -> &'a crate::identity::ServiceToken {
        #[cfg(feature = "local-ui-dev")]
        if let Some(local) = &self.local_ghidra_token {
            return local;
        }
        default
    }

    /// Only catalogued, currently connected Hands may receive private guidance calls.
    pub async fn guidance_origin(&self, id: &str) -> Option<String> {
        let identity = self.directory.known.iter().find(|entry| entry.id == id)?;
        if !self.directory.connected(id).await {
            return None;
        }
        Some(identity.internal_origin())
    }

    pub async fn connected(&self, id: &str) -> bool {
        self.directory.connected(id).await
    }
    /// Terminal and Ghidra job tools share names but use different wire contracts.
    pub async fn call(&self, id: &str, tool: &str, args: Value) -> Result<Value, ProviderError> {
        let (backend, guard) = match id {
            "server" => (&self.server, "server"),
            "ghidra" => (&self.ghidra, "ghidra"),
            "browser" => (&self.browser, "playwright"),
            _ => return Err(ProviderError::Unavailable),
        };
        if !self.directory.connected(guard).await {
            return Err(ProviderError::Unavailable);
        }
        let result = backend.call(tool, args).await?;
        if !matches!((id, tool), ("ghidra", "job_list" | "job_cancel"))
            && let Some(contract) = crate::wire::tool_contract(tool)
            && !crate::wire::valid(contract, &result)
        {
            return Err(ProviderError::Failed);
        }
        Ok(result)
    }
}
