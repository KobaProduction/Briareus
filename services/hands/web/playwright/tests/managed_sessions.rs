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
    session_policy::{Configuration, Rights, Store, TabRights},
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
        let text = match request.name.as_ref() {
            "browser_tabs" => {
                let current = self.1.lock().await;
                format!("### Result\n- 0: (current) [{}]({})", current.0, current.1)
            }
            "browser_navigate" => {
                let url = request
                    .arguments
                    .as_ref()
                    .and_then(|map| map.get("url"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| ErrorData::invalid_params("missing URL", None))?;
                *self.1.lock().await = ("Navigated".into(), url.into());
                "### Result\nNavigation successful".into()
            }
            _ => return Err(ErrorData::invalid_params("unknown test method", None)),
        };
        Ok(CallToolResponse::Complete(CallToolResult::success(vec![
            ContentBlock::text(text),
        ])))
    }
}
async fn storage(path: &Path) -> Store {
    let pool: SqlitePool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
        .bind(
            serde_json::to_string(&Configuration {
                agent_session_creation_enabled: true,
                ..Configuration::default()
            })
            .unwrap(),
        )
        .execute(&pool)
        .await
        .unwrap();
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
        deadlines: Deadlines {
            connect: Duration::from_secs(3),
            startup: Duration::from_secs(4),
            reconnect_backoff: Duration::from_secs(10),
        },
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
#[tokio::test]
async fn two_named_connections_have_isolated_inventory_and_mutable_rights() {
    let root = tempfile::tempdir().unwrap();
    let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}/mcp", upstream_listener.local_addr().unwrap());
    let peer = Peer::default();
    let upstream: Router = private_mcp_router(
        peer.clone(),
        ServiceIdentity::new("playwright", "Fixture", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let upstream_task =
        tokio::spawn(async move { axum::serve(upstream_listener, upstream).await.unwrap() });
    let store = storage(&root.path().join("managed.sqlite")).await;
    let mut config = store.read().await.unwrap();
    config.external_mcp_url = upstream_url;
    // The retired unnamed External connector remains disabled, while the
    // separately authorized named sessions use their own upstream endpoint.
    config.external_runtime_policy = Some(ExternalPolicy {
        external_enabled: false,
        external_mcp_url: String::new(),
        call_timeout_seconds: 300,
        auto_disconnect_enabled: false,
        idle_timeout_seconds: 300,
        profile_dir_name: "Default".into(),
        extension_token_configured: false,
    });
    // Retain legacy restrictive defaults for data compatibility. New session
    // rights are granted explicitly and do not inherit stale global defaults.
    config.session_defaults.developer = false;
    config.session_defaults.files = false;
    config.session_defaults.unsafe_code = false;
    store.replace(config).await.unwrap();
    let sessions = Sessions::new(store.clone());
    let a = sessions.create("Agent A".into(), None).await.unwrap();
    let b = sessions.create("Agent B".into(), None).await.unwrap();
    assert_eq!(sessions.list().await.unwrap()["count"], 2);
    let elevated = Rights {
        developer: true,
        unsafe_code: true,
        ..Rights::default()
    };
    let bounded = sessions
        .create("Privileged request".into(), Some(elevated))
        .await
        .unwrap();
    assert!(bounded.rights.developer);
    assert!(bounded.rights.unsafe_code);
    assert!(a.rights.files && a.rights.developer && a.rights.unsafe_code);
    assert!(b.rights.files && b.rights.developer && b.rights.unsafe_code);

    let (a_connect, b_connect) = tokio::join!(sessions.connect(&a.id), sessions.connect(&b.id));
    assert!(a_connect.unwrap()["connecting"].as_bool().is_some());
    assert!(b_connect.unwrap()["connecting"].as_bool().is_some());
    ready(&sessions, &a.id).await;
    ready(&sessions, &b.id).await;
    assert_eq!(
        sessions.status(&a.id).await.unwrap()["session_connect_count"],
        1
    );
    assert_eq!(
        sessions.status(&b.id).await.unwrap()["session_connect_count"],
        1
    );
    assert_eq!(
        peer.0.load(Ordering::SeqCst),
        2,
        "each managed session must initialize its own upstream client"
    );

    let settings = settings(root.path());
    let a_pages = sessions
        .call(&a.id, "browser_pages", json!({}), &settings)
        .await
        .unwrap()
        .structured_content
        .unwrap();
    let b_pages = sessions
        .call(&b.id, "browser_pages", json!({}), &settings)
        .await
        .unwrap()
        .structured_content
        .unwrap();
    let a_page = a_pages["pages"][0]["page_id"].as_str().unwrap().to_owned();
    let b_page = b_pages["pages"][0]["page_id"].as_str().unwrap().to_owned();
    assert_ne!(a_page, b_page, "page handles must be isolated by session");

    let mut config = store.read().await.unwrap();
    config
        .sessions
        .iter_mut()
        .find(|session| session.id == a.id)
        .unwrap()
        .tabs
        .push(TabRights {
            page_id: a_page.clone(),
            rights: Rights {
                read: false,
                ..Rights::default()
            },
        });
    store.replace(config).await.unwrap();
    let hidden = sessions
        .call(&a.id, "browser_pages", json!({}), &settings)
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(
        hidden["count"], 0,
        "revocation must hide the tab on the next call"
    );
    assert_eq!(
        sessions
            .call(&b.id, "browser_pages", json!({}), &settings)
            .await
            .unwrap()
            .structured_content
            .unwrap()["count"],
        1
    );
    assert!(
        sessions
            .call(
                &a.id,
                "browser_snapshot",
                json!({"page_id":a_page}),
                &settings
            )
            .await
            .is_err()
    );
    sessions.disconnect(&a.id).await.unwrap();
    assert_eq!(sessions.status(&b.id).await.unwrap()["browser_ready"], true);
    upstream_task.abort();
}

#[tokio::test]
async fn tab_rights_survive_owned_navigation_and_fail_closed_on_unverified_changes() {
    let root = tempfile::tempdir().unwrap();
    let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_url = format!("http://{}/mcp", upstream_listener.local_addr().unwrap());
    let peer = Peer::default();
    let upstream = private_mcp_router(
        peer.clone(),
        ServiceIdentity::new("playwright", "Fixture", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let upstream_task =
        tokio::spawn(async move { axum::serve(upstream_listener, upstream).await.unwrap() });

    let store = storage(&root.path().join("tab-policy.sqlite")).await;
    let mut config = store.read().await.unwrap();
    config.external_mcp_url = upstream_url;
    store.replace(config).await.unwrap();
    let sessions = Sessions::new(store.clone());
    let session = sessions
        .create("Restricted tab".into(), None)
        .await
        .unwrap();
    sessions.connect(&session.id).await.unwrap();
    ready(&sessions, &session.id).await;
    let settings = settings(root.path());

    let pages = sessions
        .call(&session.id, "browser_pages", json!({}), &settings)
        .await
        .unwrap()
        .structured_content
        .unwrap();
    let original = pages["pages"][0]["page_id"].as_str().unwrap().to_owned();

    let mut config = store.read().await.unwrap();
    config.sessions[0].tabs.push(TabRights {
        page_id: original.clone(),
        rights: Rights {
            read: false,
            ..Rights::default()
        },
    });
    store.replace(config).await.unwrap();

    // Navigation through the authorized page handle is allowed, but it
    // must not exchange a restricted tab for a new, unrestricted handle.
    let navigated = sessions
        .call(
            &session.id,
            "browser_open",
            json!({"page_id":original,"url":"https://owned.fixture.example/"}),
            &settings,
        )
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(navigated["page_id"], original);
    assert_eq!(
        sessions
            .call(&session.id, "browser_pages", json!({}), &settings)
            .await
            .unwrap()
            .structured_content
            .unwrap()["count"],
        0,
        "an owned navigation must not clear the per-tab Read revocation"
    );

    // A user/extension navigates the tab behind the agent's back. Upstream
    // has no physical tab ID, so a newly observed handle cannot be trusted
    // to inherit the missing override automatically.
    *peer.1.lock().await = (
        "Changed externally".into(),
        "https://changed.externally.example/".into(),
    );
    assert!(matches!(
        sessions
            .call(&session.id, "browser_pages", json!({}), &settings)
            .await,
        Err(briareus_playwright::sessions::SessionError::TabIdentityChanged)
    ));
    assert!(matches!(
        sessions
            .call(
                &session.id,
                "browser_open",
                json!({"url":"https://bypass.example/"}),
                &settings,
            )
            .await,
        Err(briareus_playwright::sessions::SessionError::TabIdentityChanged)
    ));

    // The administrative inventory is still readable so an authenticated
    // operator can deliberately rebind the restriction to the new handle.
    let inventory = sessions
        .managed_pages(&session.id, &settings)
        .await
        .unwrap();
    let replacement = inventory["pages"][0]["page_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(replacement, original);
    let mut config = store.read().await.unwrap();
    config.sessions[0].tabs[0].page_id = replacement.clone();
    store.replace(config).await.unwrap();
    assert_eq!(
        sessions
            .call(&session.id, "browser_pages", json!({}), &settings)
            .await
            .unwrap()
            .structured_content
            .unwrap()["count"],
        0,
        "read remains revoked after the explicit administrative rebind"
    );

    // Removing the override restores the session's default permissions.
    let mut config = store.read().await.unwrap();
    config.sessions[0].tabs.clear();
    store.replace(config).await.unwrap();
    let recovered = sessions
        .call(&session.id, "browser_pages", json!({}), &settings)
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(recovered["count"], 1);
    assert_eq!(recovered["pages"][0]["page_id"], replacement);
    sessions.disconnect(&session.id).await.unwrap();
    upstream_task.abort();
}

#[tokio::test]
async fn management_http_requires_token_and_rejects_stale_revisions() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root.path().join("managed.sqlite")).await;
    let store_for_test = store.clone();
    let sessions = Sessions::new(store);
    let app =
        administration::router(sessions, settings(root.path()), "private-test-token").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{base}{}", administration::PATH);
    assert_eq!(
        http.get(&url).send().await.unwrap().status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    let original = http
        .get(&url)
        .bearer_auth("private-test-token")
        .send()
        .await
        .unwrap()
        .json::<Configuration>()
        .await
        .unwrap();
    assert_eq!(original.revision, 1);
    let update = Configuration {
        prompt_english: "Use Internal unless the user specifically requests External.".into(),
        ..original.clone()
    };
    let result = http
        .put(&url)
        .bearer_auth("private-test-token")
        .json(&update)
        .send()
        .await
        .unwrap();
    assert_eq!(result.status(), reqwest::StatusCode::OK);
    assert_eq!(result.json::<Configuration>().await.unwrap().revision, 2);
    let stale = http
        .put(&url)
        .bearer_auth("private-test-token")
        .json(&update)
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);
    // The operator cannot create an agent-owned session via the Panel.
    let forbidden_create = http
        .post(format!("{url}/sessions"))
        .bearer_auth("private-test-token")
        .json(&json!({"label":"Operator"}))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_create.status(), reqwest::StatusCode::NOT_FOUND);
    let current = http
        .get(&url)
        .bearer_auth("private-test-token")
        .send()
        .await
        .unwrap()
        .json::<Configuration>()
        .await
        .unwrap();
    assert!(current.agent_session_creation_enabled);
    let initial_disable = http
        .put(format!("{url}/creation-policy"))
        .bearer_auth("private-test-token")
        .json(&json!({"revision":current.revision,"enabled":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(initial_disable.status(), reqwest::StatusCode::OK);
    let disabled = initial_disable.json::<Configuration>().await.unwrap();
    assert!(!disabled.agent_session_creation_enabled);
    let globally_enabled = http
        .put(format!("{url}/creation-policy"))
        .bearer_auth("private-test-token")
        .json(&json!({"revision":disabled.revision,"enabled":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(globally_enabled.status(), reqwest::StatusCode::OK);
    let config = globally_enabled.json::<Configuration>().await.unwrap();
    assert!(config.agent_session_creation_enabled);
    let rejected_window = http
        .post(format!("{url}/creation-window"))
        .bearer_auth("private-test-token")
        .json(&json!({"revision":config.revision,"enabled":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        rejected_window.status(),
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );
    let stopped = http
        .put(format!("{url}/creation-policy"))
        .bearer_auth("private-test-token")
        .json(&json!({"revision":config.revision,"enabled":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(stopped.status(), reqwest::StatusCode::OK);
    let config = stopped.json::<Configuration>().await.unwrap();
    let window = http
        .post(format!("{url}/creation-window"))
        .bearer_auth("private-test-token")
        .json(&json!({"revision":config.revision,"enabled":true}))
        .send()
        .await
        .unwrap();
    assert_eq!(window.status(), reqwest::StatusCode::OK);
    let admitted = window.json::<Configuration>().await.unwrap();
    assert!(admitted.creation_window_until.unwrap() > chrono::Utc::now().timestamp());
    let created = store_for_test
        .create_session("Operator".into(), None)
        .await
        .unwrap();
    let body = serde_json::to_value(created).unwrap();
    assert!(body["id"].as_str().unwrap().starts_with("bs_"));
    assert_eq!(body["auto_connect"], true);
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
    let id = body["id"].as_str().unwrap();
    let session_url = format!("{url}/sessions/{id}");
    assert_eq!(
        http.get(&session_url).send().await.unwrap().status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    let fetched: Value = http
        .get(&session_url)
        .bearer_auth("private-test-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fetched["id"], id);
    let current: Configuration = http
        .get(&url)
        .bearer_auth("private-test-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut edited = fetched.clone();
    edited["label"] = json!("Edited session");
    edited["auto_connect"] = json!(false);
    edited["connection_armed"] = json!(true);
    edited["rights"]["unsafe_code"] = json!(false);
    let saved = http
        .put(&session_url)
        .bearer_auth("private-test-token")
        .json(&json!({"revision":current.revision,"session":edited}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), reqwest::StatusCode::OK);
    let updated: Value = saved.json().await.unwrap();
    assert_eq!(updated["label"], "Edited session");
    assert_eq!(updated["auto_connect"], false);
    assert_eq!(updated["connection_armed"], true);
    assert_eq!(updated["rights"]["unsafe_code"], false);
    let stale = http
        .delete(&session_url)
        .bearer_auth("private-test-token")
        .json(&json!({"revision":current.revision}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), reqwest::StatusCode::CONFLICT);
    let final_rev: Configuration = http
        .get(&url)
        .bearer_auth("private-test-token")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let deleted = http
        .delete(&session_url)
        .bearer_auth("private-test-token")
        .json(&json!({"revision":final_rev.revision}))
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), reqwest::StatusCode::OK);
    assert_eq!(
        http.get(&session_url)
            .bearer_auth("private-test-token")
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    task.abort();
}
