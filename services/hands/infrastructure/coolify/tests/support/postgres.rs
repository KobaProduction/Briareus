//! Disposable account database for native Coolify wire acceptance. Never
//! accepts a production DSN, node password or existing PG data directory.
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{net::TcpListener, path::PathBuf, process::Command};

pub struct FixturePostgres {
    root: tempfile::TempDir,
    bin: PathBuf,
    pub port: u16,
}
impl FixturePostgres {
    pub fn start() -> Self {
        let bin = PathBuf::from(
            std::env::var("BRIAREUS_TEST_PG_BIN_DIR")
                .expect("Coolify native MCP tests require explicit disposable PostgreSQL toolchain (BRIAREUS_TEST_PG_BIN_DIR)")
        );
        assert!(
            bin.is_absolute() && bin.join("initdb").is_file() && bin.join("pg_ctl").is_file(),
            "a local disposable initdb + pg_ctl toolchain is required"
        );
        let root = tempfile::Builder::new()
            .prefix("briareus-coolify-owner-test-")
            .tempdir_in("/tmp")
            .unwrap();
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
            .expect("cannot start isolated PostgreSQL initdb");
        assert!(
            init.status.success(),
            "isolated PostgreSQL initdb failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        let started = Command::new(bin.join("pg_ctl"))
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
            .expect("cannot start isolated PostgreSQL cluster");
        assert!(
            started.status.success(),
            "isolated PostgreSQL startup failed: {}",
            String::from_utf8_lossy(&started.stderr)
        );
        Self { root, bin, port }
    }
    pub async fn pool(&self) -> PgPool {
        PgPoolOptions::new()
            .max_connections(2)
            .connect_with(
                PgConnectOptions::new_without_pgpass()
                    .host("127.0.0.1")
                    .port(self.port)
                    .username("postgres")
                    .password("synthetic-unused-no-live-token")
                    .database("postgres")
                    .options([("search_path", "coolify_hand")]),
            )
            .await
            .expect("isolated PostgreSQL connection failed")
    }
}
impl Drop for FixturePostgres {
    fn drop(&mut self) {
        let _ = Command::new(self.bin.join("pg_ctl"))
            .arg("-D")
            .arg(self.root.path().join("data"))
            .args(["-m", "immediate", "-w", "stop"])
            .output();
    }
}
