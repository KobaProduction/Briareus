//! Real Streamable HTTP external peer plus the Control Panel policy route.
//! No upstream connection is made by ordinary status/catalog discovery.
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
};
use briareus_hand_core::ServiceIdentity;
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_playwright::external::{External, PolicyClient};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

#[derive(Default)]
struct PeerState {
    catalogs: AtomicUsize,
    probes: AtomicUsize,
    actions: AtomicUsize,
    reject: AtomicBool,
    slow: AtomicBool,
    enabled: AtomicBool,
}
#[derive(Clone)]
struct Peer(Arc<PeerState>);
impl ServerHandler for Peer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new("fixture-external", "1"))
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.0.catalogs.fetch_add(1, Ordering::Relaxed);
        let tools:Vec<Tool>=serde_json::from_value(json!([
            {"name":"browser_tabs","inputSchema":{"type":"object","properties":{"action":{"type":"string"}}}},
            {"name":"browser_open","inputSchema":{"type":"object","properties":{"url":{"type":"string"}}}}
        ])).unwrap();
        Ok(ListToolsResult::with_all_items(tools))
    }
    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(vec![Resource::new(
            "fixture://document",
            "fixture",
        )]))
    }
    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new("fixture://items/{id}", "item"),
        ]))
    }
    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        assert!(request.uri.starts_with("fixture://"));
        assert!(!request.uri.contains("external/"));
        Ok(ReadResourceResponse::Complete(ReadResourceResult::new(
            vec![ResourceContents::text("fixture content", request.uri)],
        )))
    }
    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        let items: Vec<Prompt> =
            serde_json::from_value(json!([{"name":"fixture_prompt"}])).unwrap();
        Ok(ListPromptsResult::with_all_items(items))
    }
    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        assert_eq!(request.name, "fixture_prompt");
        Ok(GetPromptResponse::Complete(serde_json::from_value(json!({"messages":[{"role":"user","content":{"type":"text","text":"fixture prompt"}}]})).unwrap()))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let result = if request.name == "browser_tabs" {
            self.0.probes.fetch_add(1, Ordering::Relaxed);
            if self.0.slow.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
            if self.0.reject.load(Ordering::Relaxed) {
                CallToolResult::error(vec![ContentBlock::text("private fixture response")])
            } else {
                CallToolResult::success(vec![ContentBlock::text("tabs listed")])
            }
        } else {
            self.0.actions.fetch_add(1, Ordering::Relaxed);
            CallToolResult::success(vec![ContentBlock::text("external action")])
        };
        Ok(CallToolResponse::Complete(result))
    }
}
#[derive(Clone)]
struct PolicyState {
    peer: Arc<PeerState>,
    url: String,
}
async fn policy(State(state): State<PolicyState>, headers: HeaderMap) -> impl IntoResponse {
    if headers.get("authorization").and_then(|v| v.to_str().ok()) != Some("Bearer fixture-token") {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"external_enabled":state.peer.enabled.load(Ordering::Relaxed),"external_mcp_url":state.url,
        "call_timeout_seconds":5,"auto_disconnect_enabled":false,"idle_timeout_seconds":300,
        "profile_dir_name":"Default","extension_token_configured":false})).into_response()
}
struct Fixture {
    external: External,
    peer: Arc<PeerState>,
    server: tokio::task::JoinHandle<()>,
}
impl Fixture {
    async fn new() -> Self {
        let peer = Arc::new(PeerState::default());
        peer.enabled.store(true, Ordering::Relaxed);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let upstream = private_mcp_router(
            Peer(peer.clone()),
            ServiceIdentity::new("playwright", "Fixture", "web").unwrap(),
            "test".into(),
            PrivateMcpSettings::from_csv(None, None),
        );
        let panel = Router::new()
            .route("/internal/runtime-settings/browser", get(policy))
            .with_state(PolicyState {
                peer: peer.clone(),
                url: format!("{base}/mcp?fixture=private-value"),
            });
        let server =
            tokio::spawn(
                async move { axum::serve(listener, upstream.merge(panel)).await.unwrap() },
            );
        let external = External::new(PolicyClient::new(&base, "fixture-token".into()).unwrap());
        Self {
            external,
            peer,
            server,
        }
    }
    async fn complete(&self) -> Value {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let status = self.external.status().await.unwrap();
                if status["connecting"] == false {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

#[tokio::test]
async fn explicit_connect_and_namespace_without_implicit_sessions() {
    let f = Fixture::new().await;
    f.peer.slow.store(true, Ordering::Relaxed);
    let status = f.external.status().await.unwrap();
    assert_eq!(status["connected"], false);
    assert!(!status.to_string().contains("private-value"));
    assert!(f.external.tools().await.is_empty());
    assert_eq!(f.peer.catalogs.load(Ordering::Relaxed), 0);
    let (a, b) = tokio::join!(f.external.connect(), f.external.connect());
    assert_eq!(a.unwrap()["connecting"], true);
    assert_eq!(b.unwrap()["connecting"], true);
    let ready = f.complete().await;
    assert_eq!(ready["browser_ready"], true, "{ready}");
    assert_eq!(ready["grant_state"], "unverified");
    assert_eq!(f.peer.probes.load(Ordering::Relaxed), 1);
    let tools = f.external.tools().await;
    assert_eq!(tools.len(), 2);
    assert!(tools.iter().all(|t| t.name.starts_with("external_")));
    let args = json!({"url":"https://fixture.example"})
        .as_object()
        .cloned()
        .unwrap();
    let result = f
        .external
        .call(CallToolRequestParams::new("external_browser_open").with_arguments(args))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true));
    assert_eq!(f.peer.actions.load(Ordering::Relaxed), 1);
    f.external.disconnect().await.unwrap();
    assert!(f.external.tools().await.is_empty());
    assert!(
        f.external
            .call(CallToolRequestParams::new("external_browser_open"))
            .await
            .is_err()
    );
    assert_eq!(f.peer.actions.load(Ordering::Relaxed), 1);
}
#[tokio::test]
async fn failed_probe_is_not_a_grant_and_disconnect_cancels_pending() {
    let f = Fixture::new().await;
    f.peer.reject.store(true, Ordering::Relaxed);
    f.external.connect().await.unwrap();
    let rejected = f.complete().await;
    assert_eq!(rejected["browser_ready"], false, "{rejected}");
    assert_eq!(rejected["last_error"]["code"], "BROWSER_TABS_FAILED");
    assert!(!rejected.to_string().contains("private fixture response"));
    assert!(f.external.tools().await.is_empty());
    f.external.disconnect().await.unwrap();
    f.peer.slow.store(true, Ordering::Relaxed);
    f.peer.reject.store(false, Ordering::Relaxed);
    f.external.connect().await.unwrap();
    f.external.disconnect().await.unwrap();
    let status = f.external.status().await.unwrap();
    assert_eq!(status["connected"], false);
    assert_eq!(status["connecting"], false);
    f.peer.enabled.store(false, Ordering::Relaxed);
    let disabled = f.external.connect().await.unwrap();
    assert_eq!(disabled["ok"], false);
    assert_eq!(disabled["phase"], "disabled");
}

#[tokio::test]
async fn external_resources_templates_and_prompts_keep_previous_namespace() {
    let fixture = Fixture::new().await;
    assert!(fixture.external.resources().await.unwrap().is_empty());
    assert!(
        fixture
            .external
            .resource_templates()
            .await
            .unwrap()
            .is_empty()
    );
    assert!(fixture.external.prompts().await.unwrap().is_empty());
    assert_eq!(fixture.peer.catalogs.load(Ordering::Relaxed), 0);
    fixture.external.connect().await.unwrap();
    let status = fixture.complete().await;
    assert_eq!(status["browser_ready"], true);
    assert_eq!(
        fixture.external.resources().await.unwrap()[0].uri,
        "fixture://external/document"
    );
    assert_eq!(
        fixture.external.resource_templates().await.unwrap()[0].uri_template,
        "fixture://external/items/{id}"
    );
    assert_eq!(
        fixture.external.prompts().await.unwrap()[0].name,
        "external_fixture_prompt"
    );
    let result = fixture
        .external
        .read_resource(
            serde_json::from_value(json!({"uri":"fixture://external/document"})).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(result).unwrap()["contents"][0]["uri"],
        "fixture://external/document"
    );
    let result = fixture
        .external
        .get_prompt(serde_json::from_value(json!({"name":"external_fixture_prompt"})).unwrap())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(result).unwrap()["messages"][0]["content"]["text"],
        "fixture prompt"
    );
    fixture.external.disconnect().await.unwrap();
    assert!(fixture.external.resources().await.unwrap().is_empty());
    assert!(
        fixture
            .external
            .get_prompt(serde_json::from_value(json!({"name":"external_fixture_prompt"})).unwrap())
            .await
            .is_err()
    );
}
