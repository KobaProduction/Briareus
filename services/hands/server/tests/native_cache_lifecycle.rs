//! Opt-in real process/CLI acceptance. The production process-reference
//! guard deliberately fails closed if unrelated same-UID processes cannot
//! be inspected. Run on an isolated Server PID namespace, not host CI.
use briareus_server::cache_ownership::{lease_key, record};
use serde_json::Value;
use std::{
    fs::{self, File},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

#[path = "support/postgres.rs"]
pub mod owner_pg;

fn age_fixture(path: &Path, time: SystemTime) {
    if path.is_dir() {
        for child in fs::read_dir(path).unwrap() {
            age_fixture(&child.unwrap().path(), time);
        }
    }
    File::open(path).unwrap().set_modified(time).unwrap();
}

struct Fixture {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    cache: PathBuf,
    project: PathBuf,
    build: PathBuf,
}
impl Fixture {
    fn write_cache_artifacts(build: &Path) {
        fs::write(
            build.join("CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        fs::write(build.join("debug/.cargo-lock"), b"").unwrap();
        fs::write(build.join("debug/fixture.o"), b"disposable").unwrap();
    }

    fn prepare_cargo_cache(cache: &Path, project: &Path, build: &Path) {
        fs::create_dir_all(project).unwrap();
        fs::create_dir_all(build.join("debug")).unwrap();
        fs::create_dir_all(cache.join(".leases")).unwrap();
        fs::write(
            cache
                .join(".leases")
                .join(format!("{}.lock", lease_key(project))),
            b"",
        )
        .unwrap();
        Self::write_cache_artifacts(build);
        record(cache, project, build, true).unwrap();
        fs::remove_dir(project).unwrap();
    }

    fn expire_cache(&self) {
        // Only the isolated fixture is aged; never mutate system time/live cache.
        let old = SystemTime::now() - Duration::from_secs(25 * 3600);
        age_fixture(&self.build, old);
        age_fixture(&self.cache.join(".owners/cargo/ab0123456789abcd.json"), old);
    }

    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap().join("workspace");
        let project = workspace.join("projects/removed");
        let cache = workspace.join("caches/server/data");
        let build = cache.join("builds/cargo/ab/0123456789abcd");
        Self::prepare_cargo_cache(&cache, &project, &build);
        let fixture = Self {
            _root: root,
            workspace,
            cache,
            project,
            build,
        };
        fixture.expire_cache();
        fixture
    }
    fn cli(&self, args: &[&str]) -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_briareus-toolchain"))
            .args(args)
            .env_clear()
            .env("BRIAREUS_SERVER_WORKSPACE", &self.workspace)
            .env("BRIAREUS_SERVER_CACHE_ROOT", &self.cache)
            .current_dir(&self.workspace)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }
}
struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn assert_cli_preview_and_apply(fixture: &Fixture) {
    let preview = fixture.cli(&["cache-prune"]);
    assert_eq!(preview["eligible"], 1, "{preview}");
    assert_eq!(preview["removed"], 0);
    assert!(fixture.build.exists());
    let applied = fixture.cli(&["cache-prune", "--apply"]);
    assert_eq!(applied["removed"], 1, "{applied}");
    assert!(!fixture.build.exists());
}

fn local_fixture_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn cache_server_command(
    fixture: &Fixture,
    postgres: &owner_pg::TestPostgres,
    port: u16,
    log: File,
) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_briareus-server"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("SERVER_MOUNT_PATH", &fixture.workspace)
        .env("TERMINAL_HOME", fixture._root.path().join("home"))
        .env("TERMINAL_CACHE_ROOT", &fixture.cache)
        .env("BRIAREUS_SERVICE_TOKEN", "synthetic-only")
        .env("CONTROL_PANEL_URL", "http://127.0.0.1:1")
        .env("DEPLOYMENT_ENVIRONMENT", "fixture")
        .env("BIND_HOST", "127.0.0.1")
        .env("PORT", port.to_string())
        .env("TERMINAL_AUTO_CLEANUP_ENABLED", "false")
        .env("TERMINAL_BUILD_CACHE_AUTO_CLEANUP_ENABLED", "true")
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log));
    postgres.set_env(&mut command);
    command
}

fn assert_automatic_cleanup(fixture: &Fixture, server: &mut Server, log: &Path) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while fixture.build.exists() && Instant::now() < deadline {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "{}",
            fs::read_to_string(log).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !fixture.build.exists(),
        "{}",
        fs::read_to_string(log).unwrap_or_default()
    );
    assert!(!fixture.project.exists());
}

fn assert_cleanup_report(fixture: &Fixture, log: &Path) {
    let logs = fs::read_to_string(log).unwrap_or_default();
    assert!(
        logs.contains("Server build-cache cleanup: removed=1 "),
        "{logs}"
    );
    assert!(
        fs::read_dir(fixture.build.parent().unwrap())
            .unwrap()
            .next()
            .is_none()
    );
}

fn wait_for_cache_server_exit(server: &mut Server, log: &Path) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            assert!(
                status.success(),
                "{}",
                fs::read_to_string(log).unwrap_or_default()
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "Server cleanup did not shut down"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn assert_orderly_cache_shutdown(fixture: &Fixture, server: &mut Server, log: &Path) {
    // SAFETY: this PID is our own live disposable Server child.
    assert_eq!(
        unsafe { libc::kill(server.0.id() as i32, libc::SIGTERM) },
        0
    );
    wait_for_cache_server_exit(server, log);
    assert_cleanup_report(fixture, log);
}

#[tokio::test]
#[ignore = "requires isolated Linux Server process namespace"]
async fn real_cli_preview_apply_and_server_startup_cleanup() {
    let fixture = Fixture::new();
    assert_cli_preview_and_apply(&fixture);
    let fixture = Fixture::new();
    let postgres = owner_pg::TestPostgres::start().await;
    let port = local_fixture_port();
    let log_path = fixture._root.path().join("server.log");
    let log = File::create(&log_path).unwrap();
    let mut command = cache_server_command(&fixture, &postgres, port, log);
    let mut server = Server(command.spawn().unwrap());
    assert_automatic_cleanup(&fixture, &mut server, &log_path);
    assert_orderly_cache_shutdown(&fixture, &mut server, &log_path);
}
