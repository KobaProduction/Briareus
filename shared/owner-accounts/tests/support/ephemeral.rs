//! Synthetic, disposable localhost PostgreSQL for owner-backed Hand
//! executable contracts. Never accepts an existing DSN or production key.
#![allow(dead_code)]

use std::{net::TcpListener, path::PathBuf, process::Command};

use briareus_owner_accounts::{
    AccountPublic, ImportAccount, Owner, OwnerStore, SignozGrant, SignozRuntimePolicy,
};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use zeroize::Zeroizing;

pub const ACCOUNT_ID: &str = "00000000-0000-4000-8000-000000000001";
pub const PG_PASSWORD: &str = "synthetic-only-temporary-pg-password";

pub struct Account<'a> {
    pub id: &'a str,
    pub alias: &'a str,
    pub base_url: &'a str,
    pub credential: &'a str,
}

pub struct PgTestFixture {
    root: tempfile::TempDir,
    bin: PathBuf,
    port: u16,
    key: Zeroizing<String>,
    _pool: PgPool,
    pub store: OwnerStore,
}

impl PgTestFixture {
    pub async fn start(owner: Owner, account: Option<Account<'_>>) -> Self {
        let bin = PathBuf::from(
            std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
                .expect("disposable PostgreSQL toolchain required: BRIAREUS_TEST_PG_BIN_DIR"),
        );
        assert!(
            bin.is_absolute() && bin.join("initdb").is_file() && bin.join("pg_ctl").is_file(),
            "a disposable PostgreSQL initdb/pg_ctl toolchain is required"
        );
        let root = tempfile::Builder::new()
            .prefix("briareus-owner-fixture-")
            .tempdir_in("/tmp")
            .expect("cannot create disposable owner fixture");
        let data = root.path().join("data");
        let socket = root.path().join("socket");
        std::fs::create_dir(&socket).unwrap();
        let reservation = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = reservation.local_addr().unwrap().port();
        drop(reservation);

        let init = Command::new(bin.join("initdb"))
            .args([
                "--no-instructions",
                "--auth-local=trust",
                "--auth-host=trust",
                "-U",
                "postgres",
                "-D",
            ])
            .arg(&data)
            .output()
            .expect("cannot start disposable initdb");
        assert!(
            init.status.success(),
            "disposable initdb failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        let start = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(&data)
            .arg("-o")
            .arg(format!(
                "-c listen_addresses=127.0.0.1 -c unix_socket_directories={} -p {port}",
                socket.display(),
            ))
            .arg("-l")
            .arg(root.path().join("postgres.log"))
            .args(["-w", "start"])
            .output()
            .expect("cannot launch disposable PostgreSQL");
        assert!(
            start.status.success(),
            "disposable postgres failed: {}",
            String::from_utf8_lossy(&start.stderr)
        );

        let pool = PgPoolOptions::new()
            .max_connections(3)
            .connect_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(port)
                    .username("postgres")
                    .password(PG_PASSWORD)
                    .database("postgres")
                    .options([("search_path", owner.schema())]),
            )
            .await
            .expect("disposable PostgreSQL unavailable");
        OwnerStore::prepare_empty(&pool, owner).await.unwrap();
        if matches!(owner, Owner::Github | Owner::Gitlab) {
            sqlx::query("INSERT INTO git_runtime_policy(id,revision,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled) VALUES(1,1,TRUE,TRUE,FALSE)")
                .execute(&pool).await.unwrap();
        }
        if owner == Owner::Signoz {
            sqlx::query(
                "INSERT INTO signoz_alert_policy(id,revision,grants_json) VALUES(1,1,'[]')",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        let key = Zeroizing::new(fernet::Fernet::generate_key());
        let store = OwnerStore::new(pool.clone(), owner, &key).await.unwrap();
        if let Some(account) = account {
            let auth_type = match owner {
                Owner::Coolify => "coolify_api_token",
                Owner::Github => "github_token",
                Owner::Gitlab => "private_token",
                Owner::Grafana => "grafana_service_token",
                Owner::Signoz => "signoz_api_key",
            };
            store
                .stage(ImportAccount {
                    public: AccountPublic {
                        id: account.id.into(),
                        alias: account.alias.into(),
                        provider: owner.provider().into(),
                        auth_type: auth_type.into(),
                        base_url: account.base_url.into(),
                        external_id: None,
                        verify_tls: true,
                        ca_cert_pem: None,
                        enabled: true,
                        created_at: "2026-12-07T01:00:00Z".into(),
                        updated_at: "2026-12-07T01:00:00Z".into(),
                        commit_identity: None,
                        revision: 1,
                    },
                    credential: Zeroizing::new(account.credential.into()),
                })
                .await
                .unwrap();
        }
        let (count, digest) = store.manifest().await.unwrap();
        store.activate(count, &digest).await.unwrap();
        Self {
            root,
            bin,
            port,
            key,
            _pool: pool,
            store,
        }
    }

    /// Change the disposable SigNoz policy through owner-local CAS, not a
    /// simulated Control Panel HTTP service.
    pub async fn set_signoz_grant(&self, writes: bool, test_notifications: bool) {
        let current = self.store.signoz_policy().await.unwrap();
        let policy = SignozRuntimePolicy {
            revision: current.revision + 1,
            grants: if writes {
                vec![SignozGrant {
                    account_id: ACCOUNT_ID.into(),
                    account_revision: "2026-12-07T01:00:00Z".into(),
                    test_notifications_enabled: test_notifications,
                }]
            } else {
                Vec::new()
            },
        };
        self.store
            .update_signoz_policy(current.revision, policy)
            .await
            .unwrap();
    }

    /// The new executable has no Panel account dependency. Only this
    /// ephemeral localhost database and newly generated key are injected.
    pub fn envs(&self) -> [(String, String); 6] {
        [
            ("BRIAREUS_ENCRYPTION_KEY".into(), self.key.to_string()),
            ("POSTGRES_HOST".into(), "127.0.0.1".into()),
            ("POSTGRES_PORT".into(), self.port.to_string()),
            ("POSTGRES_DATABASE".into(), "postgres".into()),
            ("POSTGRES_USERNAME".into(), "postgres".into()),
            ("POSTGRES_PASSWORD".into(), PG_PASSWORD.into()),
        ]
    }
}

impl Drop for PgTestFixture {
    fn drop(&mut self) {
        let _ = Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(self.root.path().join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .output();
    }
}
