//! Explicit disposable PostgreSQL acceptance. Never accepts a production DSN.
use briareus_owner_accounts::{
    AccountMutation, AccountPublic, ImportAccount, OWNER_ACCOUNTS_PATH, Owner, OwnerError,
    OwnerStore, owner_accounts_router,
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
    fn start() -> Self {
        let bin = std::path::PathBuf::from(
            std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
                .expect("an explicit disposable PostgreSQL toolchain is required"),
        );
        assert!(bin.is_absolute() && bin.join("initdb").is_file() && bin.join("pg_ctl").is_file());
        let root = tempfile::Builder::new()
            .prefix("briareus-owner-accounts-pg-")
            .tempdir_in("/tmp")
            .unwrap();
        let data = root.path().join("data");
        let socket = root.path().join("socket");
        std::fs::create_dir(&socket).unwrap();
        let init = std::process::Command::new(bin.join("initdb"))
            .args([
                "--no-instructions",
                "--auth-local=trust",
                "--auth-host=reject",
                "-U",
                "postgres",
                "-D",
            ])
            .arg(&data)
            .output()
            .expect("cannot launch private initdb");
        assert!(
            init.status.success(),
            "private initdb failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        let start = std::process::Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(&data)
            .arg("-o")
            .arg(format!(
                "-c listen_addresses='' -c unix_socket_directories={} -p 25494",
                socket.display(),
            ))
            .arg("-l")
            .arg(root.path().join("postgres.log"))
            .args(["-w", "start"])
            .output()
            .expect("cannot launch private pg_ctl");
        assert!(
            start.status.success(),
            "private PostgreSQL startup failed: {}",
            String::from_utf8_lossy(&start.stderr)
        );
        Self { root, bin }
    }
    async fn pool(&self, owner: Owner) -> PgPool {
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

fn account(owner: Owner, alias: &str) -> ImportAccount {
    ImportAccount {
        public: AccountPublic {
            id: Uuid::new_v4().to_string(),
            alias: alias.into(),
            provider: owner.provider().into(),
            auth_type: match owner {
                Owner::Coolify => "coolify_api_token",
                Owner::Github => "github_token",
                Owner::Gitlab => "private_token",
                Owner::Grafana => "grafana_service_token",
                Owner::Signoz => "signoz_api_key",
            }
            .into(),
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

#[tokio::test]
#[ignore = "requires explicit disposable local PostgreSQL binary toolchain"]
async fn owner_handoff_durability_cas_revocation_and_namespace_isolation() {
    let fixture = DisposablePostgres::start();
    let owner = Owner::Coolify;
    let pool = fixture.pool(owner).await;
    let key = fernet::Fernet::generate_key();
    let wrong_key = fernet::Fernet::generate_key();

    assert!(matches!(
        OwnerStore::new(pool.clone(), owner, &key).await,
        Err(OwnerError::Storage)
    ));
    OwnerStore::prepare_empty(&pool, owner).await.unwrap();
    let store = OwnerStore::new(pool.clone(), owner, &key).await.unwrap();
    let router = owner_accounts_router(store.clone(), "fixture-owner-service").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}{}",
        listener.local_addr().unwrap(),
        OWNER_ACCOUNTS_PATH
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let private = |method: reqwest::Method, route: &str| {
        client
            .request(method, format!("{base}/{route}"))
            .header(
                reqwest::header::HOST,
                format!("{}:8000", owner.private_host()),
            )
            .bearer_auth("fixture-owner-service")
    };
    assert_eq!(
        client
            .get(format!("{base}/state"))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{base}/state"))
            .bearer_auth("wrong-token")
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    let mut duplicated = reqwest::header::HeaderMap::new();
    duplicated.append(
        "Authorization",
        "Bearer fixture-owner-service".parse().unwrap(),
    );
    duplicated.append(
        "Authorization",
        "Bearer fixture-owner-service".parse().unwrap(),
    );
    assert_eq!(
        client
            .get(format!("{base}/state"))
            .headers(duplicated)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{base}/state"))
            .bearer_auth("fixture-owner-service")
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(format!("{base}/state"))
            .header(reqwest::header::HOST, "another-hand:8000")
            .bearer_auth("fixture-owner-service")
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::FORBIDDEN
    );
    let status = private(reqwest::Method::GET, "state").send().await.unwrap();
    assert_eq!(status.status(), reqwest::StatusCode::OK);
    assert_eq!(status.headers()["cache-control"], "no-store");
    let status: serde_json::Value = status.json().await.unwrap();
    assert_eq!(status["active"], false);
    assert_eq!(status["generation"], 0);
    assert_eq!(
        private(reqwest::Method::GET, "accounts")
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(matches!(
        store.resolve("missing").await,
        Err(OwnerError::NotActive)
    ));
    // Bounded before a credential-bearing JSON body enters the store.
    let oversized = "fixture-secret".repeat(25_000);
    let response = private(reqwest::Method::POST, "stage")
        .json(&serde_json::json!({"public":account(owner,"huge").public,"credential":oversized}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);
    assert!(!response.text().await.unwrap().contains("fixture-secret"));

    let first = account(owner, "fixture-one");
    let first_id = first.public.id.clone();
    let first_response = private(reqwest::Method::POST, "stage")
        .json(&serde_json::json!({
            "public":first.public,
            "credential":first.credential.as_str(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(first_response.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(first_response.headers()["cache-control"], "no-store");
    assert!(first_response.bytes().await.unwrap().is_empty());
    assert_eq!(
        private(reqwest::Method::POST, "stage")
            .json(&serde_json::json!({"malformed":"body"}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );
    store.stage(account(owner, "fixture-two")).await.unwrap();
    let second = account(owner, "fixture-three");
    let second_id = second.public.id.clone();
    store.stage(first_with_id(&first)).await.unwrap();
    store.stage(first_with_id(&first)).await.unwrap();
    store.stage(second).await.unwrap();

    let shadowing_id = account(owner, &first_id);
    assert_eq!(store.stage(shadowing_id).await, Err(OwnerError::Conflict));

    let mut conflicting = first_with_id(&first);
    conflicting.credential = Zeroizing::new("conflicting value".to_owned());
    assert_eq!(store.stage(conflicting).await, Err(OwnerError::Conflict));

    let (count, digest) = store.manifest().await.unwrap();
    let manifest = private(reqwest::Method::GET, "manifest")
        .send()
        .await
        .unwrap();
    assert_eq!(manifest.status(), reqwest::StatusCode::OK);
    let public_manifest: serde_json::Value = manifest.json().await.unwrap();
    assert_eq!(public_manifest["count"], count);
    assert_eq!(public_manifest["digest"], digest);
    assert!(!public_manifest.to_string().contains("credential"));
    assert_eq!(count, 3);
    assert_eq!(digest.len(), 64);
    assert_eq!(
        store.activate(count - 1, &digest).await,
        Err(OwnerError::Conflict)
    );
    let wrong = OwnerStore::new(pool.clone(), owner, &wrong_key)
        .await
        .unwrap();
    assert_eq!(
        wrong.activate(count, &digest).await,
        Err(OwnerError::Credential)
    );
    assert_eq!(
        private(reqwest::Method::POST, "activate")
            .json(&serde_json::json!({"count":count-1, "digest":digest}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::CONFLICT
    );
    assert_eq!(
        private(reqwest::Method::POST, "activate")
            .json(&serde_json::json!({"count":count, "digest":digest}))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NO_CONTENT
    );
    let accounts_response = private(reqwest::Method::GET, "accounts")
        .send()
        .await
        .unwrap();
    assert_eq!(accounts_response.status(), reqwest::StatusCode::OK);
    let accounts_body = accounts_response.text().await.unwrap();
    assert!(!accounts_body.contains("disposable-provider-secret"));
    assert!(!accounts_body.contains("encrypted_credential"));
    assert_eq!(
        private(reqwest::Method::GET, "state")
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()["active"],
        true
    );
    assert_eq!(
        store.activate(count, &digest).await,
        Err(OwnerError::Conflict)
    );
    assert_eq!(
        store.stage(first_with_id(&first)).await,
        Err(OwnerError::Conflict)
    );
    assert_eq!(store.list().await.unwrap().len(), 3);

    let reopened = OwnerStore::new(pool.clone(), owner, &key).await.unwrap();
    assert_eq!(
        reopened
            .resolve("fixture-one")
            .await
            .unwrap()
            .credential
            .as_str(),
        "disposable-provider-secret"
    );
    assert_eq!(
        reopened.resolve(&first_id).await.unwrap().public.alias,
        "fixture-one"
    );
    assert_eq!(
        wrong.resolve("fixture-one").await.err(),
        Some(OwnerError::Credential)
    );

    let before = reopened.resolve(&first_id).await.unwrap().public;
    let mut changed = before.clone();
    changed.alias = "fixture-renamed".into();
    changed.revision += 1;
    let updated = reopened
        .upsert(AccountMutation {
            public: changed.clone(),
            expected_revision: Some(before.revision),
            credential: None,
        })
        .await
        .unwrap();
    assert_eq!(updated.revision, 2);
    assert_eq!(
        reopened
            .resolve("fixture-renamed")
            .await
            .unwrap()
            .credential
            .as_str(),
        "disposable-provider-secret"
    );
    assert_eq!(
        reopened.resolve("fixture-one").await.err(),
        Some(OwnerError::Unavailable)
    );
    assert_eq!(
        reopened
            .upsert(AccountMutation {
                public: changed.clone(),
                expected_revision: Some(1),
                credential: None
            })
            .await
            .err(),
        Some(OwnerError::Conflict)
    );

    let mut shadowing_alias = updated.clone();
    shadowing_alias.alias = second_id.clone();
    shadowing_alias.revision += 1;
    assert_eq!(
        reopened
            .upsert(AccountMutation {
                public: shadowing_alias,
                expected_revision: Some(updated.revision),
                credential: None,
            })
            .await
            .err(),
        Some(OwnerError::Conflict),
    );

    let mut insecure = updated.clone();
    insecure.base_url = "https://another-provider.example.test".into();
    insecure.revision += 1;
    assert_eq!(
        reopened
            .upsert(AccountMutation {
                public: insecure.clone(),
                expected_revision: Some(2),
                credential: None
            })
            .await
            .err(),
        Some(OwnerError::Credential)
    );
    let new_account = reopened
        .upsert(AccountMutation {
            public: insecure,
            expected_revision: Some(2),
            credential: Some(Zeroizing::new("replaced-credential".to_string())),
        })
        .await
        .unwrap();
    assert_eq!(new_account.revision, 3);
    assert_eq!(
        reopened
            .resolve(&first_id)
            .await
            .unwrap()
            .credential
            .as_str(),
        "replaced-credential"
    );

    let (a, b) = tokio::join!(reopened.revoke(&first_id, 3), reopened.revoke(&first_id, 3),);
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(
        reopened.resolve(&first_id).await.err(),
        Some(OwnerError::Unavailable)
    );
    assert!(
        reopened
            .list()
            .await
            .unwrap()
            .iter()
            .any(|a| a.id == first_id && !a.enabled)
    );
    assert_eq!(
        reopened.revoke(&first_id, 3).await.err(),
        Some(OwnerError::Conflict)
    );

    // Broken encrypted storage must fail closed even after successful handoff.
    sqlx::query("UPDATE owner_accounts SET encrypted_credential='invalid' WHERE id=$1")
        .bind(second_id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        reopened.resolve("fixture-three").await.err(),
        Some(OwnerError::Credential)
    );

    // The administrative HTTP boundary runs against the same authoritative
    // owner state; it never exposes the underlying credential in any reply.
    let created = account(owner, "fixture-http-created");
    let created_id = created.public.id.clone();
    let upsert_response = private(reqwest::Method::PUT, &format!("accounts/{created_id}"))
        .json(&serde_json::json!({
            "public":created.public,
            "credential":created.credential.as_str(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(upsert_response.status(), reqwest::StatusCode::OK);
    let response_body = upsert_response.text().await.unwrap();
    assert!(!response_body.contains("disposable-provider-secret"));
    assert!(!response_body.contains("encrypted_credential"));
    let saved: serde_json::Value = serde_json::from_str(&response_body).unwrap();
    assert_eq!(saved["revision"], 1);
    assert_eq!(
        private(reqwest::Method::PUT, "accounts/wrong-id")
            .json(&serde_json::json!({
                "public":saved,
                "expected_revision":1
            }))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        private(reqwest::Method::PUT, &format!("accounts/{created_id}"))
            .json(&serde_json::json!({
                "public":saved,
                "expected_revision":1,
            }))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::CONFLICT
    );
    assert_eq!(
        private(
            reqwest::Method::POST,
            &format!("accounts/{created_id}/revoke")
        )
        .json(&serde_json::json!({"expected_revision":1}))
        .send()
        .await
        .unwrap()
        .status(),
        reqwest::StatusCode::OK
    );
    assert_eq!(
        reopened.resolve(&created_id).await.err(),
        Some(OwnerError::Unavailable)
    );
    assert_eq!(
        private(
            reqwest::Method::POST,
            &format!("accounts/{created_id}/revoke")
        )
        .json(&serde_json::json!({"expected_revision":1}))
        .send()
        .await
        .unwrap()
        .status(),
        reqwest::StatusCode::CONFLICT
    );
    assert_eq!(
        private(reqwest::Method::POST, "stage")
            .json(&serde_json::json!({
                "public":created.public,
                "credential":"disposable-provider-secret"
            }))
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::CONFLICT
    );
    assert_eq!(
        private(reqwest::Method::GET, "accounts")
            .send()
            .await
            .unwrap()
            .json::<Vec<serde_json::Value>>()
            .await
            .unwrap()
            .len(),
        4
    );

    let gh_pool = fixture.pool(Owner::Github).await;
    OwnerStore::prepare_empty(&gh_pool, Owner::Github)
        .await
        .unwrap();
    let github = OwnerStore::new(
        gh_pool.clone(),
        Owner::Github,
        &fernet::Fernet::generate_key(),
    )
    .await
    .unwrap();
    github
        .stage(account(Owner::Github, "github-only"))
        .await
        .unwrap();
    let (gh_count, gh_digest) = github.manifest().await.unwrap();
    github.activate(gh_count, &gh_digest).await.unwrap();
    assert_eq!(github.list().await.unwrap().len(), 1);
    // The fourth HTTP-created account remains as a disabled tombstone.
    assert_eq!(reopened.list().await.unwrap().len(), 4);
    assert_eq!(
        github.resolve("fixture-renamed").await.err(),
        Some(OwnerError::Unavailable)
    );
    server.abort();
    gh_pool.close().await;
    pool.close().await;
}

fn first_with_id(original: &ImportAccount) -> ImportAccount {
    ImportAccount {
        public: original.public.clone(),
        credential: Zeroizing::new(original.credential.as_str().to_owned()),
    }
}
