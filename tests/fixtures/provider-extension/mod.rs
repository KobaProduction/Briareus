//! Standalone test provider. No API in the store knows what tenant and region mean.
mod tls;
use super::*;
use serde_json::json;

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    tenant: String,
    region: String,
}
use briareus_provider_accounts::{AccountAdapter, AccountProbe, ProbeAuth};
use serde_json::Value;

#[derive(Debug)]
struct Example {
    verify_writes: bool,
}
const FIXTURE: Example = Example {
    verify_writes: false,
};
const ONLINE: Example = Example {
    verify_writes: true,
};
impl AccountAdapter for Example {
    fn verify_on_write(&self) -> bool {
        self.verify_writes
    }
    fn migrations(&self) -> &'static [&'static str] {
        &[
            "CREATE TABLE fixture_access (account_id TEXT PRIMARY KEY REFERENCES owner_accounts(id))",
            "ALTER TABLE fixture_access ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0",
        ]
    }
    fn valid_settings(&self, a: &AccountPublic) -> bool {
        a.typed_settings::<Settings>()
            .is_ok_and(|s| s.tenant == "tenant-1" && s.region == "test")
    }
    fn provider(&self) -> &'static str {
        "fixture-cloud"
    }
    fn probe(&self, auth: &str) -> Option<AccountProbe> {
        (auth == "cloud_key").then_some(AccountProbe {
            path: "/tenant",
            auth: ProbeAuth::Header("X-Cloud-Key"),
        })
    }
    fn accepts(&self, a: &AccountPublic) -> bool {
        a.external_id.is_none()
            && self.valid_settings(a)
            && (a.base_url == "https://cloud.invalid"
                || a.base_url.starts_with("https://127.0.0.1:"))
    }
    fn verified(&self, a: &AccountPublic, v: &Value) -> bool {
        a.typed_settings::<Settings>()
            .is_ok_and(|s| v["tenant"] == s.tenant && v["region"] == s.region)
    }
}

fn live_owner() -> ProviderHand {
    ProviderHand::register(&ONLINE, "ext_fixture_cloud_hand", "fixture-cloud-mcp-hand").unwrap()
}
fn extension() -> ProviderHand {
    ProviderHand::register(&FIXTURE, "ext_fixture_cloud_hand", "fixture-cloud-mcp-hand").unwrap()
}
fn mutation() -> AccountMutation {
    let mut import = account(ProviderHand::Coolify, "tenant");
    import.public.auth_type = "cloud_key".into();
    import.public.provider = extension().provider().into();
    import.public.base_url = "https://cloud.invalid".into();
    import.public.settings = Some(json!({"tenant":"tenant-1","region":"test"}));
    AccountMutation {
        public: import.public,
        credential: Some(import.credential),
        expected_revision: None,
    }
}

#[test]
fn extension_identity_and_tenant_are_not_selected_by_clients() {
    for schema in ["github_hand", "ext_fixture_cloud_hand,public", "public"] {
        assert!(ProviderHand::register(&FIXTURE, schema, "fixture-cloud-mcp-hand").is_err());
    }
    assert!(ProviderHand::register(&FIXTURE, "ext_fixture_cloud_hand", "github-mcp-hand").is_err());
    let mut input = mutation();
    assert!(input.validate(extension()).is_ok());
    assert!(input.validate(ProviderHand::Github).is_err());
    input.public.external_id = Some("other".into());
    assert!(input.validate(extension()).is_err());
    input.public.external_id = None;
    input.public.settings.as_mut().unwrap()["credential"] = json!("not-public");
    assert!(input.validate(extension()).is_err());
    let mut input = mutation();
    input.public.verify_tls = false;
    assert!(input.validate(extension()).is_err());
}

async fn start_twice(pool: &PgPool, owner: ProviderHand) {
    let (a, b) = tokio::join!(
        ProviderAccountStore::initialize_fresh(pool, owner),
        ProviderAccountStore::initialize_fresh(pool, owner)
    );
    a.unwrap();
    b.unwrap();
}

async fn exercise_extension(store: &ProviderAccountStore) {
    let created = store.upsert(mutation()).await.unwrap();
    let mut row = created.clone();
    row.alias = "updated".into();
    row.revision += 1;
    let update = || AccountMutation {
        public: row.clone(),
        credential: None,
        expected_revision: Some(created.revision),
    };
    let updated = store.upsert(update()).await.unwrap();
    assert_eq!(
        store.upsert(update()).await.unwrap_err(),
        ProviderAccountError::Conflict
    );
    check_updated(store, updated).await;
}

async fn check_updated(store: &ProviderAccountStore, updated: AccountPublic) {
    let list = store.list().await.unwrap();
    assert_eq!(list, vec![updated.clone()]);
    assert!(
        !serde_json::to_string(&list)
            .unwrap()
            .contains("disposable-provider-secret")
    );
    store.revoke(&updated.id, updated.revision).await.unwrap();
    assert!(store.resolve(&updated.id).await.is_err());
}

#[tokio::test]
#[ignore = "uses isolated PostgreSQL"]
async fn owner_extension_is_independent_and_survives_initialization() {
    let db = DisposablePostgres::start();
    let key = fernet::Fernet::generate_key();
    let owner = extension();
    let pool = db.pool(owner).await;
    start_twice(&pool, owner).await;
    let store = ProviderAccountStore::new(pool.clone(), owner, &key)
        .await
        .unwrap();
    exercise_extension(&store).await;
    assert_migrated(&pool, &key).await;
    ProviderAccountStore::initialize_fresh(&pool, owner)
        .await
        .unwrap();
    assert!(!store.list().await.unwrap()[0].enabled);
    let other = ProviderAccountStore::new(pool, ProviderHand::Github, &key).await;
    assert!(other.is_err());
}

async fn assert_migrated(pool: &PgPool, key: &str) {
    ProviderAccountStore::new(pool.clone(), extension(), key)
        .await
        .unwrap();
    let applied: i64 = sqlx::query_scalar("SELECT count(*) FROM account_extension_migrations")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(applied, 2);
    sqlx::query("SELECT account_id, attempts FROM fixture_access LIMIT 0")
        .execute(pool)
        .await
        .unwrap();
}

struct Admin {
    base: String,
    client: reqwest::Client,
    server: tokio::task::JoinHandle<()>,
}

impl Admin {
    async fn start(store: ProviderAccountStore) -> Self {
        let (base, server) = start_private_account_router(store).await;
        Self {
            base,
            server,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    fn post(&self, path: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}/{path}", self.base))
            .header("Host", format!("{}:8000", extension().private_host()))
            .bearer_auth("fixture-owner-service")
    }
}

async fn candidate(admin: &Admin, input: &AccountMutation, credential: &str) -> reqwest::Response {
    admin
        .post("verify-candidate")
        .json(&json!({"public":input.public,"credential":credential}))
        .send()
        .await
        .unwrap()
}

async fn checked_verification(admin: &Admin, input: &AccountMutation) {
    let rejected = candidate(admin, input, "incorrect").await;
    assert!(!rejected.status().is_success());
    let valid = candidate(admin, input, "disposable-provider-secret").await;
    assert!(valid.status().is_success());
    let result: Value = valid.json().await.unwrap();
    assert_eq!(result["provider"], extension().provider());
    assert!(!result.to_string().contains("disposable-provider-secret"));
    assert!(result["ok"].as_bool().unwrap());
}

async fn reject_invalid_key(store: &ProviderAccountStore, input: &AccountMutation) {
    let invalid = AccountMutation {
        credential: Some(Zeroizing::new("incorrect".into())),
        expected_revision: None,
        public: input.public.clone(),
    };
    assert!(matches!(
        store.upsert(invalid).await,
        Err(ProviderAccountError::Credential)
    ));
    assert!(store.list().await.unwrap().is_empty());
}

async fn verify_saved(admin: &Admin, store: &ProviderAccountStore, input: AccountMutation) {
    assert!(store.list().await.unwrap().is_empty());
    reject_invalid_key(store, &input).await;
    let saved = store.upsert(input).await.unwrap();
    let route = format!("accounts/{}/verify", saved.id);
    let response = admin.post(&route).send().await.unwrap();
    assert!(response.status().is_success());
    assert_eq!(response.json::<Value>().await.unwrap()["ok"], true);
    let wrong = admin
        .post(&route)
        .header("Host", "github-mcp-hand:8000")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), reqwest::StatusCode::FORBIDDEN);
}

async fn reject_foreign_account(db: &DisposablePostgres, admin: &Admin, key: &str) {
    let pool = db.pool(ProviderHand::Coolify).await;
    let other = prepared_coolify_store(&pool, key).await;
    let foreign = account(ProviderHand::Coolify, "other");
    let id = foreign.public.id.clone();
    other.stage(foreign).await.unwrap();
    let (n, digest) = other.manifest().await.unwrap();
    other.activate(n, &digest).await.unwrap();
    let response = admin
        .post(&format!("accounts/{id}/verify"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "uses isolated PostgreSQL and loopback TLS"]
async fn owner_extension_uses_private_api_for_candidate_and_saved_checks() {
    let db = DisposablePostgres::start();
    let pool = db.pool(live_owner()).await;
    let key = fernet::Fernet::generate_key();
    start_twice(&pool, live_owner()).await;
    let store = ProviderAccountStore::new(pool, live_owner(), &key)
        .await
        .unwrap();
    let admin = Admin::start(store.clone()).await;
    let mut input = mutation();
    let (origin, cert, server) = tls::start().await;
    input.public.base_url = origin;
    input.public.ca_cert_pem = Some(cert);
    checked_verification(&admin, &input).await;
    verify_saved(&admin, &store, input).await;
    reject_foreign_account(&db, &admin, &key).await;
    admin.server.abort();
    server.abort();
}

#[tokio::test]
#[ignore = "uses isolated PostgreSQL"]
async fn owner_extension_rejects_modified_migration_history() {
    let db = DisposablePostgres::start();
    let pool = db.pool(extension()).await;
    let key = fernet::Fernet::generate_key();
    start_twice(&pool, extension()).await;
    let store = ProviderAccountStore::new(pool.clone(), extension(), &key)
        .await
        .unwrap();
    let created = store.upsert(mutation()).await.unwrap();
    sqlx::query("UPDATE account_extension_migrations SET checksum='damaged' WHERE revision=1")
        .execute(&pool)
        .await
        .unwrap();
    let reopened = ProviderAccountStore::new(pool.clone(), extension(), &key).await;
    assert!(matches!(reopened, Err(ProviderAccountError::Storage)));
    assert_eq!(store.list().await.unwrap(), vec![created]);
}

async fn assert_disabled(store: &ProviderAccountStore, saved: &AccountPublic) {
    assert!(!saved.enabled);
    assert_eq!(store.list().await.unwrap(), vec![saved.clone()]);
    assert!(matches!(
        store.resolve(&saved.id).await,
        Err(ProviderAccountError::Unavailable)
    ));
    assert_eq!(
        store.verify_account(&saved.id).await.unwrap_err(),
        ProviderAccountError::Unavailable
    );
}
async fn save_disabled(admin: &Admin, store: &ProviderAccountStore, mut input: AccountMutation) {
    input.public.enabled = false;
    let settings = input.public.settings.clone();
    checked_verification(admin, &input).await;
    reject_invalid_key(store, &input).await;
    let saved = store.upsert(input).await.unwrap();
    assert_disabled(store, &saved).await;
    let mut update = mutation();
    update.expected_revision = Some(saved.revision);
    update.public = saved;
    update.public.revision += 1;
    update.public.alias = "disabled-renamed".into();
    checked_verification(admin, &update).await;
    let edited = store.upsert(update).await.unwrap();
    assert_eq!(edited.settings, settings);
    assert_eq!(edited.revision, 2);
    assert_disabled(store, &edited).await;
}

#[tokio::test]
#[ignore = "uses isolated PostgreSQL and loopback TLS"]
async fn disabled_drafts_may_verify_new_keys_but_never_resolve_stored_credentials() {
    let db = DisposablePostgres::start();
    let pool = db.pool(live_owner()).await;
    start_twice(&pool, live_owner()).await;
    let key = fernet::Fernet::generate_key();
    let store = ProviderAccountStore::new(pool, live_owner(), &key)
        .await
        .unwrap();
    let admin = Admin::start(store.clone()).await;
    let mut input = mutation();
    let (origin, cert, server) = tls::start().await;
    input.public.base_url = origin;
    input.public.ca_cert_pem = Some(cert);
    save_disabled(&admin, &store, input).await;
    admin.server.abort();
    server.abort();
}
