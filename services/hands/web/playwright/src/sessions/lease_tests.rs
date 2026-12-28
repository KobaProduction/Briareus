use super::*;
use axum::Router;
use briareus_hand_core::ServiceIdentity;
use briareus_mcp_runtime::{PrivateMcpSettings, private_mcp_router};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone)]
struct Upstream {
    supports_release: bool,
    releases: Arc<AtomicUsize>,
}
impl ServerHandler for Upstream {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("lease-fixture", "1"))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        let mut tools = vec![
            serde_json::from_value(json!({"name":"browser_tabs","inputSchema":{"type":"object"}}))
                .unwrap(),
        ];
        if self.supports_release {
            tools.push(serde_json::from_value(json!({
                "name":"browser_release_group","inputSchema":{"type":"object","additionalProperties":false}
            })).unwrap());
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let reply = match request.name.as_ref() {
            "browser_tabs" => CallToolResult::success(vec![ContentBlock::text(
                "### Result\n- 0: (current) [Lease](https://lease.fixture/)".to_owned(),
            )]),
            "browser_release_group" if self.supports_release => {
                self.releases.fetch_add(1, Ordering::SeqCst);
                CallToolResult::structured(json!({"released":true,"preserved_tabs":true}))
            }
            _ => return Err(ErrorData::invalid_params("unsupported", None)),
        };
        Ok(CallToolResponse::Complete(reply))
    }
}

async fn policy_pool(uri: String) -> sqlx::SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(":memory:"))
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)")
        .execute(&pool).await.unwrap();
    let config = Configuration {
        agent_session_creation_enabled: true,
        external_mcp_url: uri,
        ..Configuration::default()
    };
    sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
        .bind(serde_json::to_string(&config).unwrap())
        .execute(&pool)
        .await
        .unwrap();
    pool
}

async fn fixture(supports_release: bool) -> (Sessions, Upstream, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
    let provider = Upstream {
        supports_release,
        releases: Arc::new(AtomicUsize::new(0)),
    };
    let router: Router = private_mcp_router(
        provider.clone(),
        ServiceIdentity::new("playwright", "Lease Fixture", "web").unwrap(),
        "fixture".into(),
        PrivateMcpSettings::from_csv(None, None),
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let store = Store::Sqlite(policy_pool(uri).await);
    (Sessions::new(store), provider, task)
}

fn fixture_deadlines() -> crate::lifecycle::Deadlines {
    crate::lifecycle::Deadlines {
        connect: Duration::from_secs(3),
        startup: Duration::from_secs(4),
        reconnect_backoff: Duration::from_secs(10),
    }
}

fn dummy_settings(root: &std::path::Path) -> Settings {
    Settings {
        cdp_url: "http://127.0.0.1:9222".into(),
        endpoint: crate::cdp::Endpoint::parse("http://127.0.0.1:9222").unwrap(),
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

async fn connected(sessions: &Sessions, id: &str) {
    sessions.connect(id).await.unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let state = sessions.status(id).await.unwrap();
            if state["connecting"] == false {
                assert_eq!(state["browser_ready"], true, "{state}");
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
}

async fn mark_lease_expired(sessions: &Sessions, id: &str) {
    sessions
        .lease_activity
        .lock()
        .await
        .insert(id.to_owned(), Instant::now() - Duration::from_secs(3600));
}

async fn expire_lease(sessions: &Sessions, id: &str) {
    mark_lease_expired(sessions, id).await;
    sessions.reap_idle_at(Instant::now()).await.unwrap();
}

async fn extend_lease_and_retain_transport(sessions: &Sessions, id: &str) {
    let current = sessions.configuration().await.unwrap();
    sessions
        .set_lease_policy(
            current.revision,
            BrowserLeasePolicy {
                idle_timeout_seconds: 7200,
                ..current.lease_policy
            },
        )
        .await
        .unwrap();
    sessions.reap_idle_at(Instant::now()).await.unwrap();
    let status = sessions.status(id).await.unwrap();
    assert_eq!(status["group_release_pending"], false);
    assert_eq!(status["session_connect_count"], 1);
    assert_eq!(status["managed_lease_policy"]["idle_timeout_seconds"], 7200);
}

async fn assert_direct_call_fenced(sessions: &Sessions, id: &str) {
    let dir = tempfile::tempdir().unwrap();
    let reply = sessions
        .call(id, "browser_pages", json!({}), &dummy_settings(dir.path()))
        .await;
    assert!(
        matches!(
            reply,
            Err(SessionError::Browser(ExternalError::ManualRecoveryRequired))
        ),
        "a direct browser call cannot clear the unresolved group barrier"
    );
}

async fn assert_retained_group(sessions: &Sessions, id: &str, provider: &Upstream) {
    let status = sessions.status(id).await.unwrap();
    assert_eq!(
        status["connected"], true,
        "never leave a gray group by guessing"
    );
    assert_eq!(status["group_release_pending"], true);
    assert_eq!(provider.releases.load(Ordering::SeqCst), 0);
}

async fn assert_release_barrier(sessions: &Sessions, id: &str) {
    assert_direct_call_fenced(sessions, id).await;
    assert_eq!(
        sessions.status(id).await.unwrap()["group_release_pending"],
        true
    );
    assert!(
        matches!(
            sessions.connect(id).await,
            Err(SessionError::Browser(ExternalError::ManualRecoveryRequired))
        ),
        "never create a replacement Chrome group while ownership is unresolved"
    );
}

#[tokio::test]
async fn idle_without_confirmed_ungroup_retains_live_mcp_transport() {
    let (sessions, provider, task) = fixture(false).await;
    let session = sessions.create("agent work".into(), None).await.unwrap();
    connected(&sessions, &session.id).await;
    assert_eq!(
        sessions.status(&session.id).await.unwrap()["session_connect_count"],
        1
    );
    expire_lease(&sessions, &session.id).await;
    assert_retained_group(&sessions, &session.id, &provider).await;
    // A longer owner lease clears the pending release without replacement.
    extend_lease_and_retain_transport(&sessions, &session.id).await;
    sessions.connect(&session.id).await.unwrap();
    assert_eq!(
        sessions.status(&session.id).await.unwrap()["session_connect_count"],
        1
    );
    task.abort();
}

#[tokio::test]
async fn lost_transport_with_unreleased_group_rejects_replacement_connection() {
    let (sessions, _, task) = fixture(false).await;
    let session = sessions.create("agent".into(), None).await.unwrap();
    connected(&sessions, &session.id).await;
    sessions
        .connection(&session.id)
        .await
        .unwrap()
        .disconnect()
        .await
        .unwrap();
    expire_lease(&sessions, &session.id).await;
    let status = sessions.status(&session.id).await.unwrap();
    assert_eq!(status["group_release_pending"], true);
    assert_eq!(status["connection_state"], "group_release_pending");
    assert_release_barrier(&sessions, &session.id).await;
    task.abort();
}

async fn assert_successful_release(sessions: &Sessions, id: &str, provider: &Upstream) {
    sessions.reap_idle_at(Instant::now()).await.unwrap();
    assert_eq!(provider.releases.load(Ordering::SeqCst), 1);
    let status = sessions.status(id).await.unwrap();
    assert_eq!(status["connected"], false);
    assert_eq!(status["group_release_pending"], false);
    assert!(
        sessions.configuration().await.unwrap().session(id).is_ok(),
        "browser lease closure preserves the managed session metadata"
    );
}

async fn extend_remote_timeout(sessions: &Sessions, revision: i32) {
    sessions
        .store
        .set_lease_policy(
            revision,
            BrowserLeasePolicy {
                idle_timeout_seconds: 7200,
                idle_close_enabled: true,
            },
        )
        .await
        .unwrap();
}
#[tokio::test]
async fn lost_write_reply_repairs_disabled_cache_without_activity() {
    let (sessions, _, server) = fixture(true).await;
    let config = sessions.configuration().await.unwrap();
    extend_remote_timeout(&sessions, config.revision).await;
    assert_eq!(sessions.deadline_seconds(), 0);
    sessions.reconcile_lease.notify_one();
    let receiver = sessions.clone();
    let repair =
        tokio::spawn(async move { receiver.repair_lease_policy(Arc::new(|_, _| {})).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while sessions.deadline_seconds() != 7200 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
    repair.abort();
    server.abort();
}

async fn start_session(sessions: &Sessions, name: &str) -> String {
    let id = sessions.create(name.into(), None).await.unwrap().id;
    connected(sessions, &id).await;
    id
}

fn manual_job(sessions: &Sessions, id: &str, seconds: u64) -> briareus_scheduler::Job {
    use briareus_scheduler::{Job, Plan};
    let mut job = Job::new("release_session", id, Plan::Idle { seconds }).unwrap();
    job.manual = true;
    job.generation = sessions.activity.generation(id).unwrap();
    job
}

async fn disable_remote_lease(sessions: &Sessions, old: &Configuration) -> Configuration {
    // A second instance commits without notifying our in-process cache.
    sessions
        .store
        .set_lease_policy(
            old.revision,
            BrowserLeasePolicy {
                idle_close_enabled: false,
                ..old.lease_policy.clone()
            },
        )
        .await
        .unwrap()
}

async fn assert_release_deferred(
    sessions: &Sessions,
    mut job: briareus_scheduler::Job,
    revision: i32,
) {
    extend_remote_timeout(sessions, revision).await;
    job.manual = false;
    mark_lease_expired(sessions, &job.resource_id).await;
    assert!(
        matches!(sessions.expire_session(&job).await,Outcome::Deferred(at) if at>now()+3_500_000)
    );
}
#[tokio::test]
async fn release_rechecks_remote_policy_and_ignores_out_of_order_replies() {
    let (sessions, provider, task) = fixture(true).await;
    let id = start_session(&sessions, "policy race").await;
    let old = sessions.refresh_deadlines().await.unwrap();
    assert!(sessions.deadline_seconds() > 0);

    let job = manual_job(&sessions, &id, 60);
    let other = disable_remote_lease(&sessions, &old).await;
    assert!(matches!(
        sessions.expire_session(&job).await,
        Outcome::Cancelled
    ));
    sessions.apply_deadlines(&old).await;
    assert_eq!(sessions.deadline_seconds(), 0);
    assert_eq!(provider.releases.load(Ordering::SeqCst), 0);
    assert_eq!(sessions.status(&id).await.unwrap()["connected"], true);
    assert_release_deferred(&sessions, job, other.revision).await;
    assert_eq!(provider.releases.load(Ordering::SeqCst), 0);
    task.abort();
}

#[tokio::test]
async fn old_manual_release_cannot_disconnect_replacement() {
    let (sessions, provider, task) = fixture(true).await;

    let id = start_session(&sessions, "replacement").await;
    let job = manual_job(&sessions, &id, 1);
    sessions.disconnect(&id).await.unwrap();
    connected(&sessions, &id).await;
    assert!(matches!(
        sessions.expire_session(&job).await,
        Outcome::Cancelled
    ));
    assert_eq!(provider.releases.load(Ordering::SeqCst), 0);
    assert_eq!(sessions.status(&id).await.unwrap()["connected"], true);
    task.abort();
}

#[tokio::test]
async fn idle_release_requires_acknowledged_group_ungroup_and_preserved_tabs() {
    let (sessions, provider, task) = fixture(true).await;
    let session = sessions.create("other agent".into(), None).await.unwrap();
    connected(&sessions, &session.id).await;
    mark_lease_expired(&sessions, &session.id).await;
    // Hold the agent operation lock before the first cleanup attempt.
    let lock = sessions.operation_lock(&session.id).await;
    let busy = lock.lock().await;
    sessions.reap_idle_at(Instant::now()).await.unwrap();
    assert_eq!(provider.releases.load(Ordering::SeqCst), 0);
    drop(busy);
    assert_successful_release(&sessions, &session.id, &provider).await;
    task.abort();
}
