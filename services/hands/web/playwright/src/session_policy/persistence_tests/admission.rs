use super::*;

fn configured_unnamed_external() -> ExternalPolicy {
    ExternalPolicy {
        external_enabled: true,
        external_mcp_url: "http://127.0.0.1:7777/shared".into(),
        call_timeout_seconds: 91,
        auto_disconnect_enabled: false,
        idle_timeout_seconds: 300,
        profile_dir_name: "Default".into(),
        extension_token_configured: false,
    }
}

#[tokio::test]
async fn named_endpoint_updates_preserve_unnamed_external_policy() {
    let unnamed = configured_unnamed_external();
    let initial = Configuration {
        external_mcp_url: "http://127.0.0.1:8888/named".into(),
        external_runtime_policy: Some(unnamed.clone()),
        ..Configuration::default()
    };
    let (store, _) = memory_policy(initial).await;
    let mut update = store.read().await.unwrap();
    update.external_mcp_url = "http://127.0.0.1:9999/new-named".into();
    update.external_runtime_policy = None; // Older management client.
    let saved = store.replace(update).await.unwrap();
    assert_eq!(saved.revision, 2);
    assert_eq!(saved.external_runtime_policy, Some(unnamed.clone()));
    assert_eq!(saved.external_mcp_url, "http://127.0.0.1:9999/new-named");
    assert_eq!(
        store.read().await.unwrap().external_runtime_policy,
        Some(unnamed)
    );
}

#[tokio::test]
async fn default_creation_is_denied_until_global_switch_or_five_minute_window() {
    let (store, _) = memory_policy(Configuration::default()).await;
    assert!(matches!(
        store.create_session("denied".into(), None).await,
        Err(StoreError::CreationDenied)
    ));
    let now = chrono::Utc::now().timestamp();
    let initial = store.read().await.unwrap();
    assert!(!initial.can_create_session(now));
    let window = open_creation_window(&store, now).await;
    assert_eq!(window.creation_window_until, Some(now + 300));
    assert!(window.can_create_session(now + 299));
    assert!(!window.can_create_session(now + 300));
    assert!(matches!(
        store
            .set_creation_window(initial.revision, false, now)
            .await,
        Err(StoreError::Conflict)
    ));
}

#[tokio::test]
async fn temporary_creation_window_can_be_revoked_without_granting_legacy_sessions() {
    let (store, _) = memory_policy(Configuration::default()).await;
    let now = chrono::Utc::now().timestamp();
    open_creation_window(&store, now).await;
    let session = store
        .create_session("in-window".into(), None)
        .await
        .unwrap();
    assert!(session.rights.unsafe_code && session.rights.developer && session.rights.files);
    let revision = store.read().await.unwrap().revision;
    let revoked = store
        .set_creation_window(revision, false, now)
        .await
        .unwrap();
    assert!(!revoked.can_create_session(now));
    assert!(matches!(
        store.create_session("denied".into(), None).await,
        Err(StoreError::CreationDenied)
    ));
}

#[tokio::test]
async fn global_session_creation_switch_does_not_inherit_legacy_auto_connect() {
    let (store, _) = memory_policy(Configuration::default()).await;
    let original = store.read().await.unwrap();
    let enabled = store
        .set_creation_enabled(original.revision, true)
        .await
        .unwrap();
    assert!(enabled.agent_session_creation_enabled);
    assert!(enabled.creation_window_until.is_none());
    assert!(store.create_session("allowed".into(), None).await.is_ok());
    let revision = store.read().await.unwrap().revision;
    let stopped = store.set_creation_enabled(revision, false).await.unwrap();
    assert!(!stopped.can_create_session(chrono::Utc::now().timestamp()));
    assert!(matches!(
        store.create_session("still denied".into(), None).await,
        Err(StoreError::CreationDenied)
    ));
}

#[tokio::test]
async fn prior_builtin_prompt_is_upgraded_exactly_once_without_overwriting_custom_guidance() {
    let (store, _) = memory_policy(previous_guidance_config()).await;
    let updated = store.read().await.unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(updated.prompt_english, GUIDANCE);
    let unchanged = store.read().await.unwrap();
    assert_eq!(unchanged.revision, 2);
    let mut customized = unchanged;
    customized.prompt_english = "Explicitly selected custom session policy.".into();
    store.replace(customized).await.unwrap();
    let custom = store.read().await.unwrap();
    assert_eq!(
        custom.prompt_english,
        "Explicitly selected custom session policy."
    );
    assert_eq!(custom.revision, 3);
}

#[tokio::test]
async fn stored_external_runtime_metadata_survives_legacy_config_reads_and_updates() {
    let dir = tempfile::tempdir().unwrap();
    let filename = dir.path().join("forward-compatible.sqlite");
    let pool = file_policy(&filename, Configuration::default()).await;
    let mut raw = serde_json::to_value(Configuration::default()).unwrap();
    raw["external_runtime_policy"] = legacy_external_runtime_json();
    set_raw_payload(&pool, &raw.to_string()).await;
    let store = Store::Sqlite(pool);
    assert_external_metadata_unchanged(&store, &raw["external_runtime_policy"]).await;
}

#[tokio::test]
async fn malformed_and_inconsistent_stored_policies_fail_closed_without_data_loss() {
    let (store, pool) = memory_policy(Configuration::default()).await;
    set_raw_payload(&pool, "{not-json").await;
    assert!(matches!(
        store.read().await,
        Err(StoreError::StoredPayloadInvalid)
    ));
    assert_eq!(
        stored_raw_payload(&pool).await,
        "{not-json",
        "a failed read must never repair or erase the policy"
    );
    set_raw_payload(
        &pool,
        &serde_json::to_string(&Configuration::default()).unwrap(),
    )
    .await;
    assert!(store.read().await.is_ok());
}

#[tokio::test]
async fn invalid_persisted_policy_stays_unavailable_instead_of_granting_default_access() {
    let (store, pool) = memory_policy(Configuration::default()).await;
    let bad = Configuration {
        prompt_english: String::new(),
        ..Configuration::default()
    };
    set_raw_payload(&pool, &serde_json::to_string(&bad).unwrap()).await;
    assert!(matches!(
        store.read().await,
        Err(StoreError::StoredPolicyInvalid)
    ));
}

#[tokio::test]
async fn mismatched_persisted_revision_cannot_be_auto_repaired_on_read() {
    let (store, pool) = memory_policy(Configuration::default()).await;
    let inconsistent = Configuration {
        revision: 2,
        ..Configuration::default()
    };
    let raw = serde_json::to_string(&inconsistent).unwrap();
    set_raw_payload(&pool, &raw).await;
    assert!(matches!(
        store.read().await,
        Err(StoreError::StoredRevisionMismatch)
    ));
    assert_eq!(stored_raw_payload(&pool).await, raw);
}

#[tokio::test]
async fn unreachable_postgres_remains_lazy_and_retries_without_cache_bypass() {
    // Only a released loopback port; no PostgreSQL or Docker required.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let store = Store::Postgres {
        pool: unreached_postgres_pool(port),
        initialized: Arc::new(Mutex::new(false)),
    };
    assert!(matches!(store.read().await, Err(StoreError::Unavailable)));
    assert!(matches!(store.read().await, Err(StoreError::Unavailable)));
}

#[test]
fn non_english_prompt_is_rejected_at_management_boundary() {
    let configuration = Configuration {
        prompt_english: "Используй внутренний браузер".into(),
        ..Configuration::default()
    };
    assert!(matches!(configuration.validate(), Err(StoreError::Invalid)));
}
