//! Explicit disposable PostgreSQL acceptance. Never accepts a production DSN.
use briareus_provider_accounts::{
    AccountMutation, AccountPublic, ImportAccount, PROVIDER_ACCOUNT_ADMIN_PATH,
    ProviderAccountError, ProviderAccountStore, ProviderHand, provider_accounts_router,
};
use sqlx::PgPool;
use uuid::Uuid;
use zeroize::Zeroizing;
#[path = "../../../tests/fixtures/provider-extension/mod.rs"]
mod adapter;
#[path = "support/ephemeral.rs"]
mod ephemeral;
#[path = "postgres/handoff.rs"]
mod handoff;
#[path = "postgres/lifecycle.rs"]
mod lifecycle;

use handoff::assert_complete_handoff;
use lifecycle::assert_account_lifecycle_after_handoff;

#[path = "support/disposable.rs"]
mod disposable;
use disposable::DisposablePostgres;
fn fixture_public(owner: ProviderHand, alias: &str) -> AccountPublic {
    AccountPublic {
        settings: None,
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
    }
}

fn account(owner: ProviderHand, alias: &str) -> ImportAccount {
    ImportAccount {
        public: fixture_public(owner, alias),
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

#[test]
#[ignore = "requires explicit disposable local PostgreSQL binary toolchain"]
fn owner_fixture_retries_only_the_busy_loopback_port() {
    use std::net::{TcpListener, TcpStream};
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let occupied = other.local_addr().unwrap();
    let (cluster, actual) = ephemeral::PgTestFixture::start_cluster(Some(occupied.port()));
    assert_ne!(actual, occupied.port());
    TcpStream::connect(("127.0.0.1", actual)).unwrap();
    drop(cluster);
    assert!(TcpStream::connect(("127.0.0.1", actual)).is_err());
    assert_eq!(other.local_addr().unwrap(), occupied);
}
