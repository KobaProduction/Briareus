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
    fn validate_url(url: &str) -> anyhow::Result<()> {
        let parsed = reqwest::Url::parse(url).context("invalid RADARE2_MCP_URL")?;
        ensure!(
            matches!(parsed.scheme(), "http" | "https")
                && parsed.host_str().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.fragment().is_none(),
            "invalid RADARE2_MCP_URL"
        );
        Ok(())
    }

    fn http_client() -> anyhow::Result<reqwest::Client> {
        let mut headers = HeaderMap::new();
        // Native radare2 owns its telemetry; Gateway owns public ingress audit.
        headers.insert(
            "x-koba-proxy-origin",
            HeaderValue::from_static("analysis-r"),
        );
        Ok(reqwest::Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(1)
            .build()?)
    }

    fn valid_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    }

    fn validate_catalog(tools: &[Tool]) -> Result<(), Failure> {
        let mut names = HashSet::new();
        if tools.len() > MAX_TOOLS
            || tools.iter().any(|tool| {
                !Self::valid_name(tool.name.as_ref()) || !names.insert(tool.name.as_ref())
            })
        {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }

    fn normalize_tool(tool: &mut Tool) {
        tool.title = Some(
            tool.annotations
                .as_ref()
                .and_then(|annotations| annotations.title.clone())
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| display_title(tool.name.as_ref())),
        );
        tool.output_schema = None;
        tool.icons = None;
        // Match the native catalog's legacy public empty-tag projection.
        let mut meta = MetaObject::new();
        meta.0
            .insert("fastmcp".into(), serde_json::json!({"tags": []}));
        tool.meta = Some(meta);
    }

    async fn fetch_catalog(&self) -> Result<Vec<Tool>, Failure> {
        let mut slot = self.session.lock().await;
        let session = self.acquire(&mut slot).await?;
        let mut tools = tokio::time::timeout(CATALOG_TIMEOUT, session.peer().list_all_tools())
            .await
            .map_err(|_| Failure::Unavailable)?
            .map_err(Failure::from)?;
        tools.retain(|tool| tool.name.as_ref() != briareus_guidance::help::TOOL);
        Self::validate_catalog(&tools)?;
        for tool in &mut tools {
            Self::normalize_tool(tool);
        }
        *slot = Some(session);
        Ok(tools)
    }

    fn settle_call(
        slot: &mut Option<Session>,
        session: Session,
        response: Result<CallToolResult, ServiceError>,
    ) -> Result<CallToolResult, Failure> {
        match response {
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

    async fn send_call(&self, request: CallToolRequestParams) -> Result<CallToolResult, Failure> {
        let mut slot = self.session.lock().await;
        // Detached while executing; an interrupted request cannot be replayed.
        let session = self.acquire(&mut slot).await?;
        let params = CallToolRequestParams::new(request.name)
            .with_arguments(request.arguments.unwrap_or_default());
        let response = tokio::time::timeout(CALL_TIMEOUT, session.peer().call_tool(params))
            .await
            .map_err(|_| Failure::Unavailable)?;
        Self::settle_call(&mut slot, session, response)
    }

    pub fn new(url: String) -> anyhow::Result<Self> {
        Self::validate_url(&url)?;
        Ok(Self {
            url: url.into(),
            http: Self::http_client()?,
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
            .get_or_try_init(|| self.fetch_catalog())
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
        self.send_call(request).await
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(name: &str) -> Tool {
        Tool::new(
            name.to_owned(),
            "fixture",
            json!({"type":"object"}).as_object().unwrap().clone(),
        )
    }

    #[test]
    fn upstream_url_rejects_credentials_fragments_and_non_http() {
        for url in [
            "file:///tmp/x",
            "http://user:pass@localhost/mcp",
            "http://localhost/mcp#fragment",
        ] {
            assert!(Backend::validate_url(url).is_err());
        }
        assert!(Backend::validate_url("https://example.test/mcp").is_ok());
    }

    #[test]
    fn tool_names_and_catalogs_reject_ambiguous_values() {
        assert!(Backend::validate_catalog(&[tool("open_file"), tool("list_files")]).is_ok());
        assert!(Backend::validate_catalog(&[tool("open_file"), tool("open_file")]).is_err());
        for name in ["", "bad/name", "Bad Name"] {
            assert!(Backend::validate_catalog(&[tool(name)]).is_err());
        }
    }

    #[test]
    fn catalog_projection_removes_private_fields_and_keeps_legacy_title() {
        let mut item = tool("open_file");
        item.output_schema = Some(json!({"type":"object"}).as_object().unwrap().clone().into());
        Backend::normalize_tool(&mut item);
        assert_eq!(item.title.as_deref(), Some("Open File"));
        assert!(item.output_schema.is_none());
        assert!(item.icons.is_none());
        assert_eq!(item.meta.unwrap().0["fastmcp"]["tags"], json!([]));
    }
}
