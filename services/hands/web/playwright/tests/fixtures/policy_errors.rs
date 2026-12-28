use super::*;

async fn seed_corrupt_configuration(pool: &sqlx::SqlitePool) {
    sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
        .bind("{not-json")
        .execute(pool)
        .await
        .unwrap();
}

pub(super) fn assert_malformed_policy_error(message: &str) {
    assert!(message.contains("stored Playwright session policy JSON is malformed"));
    assert!(
        !message.contains("{not-json"),
        "stored data must not leak into MCP errors"
    );
}

async fn corrupted_session_store(
    path: &std::path::Path,
) -> briareus_playwright::session_policy::Store {
    use briareus_playwright::session_policy::Store;
    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    seed_corrupt_configuration(&pool).await;
    Store::Sqlite(pool)
}

async fn start_corrupt_managed_hand(
    browser: Browser,
    store: briareus_playwright::session_policy::Store,
) -> (String, tokio::task::JoinHandle<()>) {
    use briareus_hand_core::ServiceIdentity;
    use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
    use briareus_playwright::{mcp::Hand, sessions::Sessions};
    let app = private_mcp_router(
        Hand {
            browser,
            sessions: Some(Sessions::new(store)),
            telemetry: owner_test_telemetry(),
            user_guidance: None,
        },
        ServiceIdentity::new("playwright", "Playwright", "web").unwrap(),
        "test".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, server)
}

async fn assert_corrupted_storage_fails_managed_only(
    client: &rmcp::service::RunningService<rmcp::service::RoleClient, ()>,
) {
    use rmcp::model::CallToolRequestParams;
    assert_eq!(client.peer().list_all_tools().await.unwrap().len(), 30);
    let internal = client
        .peer()
        .call_tool(CallToolRequestParams::new("browser_status"))
        .await
        .unwrap();
    assert_ne!(internal.is_error, Some(true));
    assert_managed_policy_denied(client).await;
}

#[tokio::test]
async fn malformed_managed_policy_reports_explicit_mcp_error_without_disabling_internal() {
    use rmcp::{ServiceExt, transport::StreamableHttpClientTransport};
    let fixture = Fixture::new().await;
    let (root, browser) = browser_fixture(&fixture);
    let store = corrupted_session_store(&root.path().join("corrupted-policy.sqlite")).await;
    let (url, server) = start_corrupt_managed_hand(browser.clone(), store).await;
    let client = ().serve(StreamableHttpClientTransport::from_uri(url)).await.unwrap();
    assert_corrupted_storage_fails_managed_only(&client).await;
    client.cancel().await.unwrap();
    server.abort();
    browser.shutdown().await;
}
