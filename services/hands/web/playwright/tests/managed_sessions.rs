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

#[derive(Clone, Default)]
struct Peer(Arc<AtomicUsize>);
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
        ]))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name != "browser_tabs" {
            return Err(ErrorData::invalid_params("unknown test method", None));
        }
        Ok(CallToolResponse::Complete(CallToolResult::success(vec![
            ContentBlock::text("### Result\n- 0: (current) [Fixture](https://fixture.example/)"),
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
        .bind(serde_json::to_string(&Configuration::default()).unwrap())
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
    config.external_mcp_url = upstream_url.clone();
    config.external_runtime_policy = Some(ExternalPolicy {
        // The shared External connector can be disabled while named sessions
        // still use their separate configured upstream endpoint.
        external_enabled: false,
        external_mcp_url: String::new(),
        call_timeout_seconds: 300,
        auto_disconnect_enabled: false,
        idle_timeout_seconds: 300,
        profile_dir_name: "Default".into(),
        extension_token_configured: false,
    });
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
    assert!(!bounded.rights.developer);
    assert!(!bounded.rights.unsafe_code);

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
async fn management_http_requires_token_and_rejects_stale_revisions() {
    let root = tempfile::tempdir().unwrap();
    let store = storage(&root.path().join("managed.sqlite")).await;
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
    let created = http
        .post(format!("{url}/sessions"))
        .bearer_auth("private-test-token")
        .json(&json!({"label":"Operator"}))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), reqwest::StatusCode::OK);
    let body: Value = created.json().await.unwrap();
    assert!(body["id"].as_str().unwrap().starts_with("bs_"));
    task.abort();
}
