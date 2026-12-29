//! Explicit disposable PostgreSQL acceptance. Never accepts a production DSN.
use briareus_provider_accounts::{
    AccountMutation, AccountPublic, ImportAccount, PROVIDER_ACCOUNT_ADMIN_PATH,
    ProviderAccountError, ProviderAccountStore, ProviderHand, provider_accounts_router,
};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use uuid::Uuid;
use zeroize::Zeroizing;
#[path = "support/ephemeral.rs"]
mod ephemeral;
#[path = "postgres/handoff.rs"]
mod handoff;
#[path = "postgres/lifecycle.rs"]
mod lifecycle;

use briareus_hand_core::{AccountDirectory, ResolvedAccount};
use briareus_provider_accounts::WaylanePolicyUpdate;
use handoff::assert_complete_handoff;
use lifecycle::{assert_account_lifecycle_after_handoff, rename_account};

/// Starts a disposable Unix-socket-only cluster. A production DSN, host,
/// password, TCP listener or existing PostgreSQL data directory is never used.
struct DisposablePostgres {
    root: tempfile::TempDir,
    bin: std::path::PathBuf,
}
impl DisposablePostgres {
    fn tools() -> std::path::PathBuf {
        let bin = std::path::PathBuf::from(
            std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
                .expect("an explicit disposable PostgreSQL toolchain is required"),
        );
        assert!(bin.is_absolute() && bin.join("initdb").is_file() && bin.join("pg_ctl").is_file());
        bin
    }

    fn create_socket(root: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
        let data = root.path().join("data");
        let socket = root.path().join("socket");
        std::fs::create_dir(&socket).unwrap();
        (data, socket)
    }

    fn initialize(bin: &std::path::Path, data: &std::path::Path) {
        let init = std::process::Command::new(bin.join("initdb"))
            .args([
                "--no-instructions",
                "--auth-local=trust",
                "--auth-host=reject",
                "-U",
                "postgres",
                "-D",
            ])
            .arg(data)
            .output()
            .expect("cannot launch private initdb");
        assert!(
            init.status.success(),
            "private initdb failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
    }

    fn launch_command(
        bin: &std::path::Path,
        root: &tempfile::TempDir,
        data: &std::path::Path,
        socket: &std::path::Path,
    ) -> std::process::Command {
        let mut command = std::process::Command::new(bin.join("pg_ctl"));
        command
            .arg("-D")
            .arg(data)
            .arg("-o")
            .arg(format!(
                "-c listen_addresses='' -c unix_socket_directories={} -p 25494",
                socket.display()
            ))
            .arg("-l")
            .arg(root.path().join("postgres.log"))
            .args(["-w", "start"]);
        command
    }

    fn launch(
        bin: &std::path::Path,
        root: &tempfile::TempDir,
        data: &std::path::Path,
        socket: &std::path::Path,
    ) {
        let start = Self::launch_command(bin, root, data, socket)
            .output()
            .expect("cannot launch private pg_ctl");
        assert!(
            start.status.success(),
            "private PostgreSQL startup failed: {}",
            String::from_utf8_lossy(&start.stderr)
        );
    }

    fn start() -> Self {
        let bin = Self::tools();
        let root = tempfile::Builder::new()
            .prefix("briareus-provider-accounts-pg-")
            .tempdir_in("/tmp")
            .unwrap();
        let (data, socket) = Self::create_socket(&root);
        Self::initialize(&bin, &data);
        Self::launch(&bin, &root, &data, &socket);
        Self { root, bin }
    }
    async fn pool(&self, owner: ProviderHand) -> PgPool {
        PgPoolOptions::new()
            .max_connections(4)
            .connect_with(
                PgConnectOptions::new_without_pgpass()
                    .socket(self.root.path().join("socket"))
                    .port(25494)
                    .username("postgres")
                    .database("postgres")
                    .options([("search_path", owner.schema())]),
            )
            .await
            .expect("disposable PostgreSQL socket unavailable")
    }
}
impl Drop for DisposablePostgres {
    fn drop(&mut self) {
        let _ = std::process::Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(self.root.path().join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .output();
    }
}

fn account(owner: ProviderHand, alias: &str) -> ImportAccount {
    ImportAccount {
        public: AccountPublic {
            id: Uuid::new_v4().to_string(),
            alias: alias.into(),
            provider: owner.provider().into(),
            auth_type: ephemeral::PgTestFixture::auth_type(owner).into(),
            base_url: "https://api.github.com".into(),
            external_id: None,
            verify_tls: true,
            ca_cert_pem: None,
            enabled: true,
            created_at: "2026-12-07T01:00:00Z".into(),
            updated_at: "2026-12-07T01:00:00Z".into(),
            commit_identity: None,
            revision: 1,
        },
        credential: Zeroizing::new("disposable-provider-secret".to_string()),
    }
}

/// A disposable owner schema must fail closed until explicit preparation.
async fn prepared_coolify_store(pool: &PgPool, key: &str) -> ProviderAccountStore {
    assert!(matches!(
        ProviderAccountStore::new(pool.clone(), ProviderHand::Coolify, key).await,
        Err(ProviderAccountError::Storage)
    ));
    ProviderAccountStore::prepare_empty(pool, ProviderHand::Coolify)
        .await
        .unwrap();
    ProviderAccountStore::new(pool.clone(), ProviderHand::Coolify, key)
        .await
        .unwrap()
}

struct HandoffScenario {
    database: DisposablePostgres,
    pool: PgPool,
    store: ProviderAccountStore,
    key: String,
    wrong_key: String,
    client: reqwest::Client,
    base: String,
    server: tokio::task::JoinHandle<()>,
}

async fn start_private_account_router(
    store: ProviderAccountStore,
) -> (String, tokio::task::JoinHandle<()>) {
    let router = provider_accounts_router(store, "fixture-owner-service").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}{}",
        listener.local_addr().unwrap(),
        PROVIDER_ACCOUNT_ADMIN_PATH
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, server)
}

impl HandoffScenario {
    async fn start() -> Self {
        let database = DisposablePostgres::start();
        let pool = database.pool(ProviderHand::Coolify).await;
        let key = fernet::Fernet::generate_key();
        let wrong_key = fernet::Fernet::generate_key();
        let store = prepared_coolify_store(&pool, &key).await;
        let (base, server) = start_private_account_router(store.clone()).await;
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        Self {
            database,
            pool,
            store,
            key,
            wrong_key,
            client,
            base,
            server,
        }
    }

    fn private(&self, method: reqwest::Method, route: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}/{route}", self.base))
            .header(
                reqwest::header::HOST,
                format!("{}:8000", ProviderHand::Coolify.private_host()),
            )
            .bearer_auth("fixture-owner-service")
    }

    async fn status(
        &self,
        method: reqwest::Method,
        route: &str,
        body: Option<serde_json::Value>,
    ) -> reqwest::StatusCode {
        let request = self.private(method, route);
        let request = if let Some(body) = body {
            request.json(&body)
        } else {
            request
        };
        request.send().await.unwrap().status()
    }

    async fn shutdown(self) {
        self.server.abort();
        self.pool.close().await;
    }
}

#[tokio::test]
#[ignore = "requires explicit disposable local PostgreSQL binary toolchain"]
async fn provider_accounts_handoff_durability_cas_revocation_and_namespace_isolation() {
    let scenario = HandoffScenario::start().await;
    let (first, second_id) = assert_complete_handoff(&scenario).await;
    assert_account_lifecycle_after_handoff(&scenario, &first, &second_id).await;
    scenario.shutdown().await;
}

fn first_with_id(original: &ImportAccount) -> ImportAccount {
    ImportAccount {
        public: original.public.clone(),
        credential: Zeroizing::new(original.credential.as_str().to_owned()),
    }
}

async fn provision_waylane(
    database: &DisposablePostgres,
) -> (ProviderAccountStore, PgPool, String, String) {
    let owner = ProviderHand::Waylane;
    let pool = database.pool(owner).await;
    ProviderAccountStore::prepare_empty(&pool, owner)
        .await
        .unwrap();
    let store = ProviderAccountStore::new(pool.clone(), owner, &fernet::Fernet::generate_key())
        .await
        .unwrap();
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
    let old = store.waylane_policy(id).await.unwrap();
    assert_eq!(old.revision, 0);
    let input = || waylane_update(&old.updated_at, sub);
    let saved = store.update_waylane_policy(id, input()).await.unwrap();
    assert_eq!(saved.revision, 1);
    assert!(
        !serde_json::to_string(&saved)
            .unwrap()
            .contains("fixture-private-hwid")
    );
    assert_eq!(
        store.update_waylane_policy(id, input()).await.unwrap_err(),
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
    assert_eq!(
        store
            .waylane_runtime(current)
            .await
            .unwrap()
            .test
            .unwrap()
            .hwid,
        "fixture-private-hwid"
    );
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
    assert!(store.waylane_runtime(&current).await.is_err());
    assert!(store.waylane_policy(&id).await.unwrap().test.is_none());
    store.revoke(&id, changed.revision).await.unwrap();
    assert!(store.waylane_runtime(&current).await.is_err());
    pool.close().await;
}
