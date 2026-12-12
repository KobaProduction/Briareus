//! Real Streamable HTTP external peer with owner-local SQLite policy.
//! No upstream connection is made by ordinary status/catalog discovery.
use briareus_hand_core::ServiceIdentity;
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_playwright::{
    external::{External, ExternalPolicy, PolicyClient},
    session_policy::{Configuration, Store},
};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use sqlx::sqlite::SqlitePoolOptions;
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
    stall_probe: AtomicBool,
    stall_action: AtomicBool,
}
#[derive(Clone)]
struct Peer(Arc<PeerState>);
async fn upstream_tabs_reply(state: &PeerState) -> CallToolResult {
    state.probes.fetch_add(1, Ordering::Relaxed);
    if state.stall_probe.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(1300)).await;
    } else if state.slow.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    if state.reject.load(Ordering::Relaxed) {
        CallToolResult::error(vec![ContentBlock::text("private fixture response")])
    } else {
        CallToolResult::success(vec![ContentBlock::text("tabs listed")])
    }
}

async fn upstream_action_reply(state: &PeerState) -> CallToolResult {
    state.actions.fetch_add(1, Ordering::Relaxed);
    if state.stall_action.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(1300)).await;
    }
    CallToolResult::success(vec![ContentBlock::text("external action")])
}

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
        let reply = if request.name == "browser_tabs" {
            upstream_tabs_reply(&self.0).await
        } else {
            upstream_action_reply(&self.0).await
        };
        Ok(CallToolResponse::Complete(reply))
    }
}
struct Fixture {
    external: External,
    store: Store,
    peer: Arc<PeerState>,
    server: tokio::task::JoinHandle<()>,
}
async fn start_fixture_peer(peer: Arc<PeerState>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = private_mcp_router(
        Peer(peer),
        ServiceIdentity::new("playwright", "Fixture", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    (base, server)
}

fn fixture_external_policy(base: &str) -> ExternalPolicy {
    ExternalPolicy {
        external_enabled: true,
        external_mcp_url: format!("{base}/mcp?fixture=private-value"),
        call_timeout_seconds: 5,
        auto_disconnect_enabled: false,
        idle_timeout_seconds: 300,
        profile_dir_name: "Default".into(),
        extension_token_configured: false,
    }
}

async fn fixture_policy_store(base: &str) -> Store {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
        .execute(&pool).await.unwrap();
    let config = Configuration {
        external_runtime_policy: Some(fixture_external_policy(base)),
        ..Configuration::default()
    };
    sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
        .bind(serde_json::to_string(&config).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    Store::Sqlite(pool)
}

impl Fixture {
    async fn new() -> Self {
        let peer = Arc::new(PeerState::default());
        let (base, server) = start_fixture_peer(peer.clone()).await;
        let store = fixture_policy_store(&base).await;
        let external = External::new(PolicyClient::managed(store.clone()));
        Self {
            external,
            store,
            peer,
            server,
        }
    }
    async fn change_policy(&self, edit: impl FnOnce(&mut ExternalPolicy)) {
        let mut config = self.store.read().await.unwrap();
        edit(config.external_runtime_policy.as_mut().unwrap());
        self.store.replace(config).await.unwrap();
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

async fn assert_no_implicit_connect(f: &Fixture) {
    let status = f.external.status().await.unwrap();
    assert_eq!(status["connected"], false);
    assert!(!status.to_string().contains("private-value"));
    assert!(f.external.tools().await.is_empty());
    assert_eq!(f.peer.catalogs.load(Ordering::Relaxed), 0);
}

async fn assert_connected_catalog(f: &Fixture) {
    let (a, b) = tokio::join!(f.external.connect(), f.external.connect());
    assert_eq!(a.unwrap()["connecting"], true);
    assert_eq!(b.unwrap()["connecting"], true);
    let ready = f.complete().await;
    assert_eq!(ready["browser_ready"], true, "{ready}");
    assert_eq!(ready["grant_state"], "unverified");
    assert_eq!(f.peer.probes.load(Ordering::Relaxed), 1);
    let tools = f.external.tools().await;
    assert_eq!(tools.len(), 2);
    assert!(tools.iter().all(|tool| tool.name.starts_with("external_")));
}

async fn assert_approved_call(f: &Fixture) {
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
}

async fn assert_disconnected_call_rejected(f: &Fixture) {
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
async fn explicit_connect_and_namespace_without_implicit_sessions() {
    let f = Fixture::new().await;
    f.peer.slow.store(true, Ordering::Relaxed);
    assert_no_implicit_connect(&f).await;
    assert_connected_catalog(&f).await;
    assert_approved_call(&f).await;
    assert_disconnected_call_rejected(&f).await;
}

async fn assert_failed_tab_probe(fixture: &Fixture) {
    fixture.peer.stall_probe.store(true, Ordering::Relaxed);
    fixture.external.connect().await.unwrap();
    let failed = fixture.complete().await;
    assert_eq!(failed["last_error"]["code"], "UPSTREAM_TIMEOUT", "{failed}");
    assert_eq!(failed["last_error"]["stage"], "tabs_list");
    assert_eq!(failed["connected"], true, "{failed}");
    assert_eq!(failed["browser_ready"], false);
    assert_eq!(failed["session_connect_count"], 1);
}

async fn assert_revalidated_probe(fixture: &Fixture) {
    fixture.peer.stall_probe.store(false, Ordering::Relaxed);
    fixture.external.connect().await.unwrap();
    let recovered = fixture.complete().await;
    assert_eq!(recovered["browser_ready"], true, "{recovered}");
    assert_eq!(recovered["session_connect_count"], 1, "{recovered}");
    assert_eq!(fixture.peer.catalogs.load(Ordering::Relaxed), 2);
    assert_eq!(fixture.peer.probes.load(Ordering::Relaxed), 2);
}

async fn assert_fenced_action_timeout(fixture: &Fixture) {
    fixture.peer.stall_action.store(true, Ordering::Relaxed);
    let result = fixture
        .external
        .call(CallToolRequestParams::new("external_browser_open"))
        .await;
    assert!(matches!(
        result,
        Err(briareus_playwright::external::ExternalError::Timeout)
    ));
    assert_eq!(fixture.peer.actions.load(Ordering::Relaxed), 1);
    let status = fixture.external.status().await.unwrap();
    assert_eq!(status["connected"], true, "{status}");
    assert_eq!(status["browser_ready"], false, "{status}");
    assert_eq!(status["session_connect_count"], 1);
    assert!(fixture.external.tools().await.is_empty());
}

async fn assert_revalidation_does_not_replay(fixture: &Fixture) {
    fixture.peer.stall_action.store(false, Ordering::Relaxed);
    fixture.external.connect().await.unwrap();
    let recovered = fixture.complete().await;
    assert_eq!(recovered["browser_ready"], true, "{recovered}");
    assert_eq!(recovered["session_connect_count"], 1, "{recovered}");
    assert_eq!(fixture.peer.actions.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn failed_tab_probe_reuses_existing_mcp_session_without_new_approval() {
    let fixture = Fixture::new().await;
    fixture
        .change_policy(|policy| policy.call_timeout_seconds = 1)
        .await;
    assert_failed_tab_probe(&fixture).await;
    assert_revalidated_probe(&fixture).await;
}

#[tokio::test]
async fn timed_out_action_is_not_replayed_and_same_session_can_be_revalidated() {
    let fixture = Fixture::new().await;
    fixture
        .change_policy(|policy| policy.call_timeout_seconds = 1)
        .await;
    fixture.external.connect().await.unwrap();
    assert_eq!(fixture.complete().await["browser_ready"], true);
    assert_fenced_action_timeout(&fixture).await;
    assert_revalidation_does_not_replay(&fixture).await;
}

async fn assert_display_policy_keeps_transport(fixture: &Fixture) {
    fixture
        .change_policy(|policy| policy.extension_token_configured = true)
        .await;
    fixture
        .change_policy(|policy| policy.call_timeout_seconds = 1)
        .await;
    let status = fixture.external.status().await.unwrap();
    assert_eq!(status["extension_token_configured"], true);
    assert_eq!(status["browser_ready"], true, "{status}");
    assert_eq!(status["session_connect_count"], 1);
}

async fn assert_reused_transport_is_not_recreated(fixture: &Fixture) {
    let connect = fixture.external.connect().await.unwrap();
    assert_eq!(connect["ok"], true, "{connect}");
    assert_eq!(connect["session_connect_count"], 1);
    let result = fixture
        .external
        .call(CallToolRequestParams::new("external_browser_open"))
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true));
    assert_eq!(fixture.peer.actions.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.peer.catalogs.load(Ordering::Relaxed), 1);
}

async fn assert_rejected_tabs_are_not_grants(f: &Fixture) {
    f.peer.reject.store(true, Ordering::Relaxed);
    f.external.connect().await.unwrap();
    let rejected = f.complete().await;
    assert_eq!(rejected["browser_ready"], false, "{rejected}");
    assert_eq!(rejected["last_error"]["code"], "BROWSER_TABS_FAILED");
    assert!(!rejected.to_string().contains("private fixture response"));
    assert!(f.external.tools().await.is_empty());
}

async fn assert_disconnected_probe_cannot_publish_grants(f: &Fixture) {
    f.external.disconnect().await.unwrap();
    f.peer.slow.store(true, Ordering::Relaxed);
    f.peer.reject.store(false, Ordering::Relaxed);
    f.external.connect().await.unwrap();
    f.external.disconnect().await.unwrap();
    let status = f.external.status().await.unwrap();
    assert_eq!(status["connected"], false);
    assert_eq!(status["connecting"], false);
    f.change_policy(|policy| policy.external_enabled = false)
        .await;
    let disabled = f.external.connect().await.unwrap();
    assert_eq!(disabled["ok"], false);
    assert_eq!(disabled["phase"], "disabled");
}

#[tokio::test]
async fn metadata_and_deadline_updates_do_not_drop_approved_session() {
    let fixture = Fixture::new().await;
    fixture.external.connect().await.unwrap();
    let before = fixture.complete().await;
    assert_eq!(before["session_connect_count"], 1);
    assert_display_policy_keeps_transport(&fixture).await;
    assert_reused_transport_is_not_recreated(&fixture).await;
}
#[tokio::test]
async fn failed_probe_is_not_a_grant_and_disconnect_cancels_pending() {
    let f = Fixture::new().await;
    assert_rejected_tabs_are_not_grants(&f).await;
    assert_disconnected_probe_cannot_publish_grants(&f).await;
}

async fn assert_unconnected_namespaces_are_empty(fixture: &Fixture) {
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
}

async fn assert_connected_namespaces(fixture: &Fixture) {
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
}

async fn assert_external_resource_content(fixture: &Fixture) {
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
}

async fn assert_external_prompt_content(fixture: &Fixture) {
    let result = fixture
        .external
        .get_prompt(serde_json::from_value(json!({"name":"external_fixture_prompt"})).unwrap())
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(result).unwrap()["messages"][0]["content"]["text"],
        "fixture prompt"
    );
}

async fn assert_disconnected_namespace_is_hidden(fixture: &Fixture) {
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

#[tokio::test]
async fn external_resources_templates_and_prompts_keep_previous_namespace() {
    let fixture = Fixture::new().await;
    assert_unconnected_namespaces_are_empty(&fixture).await;
    assert_connected_namespaces(&fixture).await;
    assert_external_resource_content(&fixture).await;
    assert_external_prompt_content(&fixture).await;
    assert_disconnected_namespace_is_hidden(&fixture).await;
}
