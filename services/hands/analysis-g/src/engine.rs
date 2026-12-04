//! Direct HTTP contract of the Ghidra engine. No Python MCP transport.
use std::{collections::BTreeMap, time::Duration};

use reqwest::{Client, Method, Url, header};
use serde::Deserialize;
use serde_json::{Map, Value};
use thiserror::Error;

const MAX_RESPONSE: usize = 32 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("Invalid engine configuration")]
    Configuration,
    #[error("Invalid native endpoint or arguments: {0}")]
    Invalid(&'static str),
    #[error("Engine rejected the operation: {0}")]
    Rejected(String),
    #[error("Engine request outcome unknown; the request was not replayed")]
    OutcomeUnknown,
    #[error("{0}")]
    TransferIncomplete(String),
    #[error("Invalid engine response")]
    InvalidResponse,
}

#[derive(Clone)]
pub struct Engine {
    origin: Url,
    http: Client,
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

impl Engine {
    pub fn new(url: &str, token: &str, trusted_hosts: &[String]) -> Result<Self, EngineError> {
        let origin = Url::parse(url.trim()).map_err(|_| EngineError::Configuration)?;
        let host = origin.host_str().ok_or(EngineError::Configuration)?;
        let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1");
        if !matches!(origin.scheme(), "http" | "https")
            || !origin.username().is_empty()
            || origin.password().is_some()
            || origin.query().is_some()
            || origin.fragment().is_some()
            || origin.path() != "/"
            || !(loopback
                || trusted_hosts
                    .iter()
                    .any(|entry| entry.eq_ignore_ascii_case(host)))
            || (!loopback && token.is_empty())
        {
            return Err(EngineError::Configuration);
        }
        let mut headers = header::HeaderMap::new();
        if !token.is_empty() {
            let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| EngineError::Configuration)?;
            auth.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, auth);
        }
        let http = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| EngineError::Configuration)?;
        Ok(Self { origin, http })
    }

    pub(crate) fn origin(&self) -> &Url {
        &self.origin
    }

    pub async fn request(
        &self,
        method: Method,
        path: &str,
        query: &BTreeMap<String, String>,
        body: Option<&Arguments>,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        let value = self
            .request_value(method, path, query, body, timeout)
            .await?;
        if let Some(error) = value.get("error").and_then(Value::as_str) {
            return Err(EngineError::Rejected(error.to_owned()));
        }
        if value.get("success") == Some(&Value::Bool(false)) {
            return Err(EngineError::Rejected("Native operation failed".into()));
        }
        Ok(value)
    }

    pub(crate) async fn request_value(
        &self,
        method: Method,
        path: &str,
        query: &BTreeMap<String, String>,
        body: Option<&Arguments>,
        timeout: Duration,
    ) -> Result<Value, EngineError> {
        if !valid_endpoint(path) || !matches!(method, Method::GET | Method::POST) {
            return Err(EngineError::Invalid("endpoint"));
        }
        let mut url = self.origin.clone();
        url.set_path(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = self.http.request(method, url).timeout(timeout);
        if let Some(body) = body {
            request = request.json(body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| EngineError::OutcomeUnknown)?;
        // An HTTP failure can follow a completed mutation; never retry it.
        if !response.status().is_success() {
            return Err(EngineError::OutcomeUnknown);
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_RESPONSE as u64)
        {
            return Err(EngineError::OutcomeUnknown);
        }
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
        let text = String::from_utf8(bytes).map_err(|_| EngineError::OutcomeUnknown)?;
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok(value)
    }

    pub async fn schema(&self) -> Result<NativeSchema, EngineError> {
        let response = self
            .request(
                Method::GET,
                "/mcp/schema",
                &BTreeMap::new(),
                None,
                Duration::from_secs(30),
            )
            .await?;
        serde_json::from_value(response).map_err(|_| EngineError::InvalidResponse)
    }
}
