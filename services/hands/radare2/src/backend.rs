//! Thin client for the independent, provider-owned radare2 runtime.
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
// The provider alone may perform the verified native open handoff and
// selection restoration, each with its existing bounded operation deadline.
const CALL_TIMEOUT: Duration = Duration::from_secs(960);
pub const OPEN_FILE_REQUIRED: &str = "Use the open_file method before calling any other method";

#[derive(Clone)]
pub struct ProviderConfig {
    origin: Url,
    http: Client,
}

impl ProviderConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        let origin = std::env::var("RADARE2_PROVIDER_URL")
            .unwrap_or_else(|_| "http://radare2-provider:8000".into());
        let token = std::env::var("RADARE2_PROVIDER_TOKEN")
            .context("RADARE2_PROVIDER_TOKEN is required")?;
        Self::new(&origin, &token)
    }
    fn validate_origin(origin: &Url) -> anyhow::Result<()> {
        ensure!(
            matches!(origin.scheme(), "http" | "https")
                && matches!(
                    origin.host_str(),
                    Some("radare2-provider" | "localhost" | "127.0.0.1" | "[::1]" | "::1")
                )
                && origin.username().is_empty()
                && origin.password().is_none()
                && origin.path() == "/"
                && origin.query().is_none()
                && origin.fragment().is_none(),
            "Invalid private radare2 provider origin"
        );
        Ok(())
    }

    fn validate_token(token: &str) -> anyhow::Result<()> {
        ensure!(
            (32..=512).contains(&token.len()) && token.bytes().all(|c| c.is_ascii_graphic()),
            "Invalid protected radare2 provider token"
        );
        Ok(())
    }

    fn authenticated_http(token: &str) -> anyhow::Result<Client> {
        let mut headers = header::HeaderMap::new();
        let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))?;
        auth.set_sensitive(true);
        headers.insert(header::AUTHORIZATION, auth);
        Ok(Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(5))
            .build()?)
    }

    pub fn new(origin: &str, token: &str) -> anyhow::Result<Self> {
        let origin = Url::parse(origin).context("Invalid RADARE2_PROVIDER_URL")?;
        Self::validate_origin(&origin)?;
        Self::validate_token(token)?;
        Ok(Self {
            origin,
            http: Self::authenticated_http(token)?,
        })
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
    fn protocol_error(code: i64, message: String) -> ErrorData {
        if let Ok(code) = i32::try_from(code) {
            ErrorData::new(rmcp::model::ErrorCode(code), message, None)
        } else {
            ErrorData::internal_error("Native radare2 protocol error", None)
        }
    }

    pub fn into_mcp(self) -> ErrorData {
        match self {
            Self::UnknownTool => ErrorData::invalid_params("Unknown tool", None),
            Self::Unavailable => {
                ErrorData::internal_error("Native radare2 backend unavailable", None)
            }
            Self::OutcomeUnknown => ErrorData::internal_error(
                "Native radare2 provider request outcome unknown; the request was not replayed",
                None,
            ),
            Self::Selection => {
                ErrorData::internal_error("Program opened, but decompiler selection failed", None)
            }
            Self::Protocol { code, message } => Self::protocol_error(code, message),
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
    config: Arc<ProviderConfig>,
    calls: Arc<Mutex<()>>,
}

impl Backend {
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            config: Arc::new(config),
            calls: Arc::new(Mutex::new(())),
        }
    }

    fn transport_failure(method: &Method) -> Failure {
        if *method == Method::POST {
            Failure::OutcomeUnknown
        } else {
            Failure::Unavailable
        }
    }

    fn prepare_request(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        remaining: Duration,
    ) -> Result<reqwest::RequestBuilder, Failure> {
        let url = self
            .config
            .origin
            .join(path)
            .map_err(|_| Failure::Unavailable)?;
        let mut request = self.config.http.request(method, url).timeout(remaining);
        if let Some(body) = body {
            if body.len() > MAX_REQUEST {
                return Err(Failure::Unavailable);
            }
            request = request
                .header(header::CONTENT_TYPE, "application/json")
                .body(body);
        }
        Ok(request)
    }

    fn validate_response(method: &Method, response: &reqwest::Response) -> Result<(), Failure> {
        if matches!(response.status().as_u16(), 401 | 503) {
            return Err(Failure::Unavailable);
        }
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|size| size > MAX_RESPONSE as u64)
        {
            return Err(Self::transport_failure(method));
        }
        Ok(())
    }

    async fn decode_response<T: DeserializeOwned>(
        method: &Method,
        mut response: reqwest::Response,
    ) -> Result<T, Failure> {
        Self::validate_response(method, &response)?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| Self::transport_failure(method))?
        {
            if chunk.len() > MAX_RESPONSE.saturating_sub(bytes.len()) {
                return Err(Self::transport_failure(method));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice::<Result<T, Failure>>(&bytes)
            .map_err(|_| Self::transport_failure(method))?
    }

    async fn lock_for(
        &self,
        method: &Method,
        deadline: Duration,
    ) -> Result<Option<tokio::sync::MutexGuard<'_, ()>>, Failure> {
        if *method != Method::POST {
            return Ok(None);
        }
        Ok(Some(
            tokio::time::timeout(deadline, self.calls.lock())
                .await
                .map_err(|_| Failure::Unavailable)?,
        ))
    }

    async fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        deadline: Duration,
    ) -> Result<T, Failure> {
        let started = tokio::time::Instant::now();
        // Keep the exclusive POST lock through the complete response, never replay.
        let _guard = self.lock_for(&method, deadline).await?;
        let remaining = deadline
            .checked_sub(started.elapsed())
            .ok_or(Failure::Unavailable)?;
        let request = self.prepare_request(method.clone(), path, body, remaining)?;
        let response = request
            .send()
            .await
            .map_err(|_| Self::transport_failure(&method))?;
        Self::decode_response(&method, response).await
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
