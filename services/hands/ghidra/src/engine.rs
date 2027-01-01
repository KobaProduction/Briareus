//! Direct HTTP contract of the Ghidra engine. No Python MCP transport.
mod operations;
mod statistics;
use std::{collections::BTreeMap, time::Duration};

use reqwest::{Client, Method, Url, header};
use serde::Deserialize;
use serde_json::{Map, Value};
use thiserror::Error;

const MAX_RESPONSE: usize = 32 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("Queue: {}", .0.replace('_', " "))]
    Queue(&'static str),
    #[error("Invalid engine configuration")]
    Configuration,
    #[error("Invalid native endpoint or arguments: {0}")]
    Invalid(&'static str),
    #[error("Engine rejected the operation: {0}")]
    Rejected(String),
    #[error("Engine rejected the operation: {0}")]
    CallerRejected(String),
    #[error("Engine request outcome unknown; the request was not replayed")]
    OutcomeUnknown,
    #[error("{0}")]
    TransferIncomplete(String),
    #[error("Invalid engine response")]
    InvalidResponse,
}

impl EngineError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Queue(code) => code,
            Self::Invalid(_) => "invalid_argument",
            Self::CallerRejected(_) => "caller_rejected",
            Self::Rejected(_) => "engine_rejected",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::TransferIncomplete(_) => "transfer_incomplete",
            Self::Configuration => "configuration",
            Self::InvalidResponse => "invalid_response",
        }
    }
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            Self::Queue("queue_full" | "queue_timeout" | "shutting_down")
        )
    }
}

#[derive(Clone)]
pub struct Engine {
    origin: Url,
    http: Client,
    fence: Option<std::sync::Arc<crate::worker_fence::WorkerFence>>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct NativeSchema {
    pub tools: Vec<NativeTool>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct NativeTool {
    pub path: String,
    pub method: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub params: Vec<NativeParam>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct NativeParam {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub source: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub allow_empty: bool,
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub description: String,
}

pub type Arguments = Map<String, Value>;

fn valid_endpoint(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 256
        && path[1..].split('/').all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
}

fn allowed_origin(origin: &Url, token: &str, hosts: &[String]) -> bool {
    let Some(host) = origin.host_str() else {
        return false;
    };
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1");
    matches!(origin.scheme(), "http" | "https")
        && origin.username().is_empty()
        && origin.password().is_none()
        && origin.query().is_none()
        && origin.fragment().is_none()
        && origin.path() == "/"
        && (loopback || hosts.iter().any(|entry| entry.eq_ignore_ascii_case(host)))
        && (loopback || !token.is_empty())
}

fn engine_origin(url: &str, token: &str, hosts: &[String]) -> Result<Url, EngineError> {
    let origin = Url::parse(url.trim()).map_err(|_| EngineError::Configuration)?;
    if !allowed_origin(&origin, token, hosts) {
        return Err(EngineError::Configuration);
    }
    Ok(origin)
}

fn auth_headers(token: &str) -> Result<header::HeaderMap, EngineError> {
    let mut headers = header::HeaderMap::new();
    if !token.is_empty() {
        let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| EngineError::Configuration)?;
        auth.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, auth);
    }
    Ok(headers)
}

fn http_client(token: &str) -> Result<Client, EngineError> {
    Client::builder()
        .default_headers(auth_headers(token)?)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| EngineError::Configuration)
}
// A single request owns its endpoint, arguments and timeout; no transport
// failure causes an implicit replay of an arbitrary native mutation.
pub struct NativeCall<'a> {
    pub method: Method,
    pub path: &'a str,
    pub query: &'a BTreeMap<String, String>,
    pub body: Option<&'a Arguments>,
    pub timeout: Duration,
}

impl<'a> NativeCall<'a> {
    pub fn get(path: &'a str, query: &'a BTreeMap<String, String>, timeout: Duration) -> Self {
        Self {
            method: Method::GET,
            path,
            query,
            body: None,
            timeout,
        }
    }

    fn validate(&self) -> Result<(), EngineError> {
        if !valid_endpoint(self.path)
            || !(self.method == Method::GET || self.method == Method::POST)
        {
            return Err(EngineError::Invalid("endpoint"));
        }
        Ok(())
    }
}

async fn response_bytes(response: &mut reqwest::Response) -> Result<Vec<u8>, EngineError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| EngineError::OutcomeUnknown)?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE {
            return Err(EngineError::OutcomeUnknown);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn bounded_native_response(mut response: reqwest::Response) -> Result<Value, EngineError> {
    // An HTTP failure can follow a completed mutation; never retry it.
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|size| size > MAX_RESPONSE as u64)
    {
        return Err(EngineError::OutcomeUnknown);
    }
    let bytes = response_bytes(&mut response).await?;
    let text = String::from_utf8(bytes).map_err(|_| EngineError::OutcomeUnknown)?;
    Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

impl Engine {
    pub fn new(url: &str, token: &str, trusted_hosts: &[String]) -> Result<Self, EngineError> {
        let origin = engine_origin(url, token, trusted_hosts)?;
        let http = http_client(token)?;
        Ok(Self {
            origin,
            http,
            fence: None,
        })
    }

    pub fn with_worker_fence(
        mut self,
        supervisor: crate::supervisor::Supervisor,
        index: usize,
    ) -> Result<Self, EngineError> {
        self.fence = Some(crate::worker_fence::WorkerFence::open(
            supervisor,
            index,
            self.origin.as_str(),
        )?);
        Ok(self)
    }

    pub(crate) fn bind_project(&self, id: Option<&str>) {
        if let Some(fence) = &self.fence {
            fence.bind_project(id);
        }
    }

    /// Read-only startup classification; does not clear or replay the journal.
    pub fn pending_diagnostic(&self) -> Result<Option<Value>, EngineError> {
        match &self.fence {
            Some(fence) => fence.pending_diagnostic(),
            None => Ok(None),
        }
    }

    pub fn has_pending_operation(&self) -> Result<bool, EngineError> {
        self.fence
            .as_ref()
            .map_or(Ok(false), |fence| fence.has_pending_operation())
    }

    pub fn ensure_worker_ready(&self) -> Result<(), EngineError> {
        if let Some(fence) = &self.fence {
            fence.ensure_ready()?;
        }
        Ok(())
    }

    pub(crate) fn prepare_control(
        &self,
        action: &str,
        heap: Option<u32>,
        before: Option<u32>,
    ) -> Result<bool, EngineError> {
        match &self.fence {
            Some(fence) => fence.prepare_control(action, heap, before),
            None => Ok(true),
        }
    }

    pub(crate) fn complete_control(&self, pid: Option<u32>) -> Result<(), EngineError> {
        if let Some(fence) = &self.fence {
            fence.complete_control(pid)?;
        }
        Ok(())
    }

    pub(crate) fn worker_fence(&self) -> Option<&crate::worker_fence::WorkerFence> {
        self.fence.as_deref()
    }
    pub(crate) fn has_worker_fence(&self) -> bool {
        self.fence.is_some()
    }

    /// The caller holds an unassigned idle slot exclusively. These three
    /// fixed GET endpoints only inspect session/storage/inventory. A failed
    /// probe cannot leave a mutation running and must not create a durable
    /// dispatch marker. All other requests retain ordinary fencing.
    pub(crate) async fn idle_inventory(
        &self,
        query: &BTreeMap<String, String>,
        storage: Option<&crate::project_storage::ProjectStorage>,
        timeout: Duration,
    ) -> Result<Option<Vec<crate::projects::Project>>, EngineError> {
        let fence = self.fence.as_ref().ok_or(EngineError::Configuration)?;
        let pid = fence.idle_probe_pid()?;
        if !self.idle_without_project(timeout).await? {
            return Ok(None);
        }
        self.verify_idle_storage(storage, timeout).await?;
        let records = self.idle_projects(query, timeout).await?;
        fence.confirm_idle_probe(pid)?;
        Ok(Some(records))
    }

    async fn idle_without_project(&self, timeout: Duration) -> Result<bool, EngineError> {
        let info = self
            .request_unfenced(NativeCall::get(
                "/get_project_info",
                &BTreeMap::new(),
                timeout,
            ))
            .await?;
        match info.get("has_project").and_then(Value::as_bool) {
            Some(false) => Ok(true),
            Some(true) => Ok(false),
            None => Err(EngineError::InvalidResponse),
        }
    }

    async fn verify_idle_storage(
        &self,
        storage: Option<&crate::project_storage::ProjectStorage>,
        timeout: Duration,
    ) -> Result<(), EngineError> {
        let Some(storage) = storage else {
            return Ok(());
        };
        let info = self
            .request_unfenced(NativeCall::get(
                "/get_storage_info",
                &BTreeMap::new(),
                timeout,
            ))
            .await?;
        storage.matches_engine(&info)
    }

    async fn idle_projects(
        &self,
        query: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<Vec<crate::projects::Project>, EngineError> {
        let value = self
            .request_unfenced(NativeCall::get("/list_projects", query, timeout))
            .await?;
        let records = value.get("projects").cloned().unwrap_or(value);
        let records: Vec<crate::projects::Project> =
            serde_json::from_value(records).map_err(|_| EngineError::InvalidResponse)?;
        for project in &records {
            project.id()?;
        }
        Ok(records)
    }

    pub(crate) async fn recovery_idle(&self, timeout: Duration) -> bool {
        self.request_unfenced(NativeCall::get(
            "/get_project_info",
            &BTreeMap::new(),
            timeout,
        ))
        .await
        .is_ok_and(|value| value["has_project"] == false)
    }

    pub async fn recover_offline(&self, timeout: Duration) -> Result<Value, EngineError> {
        self.fence
            .as_ref()
            .ok_or(EngineError::Configuration)?
            .recover_offline(self, timeout)
            .await
    }

    pub fn same_origin(&self, other: &Self) -> bool {
        self.origin == other.origin
    }

    pub(crate) fn origin(&self) -> &Url {
        &self.origin
    }

    pub async fn request(&self, call: NativeCall<'_>) -> Result<Value, EngineError> {
        let value = self.request_value(call).await?;
        if let Some(error) = value.get("error").and_then(Value::as_str) {
            return Err(EngineError::Rejected(error.to_owned()));
        }
        if value.get("success") == Some(&Value::Bool(false)) {
            return Err(EngineError::Rejected("Native operation failed".into()));
        }
        Ok(value)
    }

    pub(crate) async fn request_value(&self, call: NativeCall<'_>) -> Result<Value, EngineError> {
        self.tracked_request(call, uuid::Uuid::new_v4(), None).await
    }

    fn begin_fenced_request(
        &self,
        method: &Method,
        path: &str,
        id: uuid::Uuid,
    ) -> Result<Option<u32>, EngineError> {
        self.fence
            .as_ref()
            .map(|fence| {
                fence
                    .begin(method.as_str(), path, id)
                    .map_err(|_| EngineError::OutcomeUnknown)
            })
            .transpose()
    }

    fn complete_fenced_request(&self, pid: Option<u32>) -> Result<(), EngineError> {
        if let (Some(fence), Some(pid)) = (&self.fence, pid) {
            fence.finish(pid).map_err(|_| EngineError::OutcomeUnknown)?;
        }
        Ok(())
    }

    fn native_request(&self, call: NativeCall<'_>) -> Result<reqwest::RequestBuilder, EngineError> {
        call.validate()?;
        let mut url = self.origin.clone();
        url.set_path(call.path);
        if !call.query.is_empty() {
            url.query_pairs_mut().extend_pairs(call.query);
        }
        let mut request = self.http.request(call.method, url).timeout(call.timeout);
        if let Some(parent) = briareus_hand_core::Telemetry::traceparent("ghidra") {
            request = request.header("traceparent", parent);
        }
        if let Some(body) = call.body {
            request = request.json(body);
        }
        Ok(request)
    }

    async fn request_unfenced(&self, call: NativeCall<'_>) -> Result<Value, EngineError> {
        let response = self
            .native_request(call)?
            .send()
            .await
            .map_err(|_| EngineError::OutcomeUnknown)?;
        bounded_native_response(response).await
    }

    /// Metadata-only probe. The fixed schema endpoint cannot mutate a
    /// program. Discovery must not occupy or clear a durable operation fence.
    pub async fn probe_schema(&self) -> Result<NativeSchema, EngineError> {
        let response = self
            .request_unfenced(NativeCall::get(
                "/mcp/schema",
                &BTreeMap::new(),
                Duration::from_secs(5),
            ))
            .await?;
        serde_json::from_value(response).map_err(|_| EngineError::InvalidResponse)
    }

    pub async fn schema(&self) -> Result<NativeSchema, EngineError> {
        let response = self
            .request(NativeCall::get(
                "/mcp/schema",
                &BTreeMap::new(),
                Duration::from_secs(30),
            ))
            .await?;
        serde_json::from_value(response).map_err(|_| EngineError::InvalidResponse)
    }
}

#[cfg(test)]
mod transport_contract_tests {
    use super::*;

    #[test]
    fn native_origin_rejects_untrusted_remote_and_embedded_authority() {
        let trusted = vec!["native.example".to_owned()];
        assert!(engine_origin("https://native.example/", "secret", &trusted).is_ok());
        assert!(engine_origin("https://native.example/", "", &trusted).is_err());
        assert!(engine_origin("https://other.example/", "secret", &trusted).is_err());
        assert!(engine_origin("https://user:pass@native.example/", "secret", &trusted).is_err());
        assert!(engine_origin("https://native.example/mcp", "secret", &trusted).is_err());
        assert!(engine_origin("http://127.0.0.1:8089/", "", &[]).is_ok());
    }

    #[test]
    fn native_request_rejects_mutation_verbs_outside_direct_contract() {
        let query = BTreeMap::new();
        let mut call = NativeCall::get("/get_project_info", &query, Duration::from_secs(5));
        assert!(call.validate().is_ok());
        call.method = Method::PUT;
        assert!(call.validate().is_err());
        call.method = Method::POST;
        call.path = "/../mutate";
        assert!(call.validate().is_err());
    }
}
