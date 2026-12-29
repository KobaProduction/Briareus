use super::*;

async fn assert_durable_account_selector(store: &ProviderAccountStore, first: &ImportAccount) {
    assert_eq!(
        store
            .resolve("fixture-one")
            .await
            .unwrap()
            .credential
            .as_str(),
        "disposable-provider-secret"
    );
    assert_eq!(
        store.resolve(&first.public.id).await.unwrap().public.alias,
        "fixture-one"
    );
}

async fn assert_wrong_encryption_key_fails_closed(s: &HandoffScenario) {
    let store = ProviderAccountStore::new(s.pool.clone(), ProviderHand::Coolify, &s.wrong_key)
        .await
        .unwrap();
    assert_eq!(
        store.resolve("fixture-one").await.err(),
        Some(ProviderAccountError::Credential)
    );
}

async fn assert_alias_rename_preserves_credential(store: &ProviderAccountStore) {
    assert_eq!(
        store
            .resolve("fixture-renamed")
            .await
            .unwrap()
            .credential
            .as_str(),
        "disposable-provider-secret"
    );
    assert_eq!(
        store.resolve("fixture-one").await.err(),
        Some(ProviderAccountError::Unavailable)
    );
}

async fn reopened_store(s: &HandoffScenario, first: &ImportAccount) -> ProviderAccountStore {
    let store = ProviderAccountStore::new(s.pool.clone(), ProviderHand::Coolify, &s.key)
        .await
        .unwrap();
    assert_durable_account_selector(&store, first).await;
    assert_wrong_encryption_key_fails_closed(s).await;
    store
}

pub(super) async fn rename_account(store: &ProviderAccountStore, first_id: &str) -> AccountPublic {
    let previous = store.resolve(first_id).await.unwrap().public;
    let mut renamed = previous.clone();
    renamed.alias = "fixture-renamed".into();
    renamed.revision += 1;
    let updated = store
        .upsert(AccountMutation {
            public: renamed,
            expected_revision: Some(previous.revision),
            credential: None,
        })
        .await
        .unwrap();
    assert_eq!(updated.revision, 2);
    assert_alias_rename_preserves_credential(store).await;
    updated
}

async fn assert_stale_revision_rejected(store: &ProviderAccountStore, account: &AccountPublic) {
    assert_eq!(
        store
            .upsert(AccountMutation {
                public: account.clone(),
                expected_revision: Some(1),
                credential: None,
            })
            .await
            .err(),
        Some(ProviderAccountError::Conflict)
    );
}

async fn assert_alias_collision_rejected(
    store: &ProviderAccountStore,
    account: &AccountPublic,
    colliding_id: &str,
) {
    let mut renamed = account.clone();
    renamed.alias = colliding_id.into();
    renamed.revision += 1;
    assert_eq!(
        store
            .upsert(AccountMutation {
                public: renamed,
                expected_revision: Some(account.revision),
                credential: None,
            })
            .await
            .err(),
        Some(ProviderAccountError::Conflict)
    );
}

async fn assert_stale_and_shadowed_writes(
    store: &ProviderAccountStore,
    updated: &AccountPublic,
    second_id: &str,
) {
    assert_stale_revision_rejected(store, updated).await;
    assert_alias_collision_rejected(store, updated, second_id).await;
}

async fn assert_endpoint_change_requires_new_secret(
    store: &ProviderAccountStore,
    changed: &AccountPublic,
) {
    assert_eq!(
        store
            .upsert(AccountMutation {
                public: changed.clone(),
                expected_revision: Some(2),
                credential: None,
            })
            .await
            .err(),
        Some(ProviderAccountError::Credential)
    );
}

async fn assert_secret_replaced(store: &ProviderAccountStore, first_id: &str) {
    assert_eq!(
        store.resolve(first_id).await.unwrap().credential.as_str(),
        "replaced-credential"
    );
}

async fn replace_credential_after_endpoint_change(
    store: &ProviderAccountStore,
    updated: &AccountPublic,
    first_id: &str,
) {
    let mut changed = updated.clone();
    changed.base_url = "https://another-provider.example.test".into();
    changed.revision += 1;
    assert_endpoint_change_requires_new_secret(store, &changed).await;
    let saved = store
        .upsert(AccountMutation {
            public: changed,
            expected_revision: Some(2),
            credential: Some(Zeroizing::new("replaced-credential".to_string())),
        })
        .await
        .unwrap();
    assert_eq!(saved.revision, 3);
    assert_secret_replaced(store, first_id).await;
}

async fn assert_revocation_is_revision_checked(store: &ProviderAccountStore, first_id: &str) {
    let (a, b) = tokio::join!(store.revoke(first_id, 3), store.revoke(first_id, 3));
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(
        store.resolve(first_id).await.err(),
        Some(ProviderAccountError::Unavailable)
    );
    assert!(
        store
            .list()
            .await
            .unwrap()
            .iter()
            .any(|a| a.id == first_id && !a.enabled)
    );
    assert_eq!(
        store.revoke(first_id, 3).await.err(),
        Some(ProviderAccountError::Conflict)
    );
}

async fn assert_corrupted_credential_fails_closed(
    s: &HandoffScenario,
    store: &ProviderAccountStore,
    second_id: &str,
) {
    sqlx::query("UPDATE owner_accounts SET encrypted_credential='invalid' WHERE id=$1")
        .bind(second_id)
        .execute(&s.pool)
        .await
        .unwrap();
    assert_eq!(
        store.resolve("fixture-three").await.err(),
        Some(ProviderAccountError::Credential)
    );
}

async fn decoded_admin_account_response(response: reqwest::Response) -> serde_json::Value {
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(!body.contains("disposable-provider-secret"));
    assert!(!body.contains("encrypted_credential"));
    let saved: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved["revision"], 1);
    saved
}

async fn assert_admin_http_create(s: &HandoffScenario) -> (ImportAccount, serde_json::Value) {
    let created = account(ProviderHand::Coolify, "fixture-http-created");
    let response = s
        .private(
            reqwest::Method::PUT,
            &format!("accounts/{}", created.public.id),
        )
        .json(&serde_json::json!({
            "public":created.public, "credential":created.credential.as_str(),
        }))
        .send()
        .await
        .unwrap();
    let saved = decoded_admin_account_response(response).await;
    (created, saved)
}

async fn assert_admin_http_cas_rejections(
    s: &HandoffScenario,
    created: &ImportAccount,
    saved: &serde_json::Value,
) {
    assert_malformed_account_path_rejected(s, saved).await;
    assert_http_missing_credential_conflicts(s, &created.public.id, saved).await;
}

async fn assert_admin_http_revocation(
    s: &HandoffScenario,
    store: &ProviderAccountStore,
    created: &ImportAccount,
) {
    let route = format!("accounts/{}/revoke", created.public.id);
    let revision = Some(serde_json::json!({"expected_revision":1}));
    assert_eq!(
        s.status(reqwest::Method::POST, &route, revision.clone())
            .await,
        reqwest::StatusCode::OK
    );
    assert_eq!(
        store.resolve(&created.public.id).await.err(),
        Some(ProviderAccountError::Unavailable)
    );
    assert_eq!(
        s.status(reqwest::Method::POST, &route, revision).await,
        reqwest::StatusCode::CONFLICT
    );
}

async fn assert_http_cannot_restage_or_leak(s: &HandoffScenario, created: &ImportAccount) {
    assert_eq!(
        s.status(
            reqwest::Method::POST,
            "stage",
            Some(serde_json::json!({
                "public":created.public, "credential":"disposable-provider-secret"
            }))
        )
        .await,
        reqwest::StatusCode::CONFLICT
    );
    let response = s
        .private(reqwest::Method::GET, "accounts")
        .send()
        .await
        .unwrap();
    let accounts: Vec<serde_json::Value> = response.json().await.unwrap();
    assert_eq!(accounts.len(), 4);
}

async fn github_isolated_account_store(s: &HandoffScenario) -> (PgPool, ProviderAccountStore) {
    let pool = s.database.pool(ProviderHand::Github).await;
    ProviderAccountStore::prepare_empty(&pool, ProviderHand::Github)
        .await
        .unwrap();
    let store = ProviderAccountStore::new(
        pool.clone(),
        ProviderHand::Github,
        &fernet::Fernet::generate_key(),
    )
    .await
    .unwrap();
    (pool, store)
}

async fn assert_malformed_account_path_rejected(s: &HandoffScenario, saved: &serde_json::Value) {
    assert_eq!(
        s.status(
            reqwest::Method::PUT,
            "accounts/wrong-id",
            Some(serde_json::json!({"public":saved,"expected_revision":1}))
        )
        .await,
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );
}

async fn assert_http_missing_credential_conflicts(
    s: &HandoffScenario,
    id: &str,
    saved: &serde_json::Value,
) {
    assert_eq!(
        s.status(
            reqwest::Method::PUT,
            &format!("accounts/{id}"),
            Some(serde_json::json!({"public":saved,"expected_revision":1}))
        )
        .await,
        reqwest::StatusCode::CONFLICT
    );
}

async fn assert_provider_namespace_isolation(s: &HandoffScenario, coolify: &ProviderAccountStore) {
    let (pool, github) = github_isolated_account_store(s).await;
    github
        .stage(account(ProviderHand::Github, "github-only"))
        .await
        .unwrap();
    let (count, digest) = github.manifest().await.unwrap();
    github.activate(count, &digest).await.unwrap();
    assert_eq!(github.list().await.unwrap().len(), 1);
    assert_eq!(coolify.list().await.unwrap().len(), 4);
    assert_eq!(
        github.resolve("fixture-renamed").await.err(),
        Some(ProviderAccountError::Unavailable)
    );
    pool.close().await;
}

pub(super) async fn assert_account_lifecycle_after_handoff(
    s: &HandoffScenario,
    first: &ImportAccount,
    second_id: &str,
) {
    let store = reopened_store(s, first).await;
    let updated = rename_account(&store, &first.public.id).await;
    assert_stale_and_shadowed_writes(&store, &updated, second_id).await;
    replace_credential_after_endpoint_change(&store, &updated, &first.public.id).await;
    assert_revocation_is_revision_checked(&store, &first.public.id).await;
    assert_corrupted_credential_fails_closed(s, &store, second_id).await;
    let (created, saved) = assert_admin_http_create(s).await;
    assert_admin_http_cas_rejections(s, &created, &saved).await;
    assert_admin_http_revocation(s, &store, &created).await;
    assert_http_cannot_restage_or_leak(s, &created).await;
    assert_provider_namespace_isolation(s, &store).await;
}
