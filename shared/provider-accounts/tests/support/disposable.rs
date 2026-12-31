use briareus_provider_accounts::ProviderHand;
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
/// Starts a disposable Unix-socket-only cluster. A production DSN, host,
/// password, TCP listener or existing PostgreSQL data directory is never used.
pub struct DisposablePostgres {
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

    pub fn start() -> Self {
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
    pub async fn pool(&self, owner: ProviderHand) -> PgPool {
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
