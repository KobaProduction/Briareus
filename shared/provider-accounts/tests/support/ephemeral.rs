//! Synthetic, disposable localhost PostgreSQL for owner-backed Hand
//! executable contracts. Never accepts an existing DSN or production key.
#![allow(dead_code)]

use std::{net::TcpListener, path::PathBuf, process::Command};

use briareus_provider_accounts::{
    AccountPublic, ImportAccount, ProviderAccountStore, ProviderHand, SignozGrant,
    SignozRuntimePolicy,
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

#[derive(Clone, Copy)]
pub enum SignozGrantMode {
    Denied,
    RulesOnly,
    RulesAndNotifications,
}

pub(super) struct Cluster {
    root: tempfile::TempDir,
    bin: PathBuf,
}

pub struct PgTestFixture {
    _cluster: Cluster,
    port: u16,
    key: Zeroizing<String>,
    _pool: PgPool,
    pub store: ProviderAccountStore,
}

impl PgTestFixture {
    fn postgres_bins() -> PathBuf {
        let bin = PathBuf::from(
            std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
                .expect("disposable PostgreSQL toolchain required: BRIAREUS_TEST_PG_BIN_DIR"),
        );
        assert!(
            bin.is_absolute() && bin.join("initdb").is_file() && bin.join("pg_ctl").is_file(),
            "a disposable PostgreSQL initdb/pg_ctl toolchain is required"
        );
        bin
    }

    fn temporary_cluster() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::Builder::new()
            .prefix("briareus-owner-fixture-")
            .tempdir_in("/tmp")
            .expect("cannot create disposable owner fixture");
        let data = root.path().join("data");
        let socket = root.path().join("socket");
        std::fs::create_dir(&socket).unwrap();
        (root, data, socket)
    }

    fn initdb(bin: &std::path::Path, data: &std::path::Path) {
        let result = Command::new(bin.join("initdb"))
            .args([
                "--no-instructions",
                "--no-sync",
                "--lc-messages=C",
                "--auth-local=trust",
                "--auth-host=trust",
                "--username=postgres",
                "-D",
            ])
            .arg(data)
            .output()
            .expect("cannot start disposable initdb");
        assert!(
            result.status.success(),
            "disposable initdb failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    fn startup_command(
        bin: &std::path::Path,
        root: &std::path::Path,
        socket: &std::path::Path,
        data: &std::path::Path,
        port: u16,
    ) -> Command {
        let mut command = Command::new(bin.join("pg_ctl"));
        command
            .env("LC_ALL", "C")
            .arg("-D")
            .arg(data)
            .arg("-o")
            .arg(format!(
                "-c listen_addresses=127.0.0.1 -c unix_socket_directories={} -p {port}",
                socket.display()
            ))
            .arg("-l")
            .arg(root.join(format!("postgres-{port}.log")))
            .args(["-w", "start"]);
        command
    }

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    pub(super) fn start_cluster(first: Option<u16>) -> (Cluster, u16) {
        let bin = Self::postgres_bins();
        let (root, data, socket) = Self::temporary_cluster();
        Self::initdb(&bin, &data);
        let cluster = Cluster { root, bin };
        let mut port = first.unwrap_or_else(Self::free_port);
        for attempt in 1..=3 {
            let cmd =
                Self::startup_command(&cluster.bin, cluster.root.path(), &socket, &data, port);
            if Self::try_start(cmd, &cluster, port, attempt) {
                return (cluster, port);
            }
            port = Self::free_port();
        }
        unreachable!("last failed startup panics")
    }

    fn try_start(mut cmd: Command, cluster: &Cluster, port: u16, attempt: u8) -> bool {
        let result = cmd.output().expect("cannot launch disposable PostgreSQL");
        if result.status.success() {
            return true;
        }
        let root = cluster.root.path();
        let log =
            std::fs::read_to_string(root.join(format!("postgres-{port}.log"))).unwrap_or_default();
        let collision = log.lines().any(|line| {
            line.contains("could not bind IPv4 address") && line.contains("Address already in use")
        });
        if collision && attempt < 3 && !root.join("data/postmaster.pid").exists() {
            return false;
        }
        panic!(
            "disposable postgres failed: {}\n{log}",
            String::from_utf8_lossy(&result.stderr)
        )
    }

    async fn owner_pool(owner: ProviderHand, port: u16) -> PgPool {
        PgPoolOptions::new()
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
            .expect("disposable PostgreSQL unavailable")
    }

    async fn prepare_policy(pool: &PgPool, owner: ProviderHand) {
        ProviderAccountStore::prepare_empty(pool, owner)
            .await
            .unwrap();
        let statement = match owner {
            ProviderHand::Github | ProviderHand::Gitlab => Some(
                "INSERT INTO git_runtime_policy(id,revision,local_first_guidance,local_git_transport_enabled,remote_source_mutations_enabled) VALUES(1,1,TRUE,TRUE,FALSE)",
            ),
            ProviderHand::Signoz => {
                Some("INSERT INTO signoz_alert_policy(id,revision,grants_json) VALUES(1,1,'[]')")
            }
            _ => None,
        };
        if let Some(statement) = statement {
            sqlx::query(statement).execute(pool).await.unwrap();
        }
    }

    pub(super) fn auth_type(owner: ProviderHand) -> &'static str {
        match owner {
            ProviderHand::Extension(_) => unreachable!("built-in fixtures only"),
            ProviderHand::Waylane => "waylane_api_key",
            ProviderHand::Coolify => "coolify_api_token",
            ProviderHand::Github => "github_token",
            ProviderHand::Gitlab => "private_token",
            ProviderHand::Grafana => "grafana_service_token",
            ProviderHand::Signoz => "signoz_api_key",
        }
    }

    fn imported_public(owner: ProviderHand, account: &Account<'_>) -> AccountPublic {
        AccountPublic {
            settings: None,
            id: account.id.into(),
            alias: account.alias.into(),
            provider: owner.provider().into(),
            auth_type: Self::auth_type(owner).into(),
            base_url: account.base_url.into(),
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

    async fn stage_account(
        store: &ProviderAccountStore,
        owner: ProviderHand,
        account: Account<'_>,
    ) {
        store
            .stage(ImportAccount {
                public: Self::imported_public(owner, &account),
                credential: Zeroizing::new(account.credential.into()),
            })
            .await
            .unwrap();
    }

    async fn activate(store: &ProviderAccountStore) {
        let (count, digest) = store.manifest().await.unwrap();
        store.activate(count, &digest).await.unwrap();
    }

    fn signoz_grants(mode: SignozGrantMode) -> Vec<SignozGrant> {
        match mode {
            SignozGrantMode::Denied => Vec::new(),
            SignozGrantMode::RulesOnly | SignozGrantMode::RulesAndNotifications => {
                vec![SignozGrant {
                    account_id: ACCOUNT_ID.into(),
                    account_revision: "2026-12-07T01:00:00Z".into(),
                    test_notifications_enabled: matches!(
                        mode,
                        SignozGrantMode::RulesAndNotifications
                    ),
                }]
            }
        }
    }

    async fn stage_requested_account(
        store: &ProviderAccountStore,
        owner: ProviderHand,
        account: Option<Account<'_>>,
    ) {
        if let Some(account) = account {
            Self::stage_account(store, owner, account).await;
        }
    }

    async fn loaded_provider_accounts(
        owner: ProviderHand,
        pool: &PgPool,
        account: Option<Account<'_>>,
    ) -> (Zeroizing<String>, ProviderAccountStore) {
        Self::prepare_policy(pool, owner).await;
        let key = Zeroizing::new(fernet::Fernet::generate_key());
        let store = ProviderAccountStore::new(pool.clone(), owner, &key)
            .await
            .unwrap();
        Self::stage_requested_account(&store, owner, account).await;
        Self::activate(&store).await;
        (key, store)
    }

    pub async fn start(owner: ProviderHand, account: Option<Account<'_>>) -> Self {
        let (cluster, port) = Self::start_cluster(None);
        let pool = Self::owner_pool(owner, port).await;
        let (key, store) = Self::loaded_provider_accounts(owner, &pool, account).await;
        Self {
            _cluster: cluster,
            port,
            key,
            _pool: pool,
            store,
        }
    }

    /// Change the disposable SigNoz policy through owner-local CAS, not a
    /// simulated Control Panel HTTP service.
    pub async fn set_signoz_grant(&self, mode: SignozGrantMode) {
        let current = self.store.signoz_policy().await.unwrap();
        let policy = SignozRuntimePolicy {
            revision: current.revision + 1,
            grants: Self::signoz_grants(mode),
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

impl Drop for Cluster {
    fn drop(&mut self) {
        let _ = Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(self.root.path().join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .output();
    }
}
