//! Transport adapter for the existing native radare2 MCP contract.
//! One reusable upstream session preserves the existing selected-file behavior.
use std::{collections::HashSet, sync::Arc, time::Duration};

use anyhow::{Context, ensure};
use reqwest::header::{HeaderMap, HeaderValue};
use rmcp::{
    ErrorData, ServiceExt,
    model::{CallToolRequestParams, CallToolResult, ContentBlock, MetaObject, Tool},
    service::{RoleClient, RunningService, ServiceError},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use tokio::sync::{Mutex, OnceCell};

const CATALOG_TIMEOUT: Duration = Duration::from_secs(60);
const CALL_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_TOOLS: usize = 1024;
pub const OPEN_FILE_REQUIRED: &str = "Use the open_file method before calling any other method";

type Session = RunningService<RoleClient, ()>;

#[derive(Clone)]
pub struct Backend {
    url: Arc<str>,
    http: reqwest::Client,
    session: Arc<Mutex<Option<Session>>>,
    catalog: Arc<OnceCell<Vec<Tool>>>,
}

#[derive(Debug)]
pub enum Failure {
    Unavailable,
    Protocol(ErrorData),
    UnknownTool,
}

impl Backend {
    pub fn new(url: String) -> anyhow::Result<Self> {
        let parsed = reqwest::Url::parse(&url).context("invalid RADARE2_MCP_URL")?;
        ensure!(
            matches!(parsed.scheme(), "http" | "https")
                && parsed.host_str().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.fragment().is_none(),
            "invalid RADARE2_MCP_URL"
        );
        let mut headers = HeaderMap::new();
        // Native radare2 owns its telemetry; Gateway owns public ingress audit.
        headers.insert(
            "x-koba-proxy-origin",
            HeaderValue::from_static("analysis-r"),
        );
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(1)
            .build()?;
        Ok(Self {
            url: url.into(),
            http,
            session: Arc::new(Mutex::new(None)),
            catalog: Arc::new(OnceCell::new()),
        })
    }

    async fn connect(&self) -> Result<Session, Failure> {
        let config = StreamableHttpClientTransportConfig::with_uri(self.url.clone())
            .max_concurrent_requests(1)
            .control_request_timeout(Duration::from_secs(5))
            // A failed request may already have executed. Never replay it.
            .reinit_on_expired_session(false);
        let transport = StreamableHttpClientTransport::with_client(self.http.clone(), config);
        tokio::time::timeout(CATALOG_TIMEOUT, ().serve(transport))
            .await
            .map_err(|_| Failure::Unavailable)?
            .map_err(|_| Failure::Unavailable)
    }

    async fn acquire(&self, slot: &mut Option<Session>) -> Result<Session, Failure> {
        match slot.take() {
            Some(session) if !session.is_closed() => Ok(session),
            _ => self.connect().await,
        }
    }

    pub async fn tools(&self) -> Result<&[Tool], Failure> {
        self.catalog
            .get_or_try_init(|| async {
                let mut slot = self.session.lock().await;
                let session = self.acquire(&mut slot).await?;
                let mut tools =
                    tokio::time::timeout(CATALOG_TIMEOUT, session.peer().list_all_tools())
                        .await
                        .map_err(|_| Failure::Unavailable)?
                        .map_err(Failure::from)?;
                // Catalog cardinality and names are bounded before becoming
                // telemetry dimensions. No model-supplied upstream methods.
                let mut names = HashSet::new();
                if tools.len() > MAX_TOOLS
                    || tools.iter().any(|tool| {
                        tool.name.is_empty()
                            || tool.name.len() > 128
                            || !tool.name.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.')
                            })
                            || !names.insert(tool.name.as_ref())
                    })
                {
                    return Err(Failure::Unavailable);
                }
                // Match the former forwarded_tool projection: only the
                // native name, description, input schema and annotations.
                for tool in &mut tools {
                    tool.title = Some(
                        tool.annotations
                            .as_ref()
                            .and_then(|annotations| annotations.title.clone())
                            .filter(|title| !title.is_empty())
                            .unwrap_or_else(|| display_title(tool.name.as_ref())),
                    );
                    tool.output_schema = None;
                    tool.icons = None;
                    // Legacy public tools advertised an empty tag set.
                    let mut meta = MetaObject::new();
                    meta.0
                        .insert("fastmcp".into(), serde_json::json!({"tags": []}));
                    tool.meta = Some(meta);
                }
                *slot = Some(session);
                Ok(tools)
            })
            .await
            .map(Vec::as_slice)
    }

    pub async fn call(&self, request: CallToolRequestParams) -> Result<CallToolResult, Failure> {
        if !self
            .tools()
            .await?
            .iter()
            .any(|tool| tool.name == request.name)
        {
            return Err(Failure::UnknownTool);
        }
        let mut slot = self.session.lock().await;
        // Move the session out of the slot while a request is executing.
        // On cancellation, timeout or transport failure it is dropped and
        // cannot be silently reused or replayed by a subsequent request.
        let session = self.acquire(&mut slot).await?;
        let params = CallToolRequestParams::new(request.name)
            .with_arguments(request.arguments.unwrap_or_default());
        match tokio::time::timeout(CALL_TIMEOUT, session.peer().call_tool(params))
            .await
            .map_err(|_| Failure::Unavailable)?
        {
            // A completed tool response, including isError, is not a broken
            // transport. The engine adapter owns recovery of its native worker.
            Ok(result) => {
                *slot = Some(session);
                Ok(result)
            }
            Err(error) => {
                let failure = Failure::from(error);
                if matches!(&failure, Failure::Protocol(error) if matches!(error.code.0, -32602 | -32611))
                    && !session.is_closed()
                {
                    *slot = Some(session);
                }
                Err(failure)
            }
        }
    }

    pub async fn close(&self) {
        if let Some(mut session) = self.session.lock().await.take() {
            let _ = session.close_with_timeout(Duration::from_secs(3)).await;
        }
    }
}

fn display_title(name: &str) -> String {
    // Match FastMCP's default title for the ASCII native tool names.
    let mut capitalize = true;
    name.chars()
        .map(|ch| {
            let value = match ch {
                '_' | '-' => ' ',
                _ if capitalize => ch.to_ascii_uppercase(),
                _ => ch.to_ascii_lowercase(),
            };
            capitalize = !ch.is_ascii_alphabetic();
            value
        })
        .collect()
}

impl From<ServiceError> for Failure {
    fn from(error: ServiceError) -> Self {
        match error {
            ServiceError::McpError(error) => Self::Protocol(error),
            _ => Self::Unavailable,
        }
    }
}

impl Failure {
    pub fn into_mcp(self) -> ErrorData {
        match self {
            Self::UnknownTool => ErrorData::invalid_params("Unknown tool", None),
            Self::Unavailable => ErrorData::internal_error("Analyzer backend unavailable", None),
            Self::Protocol(error) => error,
        }
    }

    pub fn into_tool_result(self) -> CallToolResult {
        CallToolResult::error(vec![ContentBlock::text(self.into_mcp().message)])
    }
}
