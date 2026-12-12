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

/// Account fixture authentication is determined by the owning provider Hand.
fn fixture_auth_type(provider: ProviderHand) -> &'static str {
    match provider {
        ProviderHand::Coolify => "coolify_api_token",
        ProviderHand::Github => "github_token",
        ProviderHand::Gitlab => "private_token",
        ProviderHand::Grafana => "grafana_service_token",
        ProviderHand::Signoz => "signoz_api_key",
    }
}

fn account(owner: ProviderHand, alias: &str) -> ImportAccount {
    ImportAccount {
        public: AccountPublic {
            id: Uuid::new_v4().to_string(),
            alias: alias.into(),
            provider: owner.provider().into(),
            auth_type: fixture_auth_type(owner).into(),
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

async fn assert_missing_or_invalid_bearer(s: &HandoffScenario, token: Option<&str>) {
    let request = s.client.get(format!("{}/state", s.base));
    let request = if let Some(token) = token {
        request.bearer_auth(token)
    } else {
        request
    };
    assert_eq!(
        request.send().await.unwrap().status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
}

/// A single request with duplicated private authorization is never accepted.
fn duplicate_authorization_headers() -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    let value = "Bearer fixture-owner-service".parse().unwrap();
    headers.append("Authorization", value);
    headers.append(
        "Authorization",
        "Bearer fixture-owner-service".parse().unwrap(),
    );
    headers
}

async fn assert_duplicate_bearer_rejected(s: &HandoffScenario) {
    let response = s
        .client
        .get(format!("{}/state", s.base))
        .headers(duplicate_authorization_headers())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
}

async fn assert_untrusted_host_rejected(s: &HandoffScenario, host: Option<&str>) {
    let request = s
        .client
        .get(format!("{}/state", s.base))
        .bearer_auth("fixture-owner-service");
    let request = if let Some(host) = host {
        request.header(reqwest::header::HOST, host)
    } else {
        request
    };
    assert_eq!(
        request.send().await.unwrap().status(),
        reqwest::StatusCode::FORBIDDEN
    );
}

async fn assert_bearer_admission(s: &HandoffScenario) {
    assert_missing_or_invalid_bearer(s, None).await;
    assert_missing_or_invalid_bearer(s, Some("wrong-token")).await;
    assert_duplicate_bearer_rejected(s).await;
}

async fn assert_private_host_admission(s: &HandoffScenario) {
    assert_untrusted_host_rejected(s, None).await;
    assert_untrusted_host_rejected(s, Some("another-hand:8000")).await;
}

async fn assert_inactive_owner(s: &HandoffScenario) {
    let response = s
        .private(reqwest::Method::GET, "state")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let status: serde_json::Value = response.json().await.unwrap();
    assert_eq!(status["active"], false);
    assert_eq!(status["generation"], 0);
    assert_eq!(
        s.status(reqwest::Method::GET, "accounts", None).await,
        reqwest::StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(matches!(
        s.store.resolve("missing").await,
        Err(ProviderAccountError::NotActive)
    ));
}

async fn assert_bounded_staging(s: &HandoffScenario) {
    let oversized = "fixture-secret".repeat(25_000);
    let response = s
        .private(reqwest::Method::POST, "stage")
        .json(&serde_json::json!({
            "public": account(ProviderHand::Coolify, "huge").public,
            "credential": oversized
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!response.text().await.unwrap().contains("fixture-secret"));
}

/// A malformed administrative payload is rejected before storing credentials.
async fn assert_malformed_stage_rejected(s: &HandoffScenario) {
    assert_eq!(
        s.status(
            reqwest::Method::POST,
            "stage",
            Some(serde_json::json!({"malformed":"body"}))
        )
        .await,
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );
}

async fn assert_http_staging(s: &HandoffScenario, first: &ImportAccount) {
    let response = s
        .private(reqwest::Method::POST, "stage")
        .json(&serde_json::json!({
            "public": first.public,
            "credential": first.credential.as_str(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert!(response.bytes().await.unwrap().is_empty());
    assert_malformed_stage_rejected(s).await;
}

async fn stage_replays_and_conflicts(s: &HandoffScenario, first: &ImportAccount) -> String {
    let owner = ProviderHand::Coolify;
    s.store.stage(account(owner, "fixture-two")).await.unwrap();
    let second = account(owner, "fixture-three");
    let second_id = second.public.id.clone();
    s.store.stage(first_with_id(first)).await.unwrap();
    s.store.stage(first_with_id(first)).await.unwrap();
    s.store.stage(second).await.unwrap();
    assert_eq!(
        s.store.stage(account(owner, &first.public.id)).await,
        Err(ProviderAccountError::Conflict)
    );
    let mut conflicting = first_with_id(first);
    conflicting.credential = Zeroizing::new("conflicting value".to_owned());
    assert_eq!(
        s.store.stage(conflicting).await,
        Err(ProviderAccountError::Conflict)
    );
    second_id
}

async fn stage_initial_accounts(s: &HandoffScenario) -> (ImportAccount, String) {
    let first = account(ProviderHand::Coolify, "fixture-one");
    assert_http_staging(s, &first).await;
    let second_id = stage_replays_and_conflicts(s, &first).await;
    (first, second_id)
}

async fn assert_staged_manifest(s: &HandoffScenario) -> (usize, String) {
    let (count, digest) = s.store.manifest().await.unwrap();
    let response = s
        .private(reqwest::Method::GET, "manifest")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let public: serde_json::Value = response.json().await.unwrap();
    assert_eq!(public["count"], count);
    assert_eq!(public["digest"], digest);
    assert!(!public.to_string().contains("credential"));
    assert_eq!(count, 3);
    assert_eq!(digest.len(), 64);
    (count, digest)
}

async fn assert_wrong_key_cannot_activate(s: &HandoffScenario, count: usize, digest: &str) {
    let store = ProviderAccountStore::new(s.pool.clone(), ProviderHand::Coolify, &s.wrong_key)
        .await
        .unwrap();
    assert_eq!(
        store.activate(count, digest).await,
        Err(ProviderAccountError::Credential)
    );
}

async fn assert_activation_rejects_bad_state(s: &HandoffScenario, count: usize, digest: &str) {
    assert_eq!(
        s.store.activate(count - 1, digest).await,
        Err(ProviderAccountError::Conflict)
    );
    assert_wrong_key_cannot_activate(s, count, digest).await;
    assert_eq!(
        s.status(
            reqwest::Method::POST,
            "activate",
            Some(serde_json::json!({"count": count-1, "digest":digest}))
        )
        .await,
        reqwest::StatusCode::CONFLICT
    );
}

async fn assert_public_account_projection(s: &HandoffScenario) {
    let response = s
        .private(reqwest::Method::GET, "accounts")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(!body.contains("disposable-provider-secret"));
    assert!(!body.contains("encrypted_credential"));
}

async fn assert_activation_replay_rejected(
    s: &HandoffScenario,
    first: &ImportAccount,
    count: usize,
    digest: &str,
) {
    assert_eq!(
        s.store.activate(count, digest).await,
        Err(ProviderAccountError::Conflict)
    );
    assert_eq!(
        s.store.stage(first_with_id(first)).await,
        Err(ProviderAccountError::Conflict)
    );
    assert_eq!(s.store.list().await.unwrap().len(), 3);
}

async fn activate_and_assert_public_state(
    s: &HandoffScenario,
    first: &ImportAccount,
    count: usize,
    digest: &str,
) {
    assert_eq!(
        s.status(
            reqwest::Method::POST,
            "activate",
            Some(serde_json::json!({"count":count,"digest":digest}))
        )
        .await,
        reqwest::StatusCode::NO_CONTENT
    );
    assert_public_account_projection(s).await;
    assert_activation_replay_rejected(s, first, count, digest).await;
}

async fn assert_active_http_state(s: &HandoffScenario) {
    let response = s
        .private(reqwest::Method::GET, "state")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["active"], true);
}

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

async fn rename_account(store: &ProviderAccountStore, first_id: &str) -> AccountPublic {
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

async fn assert_complete_handoff(s: &HandoffScenario) -> (ImportAccount, String) {
    assert_bearer_admission(s).await;
    assert_private_host_admission(s).await;
    assert_inactive_owner(s).await;
    assert_bounded_staging(s).await;
    let (first, second_id) = stage_initial_accounts(s).await;
    let (count, digest) = assert_staged_manifest(s).await;
    assert_activation_rejects_bad_state(s, count, &digest).await;
    activate_and_assert_public_state(s, &first, count, &digest).await;
    assert_active_http_state(s).await;
    (first, second_id)
}

async fn assert_account_lifecycle_after_handoff(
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
