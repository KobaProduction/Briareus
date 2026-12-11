//! Disposable owner-local PostgreSQL fixture; never points to production state.
use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
};

fn unused_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Disposable localhost PostgreSQL for owner-backed Server wire acceptance.
/// No production DSN, node password or existing data is ever used.
pub struct TestPostgres {
    root: tempfile::TempDir,
    bin: PathBuf,
    port: u16,
    _pool: sqlx::PgPool,
}
impl TestPostgres {
    fn bin_dir() -> PathBuf {
        let bin = std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
            .map(PathBuf::from)
            .or_else(|_| {
                let output = Command::new("pg_config").arg("--bindir").output()?;
                if !output.status.success() {
                    return Err(std::io::Error::other("pg_config --bindir failed"));
                }
                Ok(PathBuf::from(
                    String::from_utf8_lossy(&output.stdout).trim(),
                ))
            })
            .expect("disposable PostgreSQL binaries required (BRIAREUS_TEST_PG_BIN_DIR)");
        assert!(
            bin.is_absolute() && bin.join("initdb").is_file() && bin.join("pg_ctl").is_file(),
            "a disposable PostgreSQL initdb/pg_ctl toolchain is required"
        );
        bin
    }

    fn initialize_cluster(bin: &Path, data: &Path) {
        let result = Command::new(bin.join("initdb"))
            .args([
                "--no-instructions",
                "--auth-local=trust",
                "--auth-host=trust",
                "-U",
                "postgres",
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

    fn start_cluster(bin: &Path, root: &Path, data: &Path, socket: &Path, port: u16) {
        let result = Command::new(bin.join("pg_ctl"))
            .arg("-D")
            .arg(data)
            .arg("-o")
            .arg(format!(
                "-c listen_addresses=127.0.0.1 -c unix_socket_directories={} -p {port}",
                socket.display()
            ))
            .arg("-l")
            .arg(root.join("postgres.log"))
            .args(["-w", "start"])
            .output()
            .expect("cannot launch disposable PostgreSQL");
        assert!(
            result.status.success(),
            "disposable postgres failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    async fn policy_pool(port: u16) -> sqlx::PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect_with(
                sqlx::postgres::PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(port)
                    .username("postgres")
                    .password("synthetic-test-password")
                    .database("postgres"),
            )
            .await
            .expect("disposable PostgreSQL unavailable")
    }

    async fn legacy_policy_table(pool: &sqlx::PgPool) {
        sqlx::query(
            "CREATE TABLE public.runtime_settings (
            id INTEGER PRIMARY KEY,
            terminal_max_concurrent_processes INTEGER NOT NULL,
            terminal_max_exec_timeout_seconds INTEGER NOT NULL,
            terminal_max_job_runtime_seconds INTEGER NOT NULL
        )",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO public.runtime_settings VALUES (1,1,10,30)")
            .execute(pool)
            .await
            .unwrap();
    }

    async fn migrate_owner_policy(pool: &sqlx::PgPool) {
        Self::legacy_policy_table(pool).await;
        sqlx::raw_sql(include_str!(
            "../../migrations/0001_owner_terminal_policy.sql"
        ))
        .execute(pool)
        .await
        .expect("owner policy migration rejected fixture");
    }

    fn temporary_cluster() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::Builder::new()
            .prefix("briareus-server-owner-wire-")
            .tempdir_in("/tmp")
            .unwrap();
        let data = root.path().join("data");
        let socket = root.path().join("socket");
        fs::create_dir(&socket).unwrap();
        (root, data, socket)
    }

    pub async fn start() -> Self {
        let bin = Self::bin_dir();
        let (root, data, socket) = Self::temporary_cluster();
        let port = unused_port();
        Self::initialize_cluster(&bin, &data);
        Self::start_cluster(&bin, root.path(), &data, &socket, port);
        let pool = Self::policy_pool(port).await;
        Self::migrate_owner_policy(&pool).await;
        Self {
            root,
            bin,
            port,
            _pool: pool,
        }
    }

    pub fn pool(&self) -> sqlx::PgPool {
        self._pool.clone()
    }

    pub fn set_env(&self, command: &mut Command) {
        command
            .env("POSTGRES_HOST", "127.0.0.1")
            .env("POSTGRES_PORT", self.port.to_string())
            .env("POSTGRES_USERNAME", "postgres")
            .env("POSTGRES_DATABASE", "postgres")
            .env("POSTGRES_PASSWORD", "synthetic-test-password");
    }
}
impl Drop for TestPostgres {
    fn drop(&mut self) {
        let stopped = Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(self.root.path().join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .output()
            .is_ok_and(|r| r.status.success());
        if !stopped {
            let empty = tempfile::tempdir().unwrap();
            let retained = std::mem::replace(&mut self.root, empty).keep();
            eprintln!("Review disposable PostgreSQL process before cleaning {retained:?}");
        }
    }
}
