//! MCP backend connections and typed SDK operations; no public HTTP admission.
use super::mcp_policy::McpPolicy;
use rmcp::{
    ErrorData as McpError, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, ContentBlock, GetPromptRequestParams,
        GetPromptResponse, ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
        ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse,
    },
    service::{ClientInitializeError, Peer, RoleClient, RunningService},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Mutex;

const BACKEND_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const BACKEND_POOL_SIZE: usize = 2;

pub(crate) fn backend_error() -> McpError {
    McpError::internal_error("MCP backend unavailable", None)
}

type BackendSession = RunningService<RoleClient, ()>;
struct BackendSlot {
    session: Option<BackendSession>,
}

#[derive(Clone)]
pub(crate) struct BackendPool {
    url: Arc<str>,
    slots: Arc<Vec<Mutex<BackendSlot>>>,
    next_slot: Arc<AtomicUsize>,
    client: reqwest_mcp::Client,
    policy: McpPolicy,
}

impl BackendPool {
    pub(crate) fn new(url: String, policy: McpPolicy) -> Self {
        let client = reqwest_mcp::Client::builder()
            .redirect(reqwest_mcp::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(3))
            .pool_max_idle_per_host(2)
            .build()
            .expect("valid static HTTP client options");
        let slots = (0..BACKEND_POOL_SIZE)
            .map(|_| Mutex::new(BackendSlot { session: None }))
            .collect();
        Self {
            url: url.into(),
            slots: Arc::new(slots),
            next_slot: Arc::new(AtomicUsize::new(0)),
            client,
            policy,
        }
    }

    async fn connect(&self) -> Result<BackendSession, McpError> {
        // Only a failed initialization handshake is safe to repeat here.
        // Never repeat a dispatched tool/resource/prompt request.
        tokio::time::timeout(BACKEND_CONNECT_TIMEOUT, async {
            for attempt in 0..2 {
                let config = StreamableHttpClientTransportConfig::with_uri(self.url.clone())
                    .max_concurrent_requests(8)
                    .control_request_timeout(Duration::from_secs(3))
                    .session_recovery_timeout(Duration::from_secs(4))
                    .reinit_on_expired_session(true);
                let transport =
                    StreamableHttpClientTransport::with_client(self.client.clone(), config);
                match ().serve(transport).await {
                    Ok(service) => return Ok(service),
                    Err(ClientInitializeError::ConnectionClosed(context))
                        if attempt == 0 && context == "initialize response" =>
                    {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    Err(_) => return Err(backend_error()),
                }
            }
            Err(backend_error())
        })
        .await
        .map_err(|_| backend_error())?
    }

    async fn peer(&self) -> Result<Peer<RoleClient>, McpError> {
        let index = self.next_slot.fetch_add(1, Ordering::Relaxed) % BACKEND_POOL_SIZE;
        let mut slot = self.slots[index].lock().await;
        let disconnected = slot.session.as_ref().is_none_or(BackendSession::is_closed);
        if disconnected {
            slot.session = None;
            slot.session = Some(self.connect().await?);
        }
        Ok(slot
            .session
            .as_ref()
            .expect("session just set")
            .peer()
            .clone())
    }

    pub(crate) async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
    ) -> Result<ListToolsResult, McpError> {
        let peer = self.peer().await?;
        self.policy
            .run(true, peer.list_tools(request))
            .await
            .map_err(|_| backend_error())
    }

    pub(crate) async fn call_tool(
        &self,
        params: CallToolRequestParams,
    ) -> Result<CallToolResponse, McpError> {
        let peer = self.peer().await?;
        match self.policy.run(false, peer.call_tool(params)).await {
            Ok(result) => Ok(CallToolResponse::Complete(result)),
            _ => Ok(CallToolResponse::Complete(
                rmcp::model::CallToolResult::error(vec![ContentBlock::text(
                    "MCP backend unavailable",
                )]),
            )),
        }
    }

    pub(crate) async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
    ) -> Result<ListPromptsResult, McpError> {
        let peer = self.peer().await?;
        self.policy
            .run(true, peer.list_prompts(request))
            .await
            .map_err(|_| backend_error())
    }

    pub(crate) async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
    ) -> Result<ListResourcesResult, McpError> {
        let peer = self.peer().await?;
        self.policy
            .run(true, peer.list_resources(request))
            .await
            .map_err(|_| backend_error())
    }

    pub(crate) async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
    ) -> Result<ListResourceTemplatesResult, McpError> {
        let peer = self.peer().await?;
        self.policy
            .run(true, peer.list_resource_templates(request))
            .await
            .map_err(|_| backend_error())
    }

    pub(crate) async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
    ) -> Result<ReadResourceResponse, McpError> {
        let peer = self.peer().await?;
        self.policy
            .run(false, peer.read_resource_once(request))
            .await
            .map_err(|_| backend_error())
    }

    pub(crate) async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
    ) -> Result<GetPromptResponse, McpError> {
        let peer = self.peer().await?;
        let backend_info = peer.peer_info().map(|data| data.server_info.clone());
        let response = self
            .policy
            .run(false, peer.get_prompt_once(request))
            .await
            .map_err(|_| backend_error())?;
        // Preserve the original Hand's serverInfo, matching Python FastMCPProxy.
        // It is provider metadata, never the calling user's authentication data.
        match response {
            GetPromptResponse::Complete(mut value) => {
                const ORIGIN_KEY: &str = "io.modelcontextprotocol/serverInfo";
                if let Some(origin) = backend_info {
                    let meta = value.meta.get_or_insert_with(Default::default);
                    if !meta.contains_key(ORIGIN_KEY) {
                        meta.insert(
                            ORIGIN_KEY.to_owned(),
                            serde_json::to_value(origin).map_err(|_| backend_error())?,
                        );
                    }
                }
                Ok(GetPromptResponse::Complete(value))
            }
            other => Ok(other),
        }
    }
}
