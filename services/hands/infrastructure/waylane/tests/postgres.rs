use briareus_hand_core::{AccountDirectory, ResolvedAccount};
use briareus_provider_accounts::{
    AccountMutation, AccountPublic, ImportAccount, ProviderAccountError, ProviderAccountStore,
    ProviderHand,
};
use briareus_waylane_contracts::WaylanePolicyUpdate;
use sqlx::PgPool;
use uuid::Uuid;
use zeroize::Zeroizing;
#[path = "../src/accounts/adapter.rs"]
mod adapter;
#[path = "../../../../../shared/provider-accounts/tests/support/disposable.rs"]
mod disposable;
#[path = "../src/accounts/profile.rs"]
mod profile;
#[path = "../src/accounts/profiles.rs"]
mod profiles;
use adapter::WayLaneAccounts;
use disposable::DisposablePostgres;
use profiles::Profiles;
fn fixture_public(owner: ProviderHand, alias: &str) -> AccountPublic {
    AccountPublic {
        settings: None,
        id: Uuid::new_v4().to_string(),
        alias: alias.into(),
        provider: owner.provider().into(),
        auth_type: "waylane_api_key".into(),
        base_url: "https://fixture.invalid".into(),
        external_id: None,
        verify_tls: true,
        ca_cert_pem: None,
        enabled: true,
        created_at: "2026-12-07T01:00:00Z".into(),
        updated_at: "2026-12-07T01:00:00Z".into(),
        commit_identity: None,
        revision: 1,
    }
}

fn account(owner: ProviderHand, alias: &str) -> ImportAccount {
    ImportAccount {
        public: fixture_public(owner, alias),
        credential: Zeroizing::new("disposable-provider-secret".to_string()),
    }
}

async fn rename_account(store: &ProviderAccountStore, id: &str) -> AccountPublic {
    let mut previous = store.resolve(id).await.unwrap().public;
    let revision = previous.revision;
    previous.revision += 1;
    previous.alias = "fixture-renamed".into();
    store
        .upsert(AccountMutation {
            public: previous,
            expected_revision: Some(revision),
            credential: None,
        })
        .await
        .unwrap()
}
async fn prepared_legacy(database: &DisposablePostgres) -> (ProviderAccountStore, PgPool) {
    let owner = ProviderHand::Waylane;
    let pool = database.pool(owner).await;
    ProviderAccountStore::prepare_empty(&pool, owner)
        .await
        .unwrap();
    let store = ProviderAccountStore::new_with_adapter(
        pool.clone(),
        owner,
        &fernet::Fernet::generate_key(),
        &WayLaneAccounts,
    )
    .await
    .unwrap();
    (store, pool)
}
async fn provision_waylane(
    database: &DisposablePostgres,
) -> (ProviderAccountStore, PgPool, String, String) {
    let (store, pool) = prepared_legacy(database).await;
    let owner = ProviderHand::Waylane;
    let mut imported = account(owner, "fixture-one");
    let id = imported.public.id.clone();
    let sub = Uuid::new_v4().to_string();
    imported.public.external_id = Some(sub.clone());
    store.stage(imported).await.unwrap();
    let (count, digest) = store.manifest().await.unwrap();
    store.activate(count, &digest).await.unwrap();
    (store, pool, id, sub)
}

fn waylane_update(updated_at: &str, sub: &str) -> WaylanePolicyUpdate {
    serde_json::from_value(serde_json::json!({
        "expected_revision":0, "updated_at":updated_at, "nodes":{}, "devices":{},
        "test":{"subscription_uuid":sub,"allow_registration":true,"feed_origin":"https://feed.example.test",
                "hwid":"fixture-private-hwid","user_agent":"Fixture/1"}
    })).unwrap()
}

async fn assert_waylane_cas(store: &ProviderAccountStore, id: &str, sub: &str) {
    let old = Profiles(store).waylane_policy(id).await.unwrap();
    assert_eq!(old.revision, 0);
    let input = || waylane_update(&old.updated_at, sub);
    let saved = Profiles(store)
        .update_waylane_policy(id, input())
        .await
        .unwrap();
    assert_eq!(saved.revision, 1);
    let wire = serde_json::to_string(&saved).unwrap();
    assert!(!wire.contains("fixture-private-hwid"));
    assert_eq!(
        Profiles(store)
            .update_waylane_policy(id, input())
            .await
            .unwrap_err(),
        ProviderAccountError::Conflict
    );
}

async fn assert_waylane_secret(
    pool: &PgPool,
    store: &ProviderAccountStore,
    current: &ResolvedAccount,
) {
    let encrypted: String = sqlx::query_scalar(
        "SELECT encrypted_payload FROM waylane_account_policy WHERE account_id=$1",
    )
    .bind(&current.id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(!encrypted.contains("fixture-private-hwid"));
    let profile = Profiles(store).waylane_runtime(current).await.unwrap();
    let test = profile
        .device(None, current.external_id.as_deref())
        .unwrap();
    assert_eq!(test.hwid, "fixture-private-hwid");
}

#[tokio::test]
#[ignore = "requires disposable PostgreSQL binaries"]
async fn waylane_profiles_are_private_revision_checked_and_bound_to_account() {
    let database = DisposablePostgres::start();
    let (store, pool, id, sub) = provision_waylane(&database).await;
    let current = AccountDirectory::resolve(&store, &id).await.unwrap();
    assert_waylane_cas(&store, &id, &sub).await;
    assert_waylane_secret(&pool, &store, &current).await;
    let changed = rename_account(&store, &id).await;
    assert!(Profiles(&store).waylane_runtime(&current).await.is_err());
    assert!(
        Profiles(&store)
            .waylane_policy(&id)
            .await
            .unwrap()
            .test
            .is_none()
    );
    store.revoke(&id, changed.revision).await.unwrap();
    assert!(Profiles(&store).waylane_runtime(&current).await.is_err());
    pool.close().await;
}

async fn start_twice(pool: &PgPool, owner: ProviderHand) {
    let (a, b) = tokio::join!(
        ProviderAccountStore::initialize_fresh(pool, owner),
        ProviderAccountStore::initialize_fresh(pool, owner)
    );
    a.unwrap();
    b.unwrap();
}

#[tokio::test]
#[ignore = "uses isolated PostgreSQL"]
async fn waylane_does_not_activate_a_prepared_namespace() {
    let db = DisposablePostgres::start();
    let owner = ProviderHand::Waylane;
    let pool = db.pool(owner).await;
    ProviderAccountStore::prepare_empty(&pool, owner)
        .await
        .unwrap();
    start_twice(&pool, owner).await;
    let store = ProviderAccountStore::new(pool, owner, &fernet::Fernet::generate_key())
        .await
        .unwrap();
    assert_eq!(store.activation_state().await.unwrap(), (false, 0));
    assert_eq!(
        store.list().await.unwrap_err(),
        ProviderAccountError::NotActive
    );
}

#[tokio::test]
#[ignore = "uses isolated PostgreSQL"]
async fn fresh_waylane_is_active_without_manual_provisioning() {
    let db = DisposablePostgres::start();
    let owner = ProviderHand::Waylane;
    let pool = db.pool(owner).await;
    start_twice(&pool, owner).await;
    let store = ProviderAccountStore::new(pool, owner, &fernet::Fernet::generate_key())
        .await
        .unwrap();
    assert_eq!(store.activation_state().await.unwrap(), (true, 1));
    assert_eq!(store.list().await.unwrap(), vec![]);
}

async fn old_store(pool: &PgPool, key: &str) -> ProviderAccountStore {
    let owner = ProviderHand::Waylane;
    ProviderAccountStore::prepare_empty(pool, owner)
        .await
        .unwrap();
    sqlx::raw_sql(profiles::CREATE_POLICY)
        .execute(pool)
        .await
        .unwrap();
    ProviderAccountStore::new(pool.clone(), owner, key)
        .await
        .unwrap()
}

async fn original_profile(pool: &PgPool, key: &str) -> (String, String) {
    let store = old_store(pool, key).await;
    let owner = ProviderHand::Waylane;
    let mut import = account(owner, "legacy");
    let sub = Uuid::new_v4().to_string();
    import.public.external_id = Some(sub.clone());
    let id = import.public.id.clone();
    let update = waylane_update(&import.public.updated_at, &sub);
    store.stage(import).await.unwrap();
    let (n, digest) = store.manifest().await.unwrap();
    store.activate(n, &digest).await.unwrap();
    let encrypted = seed_legacy(pool, key, &id, &update).await;
    (id, encrypted)
}

async fn seed_legacy(pool: &PgPool, key: &str, id: &str, update: &WaylanePolicyUpdate) -> String {
    let bytes = serde_json::to_vec(&(id, 1_i64, update)).unwrap();
    let encrypted = fernet::Fernet::new(key).unwrap().encrypt(&bytes);
    sqlx::query("INSERT INTO waylane_account_policy VALUES ($1,1,1,$2)")
        .bind(id)
        .bind(&encrypted)
        .execute(pool)
        .await
        .unwrap();
    encrypted
}

async fn reopen(pool: &PgPool, key: &str) -> ProviderAccountStore {
    ProviderAccountStore::new_with_adapter(
        pool.clone(),
        ProviderHand::Waylane,
        key,
        &WayLaneAccounts,
    )
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "uses isolated PostgreSQL"]
async fn previous_schema_preserves_old_encrypted_policy_on_concurrent_open() {
    let db = DisposablePostgres::start();
    let pool = db.pool(ProviderHand::Waylane).await;
    let key = fernet::Fernet::generate_key();
    let (id, encrypted) = original_profile(&pool, &key).await;
    let (a, b) = tokio::join!(reopen(&pool, &key), reopen(&pool, &key));
    assert_eq!(a.activation_state().await.unwrap(), (true, 1));
    let current = AccountDirectory::resolve(&b, &id).await.unwrap();
    assert_waylane_secret(&pool, &a, &current).await;
    let stored: String = sqlx::query_scalar(
        "SELECT encrypted_payload FROM waylane_account_policy WHERE account_id=$1",
    )
    .bind(&id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, encrypted);
    assert_eq!(Profiles(&b).waylane_policy(&id).await.unwrap().revision, 1);
}

#[tokio::test]
#[ignore = "uses isolated PostgreSQL"]
async fn corrupted_policy_table_blocks_restart_without_replacing_it() {
    let db = DisposablePostgres::start();
    let owner = ProviderHand::Waylane;
    let pool = db.pool(owner).await;
    let key = fernet::Fernet::generate_key();
    start_twice(&pool, owner).await;
    reopen(&pool, &key).await;
    sqlx::query("ALTER TABLE waylane_account_policy RENAME COLUMN encrypted_payload TO broken")
        .execute(&pool)
        .await
        .unwrap();
    let result =
        ProviderAccountStore::new_with_adapter(pool.clone(), owner, &key, &WayLaneAccounts).await;
    assert!(matches!(result, Err(ProviderAccountError::Storage)));
    sqlx::query("SELECT broken FROM waylane_account_policy LIMIT 0")
        .execute(&pool)
        .await
        .unwrap();
}
