//! Isolated upstream fixture: two named Playwright sessions are independent.
//! No production Chrome/extension, credentials, or profile is touched.
use axum::Router;
use briareus_hand_core::ServiceIdentity;
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use briareus_playwright::{
    administration,
    cdp::Endpoint,
    external::ExternalPolicy,
    lifecycle::Deadlines,
    session_policy::{Configuration, Rights, Session, Store, TabRights},
    sessions::Sessions,
    settings::Settings,
};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde_json::{Value, json};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

#[derive(Clone)]
struct Peer(Arc<AtomicUsize>, Arc<tokio::sync::Mutex<(String, String)>>);
impl Default for Peer {
    fn default() -> Self {
        Self(
            Arc::new(AtomicUsize::new(0)),
            Arc::new(tokio::sync::Mutex::new((
                "Fixture".into(),
                "https://fixture.example/".into(),
            ))),
        )
    }
}
impl Peer {
    async fn navigate_reply(&self, request: CallToolRequestParams) -> Result<String, ErrorData> {
        let url = request
            .arguments
            .as_ref()
            .and_then(|map| map.get("url"))
            .and_then(Value::as_str)
            .ok_or_else(|| ErrorData::invalid_params("missing URL", None))?;
        *self.1.lock().await = ("Navigated".into(), url.into());
        Ok("### Result\nNavigation successful".into())
    }

    async fn reply_text(&self, request: CallToolRequestParams) -> Result<String, ErrorData> {
        match request.name.as_ref() {
            "browser_tabs" => {
                let current = self.1.lock().await;
                Ok(format!(
                    "### Result\n- 0: (current) [{}]({})",
                    current.0, current.1
                ))
            }
            "browser_navigate" => self.navigate_reply(request).await,
            _ => Err(ErrorData::invalid_params("unknown test method", None)),
        }
    }
}

impl ServerHandler for Peer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("managed-session-fixture", "1"))
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(ListToolsResult::with_all_items(vec![
            serde_json::from_value(json!({"name":"browser_tabs","inputSchema":{"type":"object"}}))
                .unwrap(),
            serde_json::from_value(
                json!({"name":"browser_navigate","inputSchema":{"type":"object"}}),
            )
            .unwrap(),
        ]))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let reply = self.reply_text(request).await?;
        Ok(CallToolResponse::Complete(CallToolResult::success(vec![
            ContentBlock::text(reply),
        ])))
    }
}
fn seed_configuration() -> Configuration {
    Configuration {
        agent_session_creation_enabled: true,
        ..Configuration::default()
    }
}

async fn initialize_fixture_policy(pool: &SqlitePool) {
    sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
        .bind(serde_json::to_string(&seed_configuration()).unwrap())
        .execute(pool)
        .await
        .unwrap();
}

fn fixture_deadlines() -> Deadlines {
    Deadlines {
        connect: Duration::from_secs(3),
        startup: Duration::from_secs(4),
        reconnect_backoff: Duration::from_secs(10),
    }
}

async fn storage(path: &Path) -> Store {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool: SqlitePool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap();
    initialize_fixture_policy(&pool).await;
    Store::Sqlite(pool)
}
fn settings(root: &Path) -> Settings {
    Settings {
        cdp_url: "http://127.0.0.1:9222".into(),
        endpoint: Endpoint::parse("http://127.0.0.1:9222").unwrap(),
        control_url: "http://127.0.0.1:9001/RPC2".into(),
        control_token: "fixture".into(),
        workspace: root.into(),
        profile_dir: root.join("profile"),
        transfer_dir: root.join("transfers"),
        executable_path: "/usr/bin/chromium".into(),
        timezone: "UTC".into(),
        timeout: Duration::from_secs(3),
        click_timeout: Duration::from_secs(3),
        deadlines: fixture_deadlines(),
        developer_sync_timeout: Duration::from_secs(2),
        idle_cleanup_interval: Duration::from_secs(10),
        max_snapshot_text_chars: 4000,
        max_snapshot_elements: 50,
    }
}
async fn ready(sessions: &Sessions, id: &str) {
    tokio::time::timeout(Duration::from_secs(7), async {
        loop {
            let status = sessions.status(id).await.unwrap();
            if status["connecting"] == false {
                assert_eq!(status["browser_ready"], true, "{status}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

struct ManagedFixture {
    root: tempfile::TempDir,
    store: Store,
    sessions: Sessions,
    peer: Peer,
    upstream: tokio::task::JoinHandle<()>,
}

impl Drop for ManagedFixture {
    fn drop(&mut self) {
        self.upstream.abort();
    }
}

fn retired_unnamed_external() -> ExternalPolicy {
    ExternalPolicy {
        external_enabled: false,
        external_mcp_url: String::new(),
        call_timeout_seconds: 300,
        auto_disconnect_enabled: false,
        idle_timeout_seconds: 300,
        profile_dir_name: "Default".into(),
        extension_token_configured: false,
    }
}

async fn peer_server() -> (Peer, String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let peer = Peer::default();
    let app: Router = private_mcp_router(
        peer.clone(),
        ServiceIdentity::new("playwright", "Fixture", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (peer, url, upstream)
}

async fn configure_named_store(store: &Store, url: String, retired: bool) {
    let mut config = store.read().await.unwrap();
    config.external_mcp_url = url;
    if retired {
        config.external_runtime_policy = Some(retired_unnamed_external());
        config.session_defaults.developer = false;
        config.session_defaults.files = false;
        config.session_defaults.unsafe_code = false;
    }
    store.replace(config).await.unwrap();
}

impl ManagedFixture {
    async fn new(filename: &str, retired: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let (peer, url, upstream) = peer_server().await;
        let store = storage(&root.path().join(filename)).await;
        configure_named_store(&store, url, retired).await;
        let sessions = Sessions::new(store.clone());
        Self {
            root,
            store,
            sessions,
            peer,
            upstream,
        }
    }

    fn settings(&self) -> Settings {
        settings(self.root.path())
    }

    async fn create_ready(&self, label: &str) -> Session {
        let session = self.sessions.create(label.into(), None).await.unwrap();
        self.sessions.connect(&session.id).await.unwrap();
        ready(&self.sessions, &session.id).await;
        session
    }

    async fn pages(&self, id: &str) -> Value {
        self.sessions
            .call(id, "browser_pages", json!({}), &self.settings())
            .await
            .unwrap()
            .structured_content
            .unwrap()
    }

    async fn page_id(&self, id: &str) -> String {
        self.pages(id).await["pages"][0]["page_id"]
            .as_str()
            .unwrap()
            .into()
    }

    async fn revoke_read(&self, id: &str, page_id: &str) {
        let mut config = self.store.read().await.unwrap();
        config
            .sessions
            .iter_mut()
            .find(|session| session.id == id)
            .unwrap()
            .tabs
            .push(TabRights {
                page_id: page_id.into(),
                rights: Rights {
                    read: false,
                    ..Rights::default()
                },
            });
        self.store.replace(config).await.unwrap();
    }
}

async fn create_isolated_sessions(f: &ManagedFixture) -> (Session, Session) {
    let a = f.sessions.create("Agent A".into(), None).await.unwrap();
    let b = f.sessions.create("Agent B".into(), None).await.unwrap();
    assert_eq!(f.sessions.list().await.unwrap()["count"], 2);
    let elevated = Rights {
        developer: true,
        unsafe_code: true,
        ..Rights::default()
    };
    let bounded = f
        .sessions
        .create("Privileged request".into(), Some(elevated))
        .await
        .unwrap();
    assert!(bounded.rights.developer && bounded.rights.unsafe_code);
    assert!(a.rights.files && a.rights.developer && a.rights.unsafe_code);
    assert!(b.rights.files && b.rights.developer && b.rights.unsafe_code);
    (a, b)
}

async fn assert_independent_connects(f: &ManagedFixture, a: &Session, b: &Session) {
    let (a_result, b_result) = tokio::join!(f.sessions.connect(&a.id), f.sessions.connect(&b.id));
    assert!(a_result.unwrap()["connecting"].as_bool().is_some());
    assert!(b_result.unwrap()["connecting"].as_bool().is_some());
    ready(&f.sessions, &a.id).await;
    ready(&f.sessions, &b.id).await;
    assert_eq!(
        f.sessions.status(&a.id).await.unwrap()["session_connect_count"],
        1
    );
    assert_eq!(
        f.sessions.status(&b.id).await.unwrap()["session_connect_count"],
        1
    );
    assert_eq!(
        f.peer.0.load(Ordering::SeqCst),
        2,
        "each managed session must initialize its own upstream client"
    );
}

async fn assert_isolated_page_handles(f: &ManagedFixture, a: &Session, b: &Session) -> String {
    let a_page = f.page_id(&a.id).await;
    let b_page = f.page_id(&b.id).await;
    assert_ne!(a_page, b_page, "page handles must be isolated by session");
    a_page
}

async fn assert_read_revocation(f: &ManagedFixture, a: &Session, b: &Session, page: &str) {
    let hidden = f.pages(&a.id).await;
    assert_eq!(
        hidden["count"], 0,
        "revocation must hide the tab on the next call"
    );
    assert_eq!(f.pages(&b.id).await["count"], 1);
    assert!(
        f.sessions
            .call(
                &a.id,
                "browser_snapshot",
                json!({"page_id":page}),
                &f.settings()
            )
            .await
            .is_err()
    );
}

async fn open_owned_page(f: &ManagedFixture, id: &str, page: &str) -> Value {
    f.sessions
        .call(
            id,
            "browser_open",
            json!({"page_id":page,"url":"https://owned.fixture.example/"}),
            &f.settings(),
        )
        .await
        .unwrap()
        .structured_content
        .unwrap()
}

async fn assert_tab_identity_denial(f: &ManagedFixture, id: &str, tool: &str, args: Value) {
    assert!(matches!(
        f.sessions.call(id, tool, args, &f.settings()).await,
        Err(briareus_playwright::sessions::SessionError::TabIdentityChanged)
    ));
}

async fn assert_owner_navigation_keeps_revocation(f: &ManagedFixture, id: &str, page: &str) {
    let navigated = open_owned_page(f, id, page).await;
    assert_eq!(navigated["page_id"], page);
    assert_eq!(
        f.pages(id).await["count"],
        0,
        "an owned navigation must not clear the per-tab Read revocation"
    );
}

async fn assert_external_drift_fences_session(f: &ManagedFixture, id: &str) {
    *f.peer.1.lock().await = (
        "Changed externally".into(),
        "https://changed.externally.example/".into(),
    );
    assert_tab_identity_denial(f, id, "browser_pages", json!({})).await;
    assert_tab_identity_denial(
        f,
        id,
        "browser_open",
        json!({"url":"https://bypass.example/"}),
    )
    .await;
}

async fn assert_explicit_rebind(f: &ManagedFixture, id: &str, previous: &str) -> String {
    let inventory = f.sessions.managed_pages(id, &f.settings()).await.unwrap();
    let replacement = inventory["pages"][0]["page_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(replacement, previous);
    let mut config = f.store.read().await.unwrap();
    config.sessions[0].tabs[0].page_id = replacement.clone();
    f.store.replace(config).await.unwrap();
    assert_eq!(
        f.pages(id).await["count"],
        0,
        "read remains revoked after the explicit administrative rebind"
    );
    replacement
}

async fn assert_recovered_after_override_removed(f: &ManagedFixture, id: &str, replacement: &str) {
    let mut config = f.store.read().await.unwrap();
    config.sessions[0].tabs.clear();
    f.store.replace(config).await.unwrap();
    let recovered = f.pages(id).await;
    assert_eq!(recovered["count"], 1);
    assert_eq!(recovered["pages"][0]["page_id"], replacement);
}

#[tokio::test]
async fn two_named_connections_have_isolated_inventory_and_mutable_rights() {
    let f = ManagedFixture::new("managed.sqlite", true).await;
    let (a, b) = create_isolated_sessions(&f).await;
    assert_independent_connects(&f, &a, &b).await;
    let a_page = assert_isolated_page_handles(&f, &a, &b).await;
    f.revoke_read(&a.id, &a_page).await;
    assert_read_revocation(&f, &a, &b, &a_page).await;
    f.sessions.disconnect(&a.id).await.unwrap();
    assert_eq!(
        f.sessions.status(&b.id).await.unwrap()["browser_ready"],
        true
    );
}

#[tokio::test]
async fn tab_rights_survive_owned_navigation_and_fail_closed_on_unverified_changes() {
    let f = ManagedFixture::new("tab-policy.sqlite", false).await;
    let session = f.create_ready("Restricted tab").await;
    let original = f.page_id(&session.id).await;
    f.revoke_read(&session.id, &original).await;
    assert_owner_navigation_keeps_revocation(&f, &session.id, &original).await;
    assert_external_drift_fences_session(&f, &session.id).await;
    let replacement = assert_explicit_rebind(&f, &session.id, &original).await;
    assert_recovered_after_override_removed(&f, &session.id, &replacement).await;
    f.sessions.disconnect(&session.id).await.unwrap();
}

const ADMIN_TOKEN: &str = "private-test-token";

struct AdminHttpFixture {
    _root: tempfile::TempDir,
    store: Store,
    http: reqwest::Client,
    url: String,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for AdminHttpFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl AdminHttpFixture {
    async fn serve_http(store: Store, root: &Path) -> (String, tokio::task::JoinHandle<()>) {
        let sessions = Sessions::new(store);
        let app = administration::router(sessions, settings(root), ADMIN_TOKEN).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}{}",
            listener.local_addr().unwrap(),
            administration::PATH
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (url, server)
    }

    fn assert_session_rights(body: &Value) {
        for key in [
            "read",
            "navigate",
            "interact",
            "developer",
            "files",
            "unsafe_code",
        ] {
            assert_eq!(
                body["rights"][key], true,
                "new session must enable {key} by default"
            );
        }
    }

    async fn delete_revision(&self, url: &str, revision: i32) -> reqwest::Response {
        self.authenticated(self.http.delete(url))
            .json(&json!({"revision":revision}))
            .send()
            .await
            .unwrap()
    }

    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let store = storage(&root.path().join("managed.sqlite")).await;
        let (url, server) = Self::serve_http(store.clone(), root.path()).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        Self {
            _root: root,
            store,
            http,
            url,
            server,
        }
    }

    fn authenticated(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request.bearer_auth(ADMIN_TOKEN)
    }

    async fn config(&self) -> Configuration {
        self.authenticated(self.http.get(&self.url))
            .send()
            .await
            .unwrap()
            .json::<Configuration>()
            .await
            .unwrap()
    }

    async fn update(&self, update: &Configuration) -> reqwest::Response {
        self.authenticated(self.http.put(&self.url))
            .json(update)
            .send()
            .await
            .unwrap()
    }

    async fn creation(&self, revision: i32, enabled: bool) -> Configuration {
        let url = format!("{}/creation-policy", self.url);
        let result = self
            .authenticated(self.http.put(url))
            .json(&json!({"revision":revision,"enabled":enabled}))
            .send()
            .await
            .unwrap();
        assert_eq!(result.status(), reqwest::StatusCode::OK);
        result.json().await.unwrap()
    }

    async fn window(&self, revision: i32, enabled: bool) -> reqwest::Response {
        let url = format!("{}/creation-window", self.url);
        self.authenticated(self.http.post(url))
            .json(&json!({"revision":revision,"enabled":enabled}))
            .send()
            .await
            .unwrap()
    }

    fn session_url(&self, id: &str) -> String {
        format!("{}/sessions/{id}", self.url)
    }

    async fn session(&self, id: &str) -> Value {
        self.authenticated(self.http.get(self.session_url(id)))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn assert_default_session(&self) -> String {
        let created = self
            .store
            .create_session("Operator".into(), None)
            .await
            .unwrap();
        let body = serde_json::to_value(created).unwrap();
        let id = body["id"].as_str().unwrap();
        assert!(id.starts_with("bs_"));
        assert_eq!(body["auto_connect"], true);
        Self::assert_session_rights(&body);
        id.into()
    }

    async fn assert_managed_editor(&self, id: &str) -> i32 {
        let session_url = self.session_url(id);
        let unauthorized = self.http.get(&session_url).send().await.unwrap();
        assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);
        let fetched = self.session(id).await;
        assert_eq!(fetched["id"], id);
        let original = self.config().await;
        let mut edited = fetched;
        edited["label"] = json!("Edited session");
        edited["auto_connect"] = json!(false);
        edited["connection_armed"] = json!(true);
        edited["rights"]["unsafe_code"] = json!(false);
        self.assert_saved_editor(id, original.revision, edited)
            .await;
        original.revision
    }

    async fn assert_saved_editor(&self, id: &str, revision: i32, edited: Value) {
        let response = self
            .authenticated(self.http.put(self.session_url(id)))
            .json(&json!({"revision":revision,"session":edited}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let updated: Value = response.json().await.unwrap();
        assert_eq!(updated["label"], "Edited session");
        assert_eq!(updated["auto_connect"], false);
        assert_eq!(updated["connection_armed"], true);
        assert_eq!(updated["rights"]["unsafe_code"], false);
    }

    async fn assert_session_deletion(&self, id: &str, old_revision: i32) {
        let url = self.session_url(id);
        let stale = self.delete_revision(&url, old_revision).await;
        assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);
        let revision = self.config().await.revision;
        let deleted = self.delete_revision(&url, revision).await;
        assert_eq!(deleted.status(), reqwest::StatusCode::OK);
        let missing = self
            .authenticated(self.http.get(&url))
            .send()
            .await
            .unwrap();
        assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    }
}

async fn assert_management_auth_and_revision(f: &AdminHttpFixture) {
    let unauthorized = f.http.get(&f.url).send().await.unwrap();
    assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);
    let original = f.config().await;
    assert_eq!(original.revision, 1);
    let update = Configuration {
        prompt_english: "Use Internal unless the user specifically requests External.".into(),
        ..original
    };
    let success = f.update(&update).await;
    assert_eq!(success.status(), reqwest::StatusCode::OK);
    assert_eq!(success.json::<Configuration>().await.unwrap().revision, 2);
    assert_eq!(
        f.update(&update).await.status(),
        reqwest::StatusCode::CONFLICT
    );
}

async fn assert_panel_cannot_create_agent_session(f: &AdminHttpFixture) {
    let response = f
        .authenticated(f.http.post(format!("{}/sessions", f.url)))
        .json(&json!({"label":"Operator"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
}

async fn assert_creation_window_and_global_gate(f: &AdminHttpFixture) {
    let current = f.config().await;
    assert!(current.agent_session_creation_enabled);
    let disabled = f.creation(current.revision, false).await;
    assert!(!disabled.agent_session_creation_enabled);
    let enabled = f.creation(disabled.revision, true).await;
    assert!(enabled.agent_session_creation_enabled);
    let rejected = f.window(enabled.revision, true).await;
    assert_eq!(rejected.status(), reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    let stopped = f.creation(enabled.revision, false).await;
    let window = f.window(stopped.revision, true).await;
    assert_eq!(window.status(), reqwest::StatusCode::OK);
    let admitted: Configuration = window.json().await.unwrap();
    assert!(admitted.creation_window_until.unwrap() > chrono::Utc::now().timestamp());
}

#[tokio::test]
async fn management_http_requires_token_and_rejects_stale_revisions() {
    let f = AdminHttpFixture::new().await;
    assert_management_auth_and_revision(&f).await;
    assert_panel_cannot_create_agent_session(&f).await;
    assert_creation_window_and_global_gate(&f).await;
    let id = f.assert_default_session().await;
    let revision = f.assert_managed_editor(&id).await;
    f.assert_session_deletion(&id, revision).await;
}
