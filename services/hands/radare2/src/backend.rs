//! Thin client for the independent, engine-owned radare2 runtime.
use anyhow::{Context, ensure};
use reqwest::{Client, Method, Url, header};
use rmcp::{
    ErrorData,
    model::{CallToolRequestParams, CallToolResult, ContentBlock, Tool},
};
use serde::de::DeserializeOwned;
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;

const MAX_REQUEST: usize = 16 * 1024 * 1024;
const MAX_RESPONSE: usize = MAX_REQUEST + 64 * 1024;
const CATALOG_TIMEOUT: Duration = Duration::from_secs(65);
// The engine alone may perform the verified native open handoff and
// selection restoration, each with its existing bounded operation deadline.
const CALL_TIMEOUT: Duration = Duration::from_secs(960);
pub const OPEN_FILE_REQUIRED: &str = "Use the open_file method before calling any other method";

#[derive(Clone)]
pub struct EngineConfig {
    origin: Url,
    http: Client,
}

impl EngineConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        let origin = std::env::var("RADARE2_ENGINE_URL")
            .unwrap_or_else(|_| "http://radare2-engine:8000".into());
        let token =
            std::env::var("RADARE2_ENGINE_TOKEN").context("RADARE2_ENGINE_TOKEN is required")?;
        Self::new(&origin, &token)
    }
    pub fn new(origin: &str, token: &str) -> anyhow::Result<Self> {
        let origin = Url::parse(origin).context("Invalid RADARE2_ENGINE_URL")?;
        ensure!(
            matches!(origin.scheme(), "http" | "https")
                && matches!(
                    origin.host_str(),
                    Some("radare2-engine" | "localhost" | "127.0.0.1" | "[::1]" | "::1")
                )
                && origin.username().is_empty()
                && origin.password().is_none()
                && origin.path() == "/"
                && origin.query().is_none()
                && origin.fragment().is_none(),
            "Invalid private radare2 engine origin"
        );
        ensure!(
            token.len() >= 32 && token.len() <= 512 && token.bytes().all(|c| c.is_ascii_graphic()),
            "Invalid protected radare2 engine token"
        );
        let mut headers = header::HeaderMap::new();
        let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))?;
        auth.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, auth);
        let http = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self { origin, http })
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Failure {
    Unavailable,
    OutcomeUnknown,
    Protocol { code: i64, message: String },
    UnknownTool,
    Selection,
}

impl Failure {
    pub fn caller_rejected(&self, tool: &str) -> bool {
        tool == "list_files" && matches!(self, Self::Protocol { code: -32611, .. })
    }
    pub fn into_mcp(self) -> ErrorData {
        match self {
            Self::UnknownTool => ErrorData::invalid_params("Unknown tool", None),
            Self::Unavailable => {
                ErrorData::internal_error("Native radare2 backend unavailable", None)
            }
            Self::OutcomeUnknown => ErrorData::internal_error(
                "Native radare2 engine request outcome unknown; the request was not replayed",
                None,
            ),
            Self::Selection => {
                ErrorData::internal_error("Program opened, but decompiler selection failed", None)
            }
            Self::Protocol { code, message } => {
                if let Ok(code) = i32::try_from(code) {
                    ErrorData::new(rmcp::model::ErrorCode(code), message, None)
                } else {
                    ErrorData::internal_error("Native radare2 protocol error", None)
                }
            }
        }
    }
    pub fn into_result(self, tool: &str) -> CallToolResult {
        let text = if self.caller_rejected(tool) {
            OPEN_FILE_REQUIRED.into()
        } else {
            self.into_mcp().message.into_owned()
        };
        CallToolResult::error(vec![ContentBlock::text(text)])
    }
}

#[derive(Clone)]
pub struct Backend {
    config: Arc<EngineConfig>,
    calls: Arc<Mutex<()>>,
}

impl Backend {
    pub fn new(config: EngineConfig) -> Self {
        Self {
            config: Arc::new(config),
            calls: Arc::new(Mutex::new(())),
        }
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        deadline: Duration,
    ) -> Result<T, Failure> {
        let started = tokio::time::Instant::now();
        let _guard = if method == Method::POST {
            Some(
                tokio::time::timeout(deadline, self.calls.lock())
                    .await
                    .map_err(|_| Failure::Unavailable)?,
            )
        } else {
            None
        };
        let remaining = deadline
            .checked_sub(started.elapsed())
            .ok_or(Failure::Unavailable)?;
        let failed_response = || {
            if method == Method::POST {
                Failure::OutcomeUnknown
            } else {
                Failure::Unavailable
            }
        };
        let url = self
            .config
            .origin
            .join(path)
            .map_err(|_| Failure::Unavailable)?;
        let mut request = self
            .config
            .http
            .request(method.clone(), url)
            .timeout(remaining);
        if let Some(body) = body {
            if body.len() > MAX_REQUEST {
                return Err(Failure::Unavailable);
            }
            request = request
                .header(header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        let mut response = request.send().await.map_err(|_| failed_response())?;
        // The engine explicitly rejects competing operations before dispatch.
        if matches!(response.status().as_u16(), 401 | 503) {
            return Err(Failure::Unavailable);
        }
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|size| size > MAX_RESPONSE as u64)
        {
            return Err(failed_response());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| failed_response())? {
            if chunk.len() > MAX_RESPONSE.saturating_sub(bytes.len()) {
                return Err(failed_response());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Result<T, Failure>>(&bytes).map_err(|_| failed_response())?
    }

    pub async fn tools(&self) -> Result<Vec<Tool>, Failure> {
        self.request(Method::GET, "/v1/tools", None, CATALOG_TIMEOUT)
            .await
    }

    pub async fn call(&self, request: CallToolRequestParams) -> Result<CallToolResult, Failure> {
        let body = serde_json::to_vec(&request).map_err(|_| Failure::Unavailable)?;
        self.request(Method::POST, "/v1/call", Some(body), CALL_TIMEOUT)
            .await
    }
}
