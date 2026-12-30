//! MCP transport only. Ghidra owns every project lease, job and worker.
use std::{collections::BTreeSet, sync::Arc, time::Duration};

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

use crate::{catalog::Catalog, vocabulary::VocabularyMode};

pub(crate) const UNAVAILABLE: &str = "Ghidra MCP unavailable";
pub(crate) const UNKNOWN_OUTCOME: &str =
    "Ghidra MCP request outcome unknown; inspect project or job state before retrying";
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
    mode: Arc<RwLock<VocabularyMode>>,
    metric_names: Arc<std::sync::RwLock<BTreeSet<String>>>,
}

/// Validate exactly one native Ghidra MCP endpoint; never permit URL-supplied
/// credentials, query routing or paths outside the private /mcp boundary.
fn validate_native_endpoint(endpoint: &str) -> anyhow::Result<()> {
    let url = reqwest::Url::parse(endpoint).context("invalid GHIDRA_MCP_URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.query().is_none()
            && url.path() == "/mcp",
        "invalid GHIDRA_MCP_URL"
    );
    Ok(())
}

fn native_http_client() -> anyhow::Result<reqwest::Client> {
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-koba-proxy-origin",
        HeaderValue::from_static("analysis-g"),
    );
    Ok(reqwest::Client::builder()
        .default_headers(headers)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .build()?)
}

impl Backend {
    pub fn new(url: String) -> anyhow::Result<Self> {
        Self::with_mode(url, VocabularyMode::Command)
    }

    pub fn with_mode(url: String, mode: VocabularyMode) -> anyhow::Result<Self> {
        validate_native_endpoint(&url)?;
        Ok(Self {
            url: url.into(),
            http: native_http_client()?,
            session: Arc::new(Mutex::new(None)),
            calls: Arc::new(Semaphore::new(32)),
            mode: Arc::new(RwLock::new(mode)),
            metric_names: Default::default(),
        })
    }

    // Keep only validated public names during an outage. These labels
    // cannot supply a schema, authorize a request or route a tool call.
    fn remember_metrics(&self, catalog: &Catalog) {
        if let Ok(mut names) = self.metric_names.write() {
            *names = catalog.metric_names();
        }
    }

    pub(crate) fn known_metric(&self, name: &str) -> bool {
        self.metric_names
            .read()
            .is_ok_and(|names| names.contains(name))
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
        let mode = *self.mode.read().await;
        let catalog = read_catalog(&session, mode).await?;
        self.remember_metrics(&catalog);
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
        let guard = self.mode.read().await;
        let result = read_catalog(&connection.session, *guard).await;
        if let Ok(catalog) = &result {
            self.remember_metrics(catalog);
            *connection.catalog.write().await = catalog.clone();
        }
        drop(guard);
        match result {
            Ok(catalog) => Ok(catalog),
            Err(_) => {
                self.invalidate(&connection).await;
                self.catalog().await
            }
        }
    }

    pub async fn prepare_mode(&self, mode: VocabularyMode) -> Result<PreparedMode, ErrorData> {
        let connection = self.connection().await?;
        let catalog = read_catalog(&connection.session, mode).await?;
        Ok(PreparedMode {
            connection,
            catalog,
            mode,
        })
    }

    pub async fn activate_mode(&self, projected: PreparedMode) {
        // Connection setup takes these locks in the same order. A reconnect
        // during the settings transaction may have replaced the validated session.
        let mut slot = self.session.lock().await;
        let mut current = self.mode.write().await;
        self.remember_metrics(&projected.catalog);
        if slot
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, &projected.connection))
        {
            *projected.connection.catalog.write().await = projected.catalog;
        } else {
            // The replacement needs its own catalog projected in the new mode.
            *slot = None;
        }
        *current = projected.mode;
    }

    pub async fn current_mode(&self) -> VocabularyMode {
        *self.mode.read().await
    }

    pub async fn current_connection_catalog(
        &self,
    ) -> Result<(Arc<Connection>, Catalog), ErrorData> {
        let connection = self.connection().await?;
        let catalog = connection.catalog().await;
        if catalog.mode() != self.current_mode().await {
            return Err(ErrorData::invalid_params(
                "Analyzer-G vocabulary changed; refresh tools/list",
                None,
            ));
        }
        Ok((connection, catalog))
    }

    fn attach_trace(request: &mut CallToolRequestParams) {
        if let Some(parent) = briareus_hand_core::Telemetry::traceparent("analysis-g") {
            request
                .meta
                .get_or_insert_default()
                .insert("traceparent".into(), serde_json::Value::String(parent));
        }
    }

    pub async fn call(
        &self,
        connection: &Arc<Connection>,
        mut request: CallToolRequestParams,
    ) -> Result<CallToolResult, ErrorData> {
        Self::attach_trace(&mut request);
        // Hold one permit for the native exchange without serializing workers.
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
            _ => self.uncertain_native_outcome(connection).await,
        }
    }

    async fn uncertain_native_outcome(
        &self,
        connection: &Arc<Connection>,
    ) -> Result<CallToolResult, ErrorData> {
        self.invalidate(connection).await;
        // A dispatched Ghidra mutation may already have committed: no replay.
        Err(ErrorData::internal_error(UNKNOWN_OUTCOME, None))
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

pub struct PreparedMode {
    connection: Arc<Connection>,
    catalog: Catalog,
    mode: VocabularyMode,
}

impl Connection {
    pub async fn catalog(&self) -> Catalog {
        self.catalog.read().await.clone()
    }
}

async fn read_catalog(session: &Session, mode: VocabularyMode) -> Result<Catalog, ErrorData> {
    let tools = tokio::time::timeout(CATALOG_TIMEOUT, session.peer().list_all_tools())
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    match mode {
        VocabularyMode::Command => Catalog::new(tools),
        VocabularyMode::Standard => Catalog::with_mode(tools, mode),
    }
}

fn unavailable() -> ErrorData {
    ErrorData::internal_error(UNAVAILABLE, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_endpoint_rejects_noncanonical_authority_and_routing() {
        for endpoint in [
            "file:///tmp/native",
            "http://user:token@ghidra:8000/mcp",
            "http://ghidra:8000/other",
            "http://ghidra:8000/mcp?token=leak",
            "http://ghidra:8000/mcp#fragment",
        ] {
            assert!(validate_native_endpoint(endpoint).is_err(), "{endpoint}");
        }
    }

    #[test]
    fn native_endpoint_preserves_known_private_transport() {
        for endpoint in [
            "http://ghidra-mcp-hand:8000/mcp",
            "http://127.0.0.1:8000/mcp",
            "https://ghidra.example/mcp",
        ] {
            assert!(validate_native_endpoint(endpoint).is_ok(), "{endpoint}");
        }
    }

    async fn inspect_native_headers(headers: axum::http::HeaderMap) -> axum::http::StatusCode {
        assert_eq!(headers["x-koba-proxy-origin"], "analysis-g");
        assert!(!headers.contains_key(axum::http::header::AUTHORIZATION));
        axum::http::StatusCode::OK
    }

    #[tokio::test]
    async fn native_client_sets_private_proxy_origin_without_auth_headers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = axum::Router::new().route("/mcp", axum::routing::get(inspect_native_headers));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let response = native_http_client()
            .unwrap()
            .get(format!("http://{address}/mcp"))
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success());
        server.abort();
        let _ = server.await;
    }
}
