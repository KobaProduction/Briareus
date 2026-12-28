use super::*;

async fn seed_policy(pool: &SqlitePool, configuration: &Configuration) {
    sqlx::raw_sql(
        "CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, payload TEXT NOT NULL)"
    ).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,1,?1)")
        .bind(serde_json::to_string(configuration).unwrap())
        .execute(pool)
        .await
        .unwrap();
}

async fn memory_policy(configuration: Configuration) -> (Store, SqlitePool) {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    seed_policy(&pool, &configuration).await;
    (Store::Sqlite(pool.clone()), pool)
}

async fn set_raw_payload(pool: &SqlitePool, payload: &str) {
    sqlx::query("UPDATE playwright_configuration SET payload=?1 WHERE id=1")
        .bind(payload)
        .execute(pool)
        .await
        .unwrap();
}

async fn stored_raw_payload(pool: &SqlitePool) -> String {
    sqlx::query_scalar("SELECT payload FROM playwright_configuration WHERE id=1")
        .fetch_one(pool)
        .await
        .unwrap()
}

fn legacy_lease_json() -> String {
    let mut legacy = serde_json::to_value(Configuration::default()).unwrap();
    legacy.as_object_mut().unwrap().remove("lease_policy");
    legacy.to_string()
}

async fn legacy_lease_store() -> (Store, SqlitePool) {
    let (store, pool) = memory_policy(Configuration::default()).await;
    set_raw_payload(&pool, &legacy_lease_json()).await;
    (store, pool)
}

async fn file_policy(path: &std::path::Path, configuration: Configuration) -> SqlitePool {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap();
    seed_policy(&pool, &configuration).await;
    pool
}

fn legacy_external_runtime_json() -> serde_json::Value {
    serde_json::json!({
        "external_enabled": true,
        "external_mcp_url": "http://192.168.1.11:8931/mcp",
        "call_timeout_seconds": 300,
        "auto_disconnect_enabled": false,
        "idle_timeout_seconds": 300,
        "profile_dir_name": "Default",
        "extension_token_configured": false
    })
}

fn enabled_creation_policy() -> Configuration {
    Configuration {
        agent_session_creation_enabled: true,
        ..Configuration::default()
    }
}

async fn concurrent_session_editors(store: &Store) -> (Session, Session, Configuration) {
    let a = store.create_session("Agent A".into(), None).await.unwrap();
    let b = store.create_session("Agent B".into(), None).await.unwrap();
    assert_ne!(a.id, b.id);
    let mut first = store.read().await.unwrap();
    let mut stale = first.clone();
    first.prompt_english = "Use Internal Chromium unless explicitly instructed otherwise.".into();
    first.external_mcp_url = "http://127.0.0.1:8931/mcp".into();
    first.sessions[0].rights.interact = false;
    let written = store.replace(first).await.unwrap();
    assert_eq!(written.revision, 4);
    stale.sessions[0].rights.developer = true;
    assert!(matches!(
        store.replace(stale).await,
        Err(StoreError::Conflict)
    ));
    (a, b, written)
}

async fn assert_isolated_sessions(
    store: &Store,
    a: &Session,
    b: &Session,
    written: &Configuration,
) -> Configuration {
    let state = store.read().await.unwrap();
    assert!(!state.session(&a.id).unwrap().rights.interact);
    assert!(state.session(&b.id).unwrap().rights.interact);
    assert_eq!(state.prompt_english, written.prompt_english);
    state
}

async fn open_creation_window(store: &Store, now: i64) -> Configuration {
    let initial = store.read().await.unwrap();
    store
        .set_creation_window(initial.revision, true, now)
        .await
        .unwrap()
}

fn unreached_postgres_pool(port: u16) -> PgPool {
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(600))
        .connect_lazy_with(
            PgConnectOptions::new_without_pgpass()
                .host("127.0.0.1")
                .port(port)
                .username("fixture")
                .password("fixture")
                .database("fixture"),
        )
}

async fn stored_lease_value(pool: &SqlitePool) -> BrowserLeasePolicy {
    let payload: String =
        sqlx::query_scalar("SELECT payload FROM playwright_lease_configuration WHERE id=1")
            .fetch_one(pool)
            .await
            .unwrap();
    serde_json::from_str(&payload).unwrap()
}

fn previous_guidance_config() -> Configuration {
    Configuration {
        prompt_english: PREVIOUS_BUILTIN_GUIDANCE.into(),
        ..Configuration::default()
    }
}

async fn assert_external_metadata_unchanged(store: &Store, expected: &serde_json::Value) {
    let config = store.read().await.unwrap();
    config.validate().unwrap();
    assert_eq!(
        serde_json::to_value(&config).unwrap()["external_runtime_policy"],
        *expected
    );
    let updated = store.replace(config).await.unwrap();
    assert_eq!(updated.revision, 2);
    let reread = store.read().await.unwrap();
    assert_eq!(
        serde_json::to_value(reread).unwrap()["external_runtime_policy"],
        *expected
    );
}

async fn assert_prompt_preserves_policy(
    store: &Store,
    original: Configuration,
    first: Configuration,
    second: Configuration,
) {
    assert_eq!(second.prompt_english, "Second browser guidance");
    assert_eq!(second.revision, first.revision + 1);
    assert_eq!(second.sessions, original.sessions);
    assert_eq!(
        second.agent_session_creation_enabled,
        original.agent_session_creation_enabled
    );
    assert_eq!(second.lease_policy, original.lease_policy);
    assert_prompt_validation_and_stale_policy(store, original).await;
}

async fn assert_prompt_validation_and_stale_policy(store: &Store, original: Configuration) {
    assert!(matches!(
        store.replace_prompt(String::new()).await,
        Err(StoreError::Invalid)
    ));
    let mut stale = original;
    stale.external_mcp_url = "http://localhost:9000/mcp".into();
    assert!(matches!(
        store.replace(stale).await,
        Err(StoreError::Conflict)
    ));
    assert_eq!(
        store.read().await.unwrap().prompt_english,
        "Second browser guidance"
    );
}

#[tokio::test]
async fn prompt_write_needs_no_revision_and_preserves_session_policy() {
    let (store, pool) = memory_policy(enabled_creation_policy()).await;
    let original = store.read().await.unwrap();
    let first = store
        .replace_prompt("First browser guidance".into())
        .await
        .unwrap();
    let second = store
        .replace_prompt("Second browser guidance".into())
        .await
        .unwrap();
    assert_prompt_preserves_policy(&store, original, first, second).await;
    pool.close().await;
}

#[tokio::test]
async fn sqlite_configuration_is_durable_revision_checked_and_session_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let filename = dir.path().join("playwright-policy.sqlite");
    let pool = file_policy(&filename, enabled_creation_policy()).await;
    let store = Store::Sqlite(pool.clone());
    let initial = store.read().await.unwrap();
    assert_eq!(initial.prompt_english, GUIDANCE);
    assert!(initial.sessions.is_empty());
    let (a, b, written) = concurrent_session_editors(&store).await;
    let state = assert_isolated_sessions(&store, &a, &b, &written).await;
    pool.close().await;
    let reopened = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(&filename))
        .await
        .unwrap();
    assert_eq!(Store::Sqlite(reopened).read().await.unwrap(), state);
}

fn persisted_lease_policy() -> BrowserLeasePolicy {
    BrowserLeasePolicy {
        idle_close_enabled: true,
        idle_timeout_seconds: 7200,
    }
}

fn assert_other_fields_unchanged(before: &Configuration, after: &Configuration) {
    assert_eq!(after.prompt_english, before.prompt_english);
    assert_eq!(
        after.agent_session_creation_enabled,
        before.agent_session_creation_enabled
    );
    assert_eq!(after.sessions, before.sessions);
}

async fn stored_lease_revision(store: &Store) -> (Configuration, Configuration) {
    let before = store.read().await.unwrap();
    let revised = store
        .set_lease_policy(before.revision, persisted_lease_policy())
        .await
        .unwrap();
    (before, revised)
}

#[tokio::test]
async fn lease_policy_is_revision_checked_persistent_and_independent() {
    let (store, _) = legacy_lease_store().await;
    let (before, revised) = stored_lease_revision(&store).await;
    assert_eq!(revised.lease_policy.idle_timeout_seconds, 7200);
    assert_eq!(revised.revision, before.revision + 1);
    let reread = store.read().await.unwrap();
    assert_eq!(reread.lease_policy, revised.lease_policy);
    assert_other_fields_unchanged(&before, &reread);
}

#[tokio::test]
async fn lease_policy_rejects_stale_revision_and_invalid_duration() {
    let (store, _) = legacy_lease_store().await;
    let (before, revised) = stored_lease_revision(&store).await;
    assert!(matches!(
        store
            .set_lease_policy(before.revision, BrowserLeasePolicy::default())
            .await,
        Err(StoreError::Conflict)
    ));
    let invalid = BrowserLeasePolicy {
        idle_close_enabled: true,
        idle_timeout_seconds: 1,
    };
    assert!(matches!(
        store.set_lease_policy(revised.revision, invalid).await,
        Err(StoreError::Invalid)
    ));
}

#[tokio::test]
async fn legacy_configuration_never_embeds_separate_lease_policy() {
    let (store, pool) = legacy_lease_store().await;
    let (initial, revised) = stored_lease_revision(&store).await;
    assert_eq!(revised.revision, initial.revision + 1);
    let payload = stored_raw_payload(&pool).await;
    assert!(
        !payload.contains("lease_policy"),
        "rollback to the previous strict Hand parser must remain possible"
    );
    assert_eq!(stored_lease_value(&pool).await, revised.lease_policy);
}

mod admission;
