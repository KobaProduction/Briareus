//! MCP transport only. Ghidra owns every project lease, job and worker.
use std::{sync::Arc, time::Duration};

use anyhow::{Context, ensure};
use reqwest::header::{HeaderMap, HeaderValue};
use rmcp::{
    ErrorData, ServiceExt,
    model::{CallToolRequestParams, CallToolResult},
    service::{RoleClient, RunningService},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use tokio::sync::{Mutex, RwLock, Semaphore};

use crate::catalog::Catalog;

const CATALOG_TIMEOUT: Duration = Duration::from_secs(60);
// Native direct calls have a bounded 1815s budget; never shorten it in the facade.
const CALL_TIMEOUT: Duration = Duration::from_secs(1860);
type Session = RunningService<RoleClient, ()>;

#[derive(Clone)]
pub struct Backend {
    url: Arc<str>,
    http: reqwest::Client,
    session: Arc<Mutex<Option<Arc<Connection>>>>,
    calls: Arc<Semaphore>,
}

impl Backend {
    pub fn new(url: String) -> anyhow::Result<Self> {
        let parsed = reqwest::Url::parse(&url).context("invalid GHIDRA_MCP_URL")?;
        ensure!(
            matches!(parsed.scheme(), "http" | "https")
                && parsed.host_str().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.fragment().is_none()
                && parsed.query().is_none()
                && parsed.path() == "/mcp",
            "invalid GHIDRA_MCP_URL"
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-koba-proxy-origin",
            HeaderValue::from_static("analysis-g"),
        );
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            url: url.into(),
            http,
            session: Arc::new(Mutex::new(None)),
            calls: Arc::new(Semaphore::new(32)),
        })
    }

    async fn connect(&self) -> Result<Arc<Connection>, ErrorData> {
        let config = StreamableHttpClientTransportConfig::with_uri(self.url.clone())
            .max_concurrent_requests(32)
            .control_request_timeout(Duration::from_secs(5))
            .reinit_on_expired_session(false);
        let transport = StreamableHttpClientTransport::with_client(self.http.clone(), config);
        let session = tokio::time::timeout(CATALOG_TIMEOUT, ().serve(transport))
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;
        let catalog = read_catalog(&session).await?;
        Ok(Arc::new(Connection {
            session,
            catalog: RwLock::new(catalog),
        }))
    }

    pub async fn connection(&self) -> Result<Arc<Connection>, ErrorData> {
        let mut slot = self.session.lock().await;
        if let Some(connection) = slot.as_ref().filter(|c| !c.session.is_closed()) {
            return Ok(connection.clone());
        }
        let connection = self.connect().await?;
        *slot = Some(connection.clone());
        Ok(connection)
    }

    async fn invalidate(&self, connection: &Arc<Connection>) {
        let mut slot = self.session.lock().await;
        if slot.as_ref().is_some_and(|c| Arc::ptr_eq(c, connection)) {
            *slot = None;
        }
    }

    pub async fn catalog(&self) -> Result<Catalog, ErrorData> {
        Ok(self.connection().await?.catalog().await)
    }

    pub async fn refresh_catalog(&self) -> Result<Catalog, ErrorData> {
        let connection = self.connection().await?;
        match read_catalog(&connection.session).await {
            Ok(catalog) => {
                *connection.catalog.write().await = catalog.clone();
                Ok(catalog)
            }
            Err(_) => {
                self.invalidate(&connection).await;
                // Listing is read-only. Reconnect once to discover the new owner's catalog.
                self.catalog().await
            }
        }
    }

    pub async fn call(
        &self,
        connection: &Arc<Connection>,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult, ErrorData> {
        // Bound concurrency without serializing independent Ghidra workers or
        // preventing a job status/cancel call while another request executes.
        let _permit = self.calls.try_acquire().map_err(|_| {
            ErrorData::internal_error("Analyzer-G request capacity exhausted", None)
        })?;
        match tokio::time::timeout(CALL_TIMEOUT, connection.session.peer().call_tool(request)).await
        {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(rmcp::service::ServiceError::McpError(error)))
                if matches!(error.code.0, -32602 | -32611) =>
            {
                Err(error)
            }
            _ => {
                self.invalidate(connection).await;
                // No replay: Ghidra is the authority on the native outcome.
                Err(ErrorData::internal_error(
                    "Ghidra MCP request outcome unknown; inspect project or job state before retrying",
                    None,
                ))
            }
        }
    }

    pub async fn close(&self) {
        if let Some(session) = self.session.lock().await.take()
            && let Ok(mut connection) = Arc::try_unwrap(session)
        {
            let _ = connection
                .session
                .close_with_timeout(Duration::from_secs(3))
                .await;
        }
    }
}

pub struct Connection {
    session: Session,
    catalog: RwLock<Catalog>,
}

impl Connection {
    pub async fn catalog(&self) -> Catalog {
        self.catalog.read().await.clone()
    }
}

async fn read_catalog(session: &Session) -> Result<Catalog, ErrorData> {
    let tools = tokio::time::timeout(CATALOG_TIMEOUT, session.peer().list_all_tools())
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    Catalog::new(tools)
}

fn unavailable() -> ErrorData {
    ErrorData::internal_error("Ghidra MCP unavailable", None)
}
