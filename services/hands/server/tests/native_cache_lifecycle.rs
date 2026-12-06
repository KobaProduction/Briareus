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

struct Fixture {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    cache: PathBuf,
    project: PathBuf,
    build: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap().join("workspace");
        let project = workspace.join("projects/removed");
        let cache = workspace.join("caches/server/data");
        let build = cache.join("builds/cargo/ab/0123456789abcd");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(build.join("debug")).unwrap();
        fs::create_dir_all(cache.join(".leases")).unwrap();
        fs::write(
            cache
                .join(".leases")
                .join(format!("{}.lock", lease_key(&project))),
            b"",
        )
        .unwrap();
        fs::write(
            build.join("CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        fs::write(build.join("debug/.cargo-lock"), b"").unwrap();
        fs::write(build.join("debug/fixture.o"), b"disposable").unwrap();
        record(&cache, &project, &build, true).unwrap();
        fs::remove_dir(&project).unwrap();
        // Age only the isolated fixture, never the system clock or live cache.
        let old = SystemTime::now() - Duration::from_secs(25 * 3600);
        fn age(path: &Path, time: SystemTime) {
            if path.is_dir() {
                for child in fs::read_dir(path).unwrap() {
                    age(&child.unwrap().path(), time);
                }
            }
            File::open(path).unwrap().set_modified(time).unwrap();
        }
        age(&build, old);
        age(&cache.join(".owners/cargo/ab0123456789abcd.json"), old);
        Self {
            _root: root,
            workspace,
            cache,
            project,
            build,
        }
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

#[test]
#[ignore = "requires isolated Linux Server process namespace"]
fn real_cli_preview_apply_and_server_startup_cleanup() {
    let f = Fixture::new();
    let preview = f.cli(&["cache-prune"]);
    assert_eq!(preview["eligible"], 1, "{preview}");
    assert_eq!(preview["removed"], 0);
    assert!(f.build.exists());
    let applied = f.cli(&["cache-prune", "--apply"]);
    assert_eq!(applied["removed"], 1, "{applied}");
    assert!(!f.build.exists());

    let f = Fixture::new();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let log_path = f._root.path().join("server.log");
    let log = File::create(&log_path).unwrap();
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_briareus-server"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("SERVER_MOUNT_PATH", &f.workspace)
            .env("TERMINAL_HOME", f._root.path().join("home"))
            .env("TERMINAL_CACHE_ROOT", &f.cache)
            .env("BRIAREUS_SERVICE_TOKEN", "synthetic-only")
            .env("CONTROL_PANEL_URL", "http://127.0.0.1:1")
            .env("DEPLOYMENT_ENVIRONMENT", "fixture")
            .env("BIND_HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("TERMINAL_AUTO_CLEANUP_ENABLED", "false")
            .env("TERMINAL_BUILD_CACHE_AUTO_CLEANUP_ENABLED", "true")
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while f.build.exists() && Instant::now() < deadline {
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "{}",
            fs::read_to_string(&log_path).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !f.build.exists(),
        "{}",
        fs::read_to_string(&log_path).unwrap_or_default()
    );
    assert!(!f.project.exists());
    // Request orderly shutdown, then verify the retention loop joins.
    // SAFETY: the PID is the live fixture child we own.
    unsafe {
        libc::kill(server.0.id() as i32, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = server.0.try_wait().unwrap() {
            assert!(
                status.success(),
                "{}",
                fs::read_to_string(&log_path).unwrap_or_default()
            );
            let logs = fs::read_to_string(&log_path).unwrap_or_default();
            assert!(
                logs.contains("Server build-cache cleanup: removed=1 "),
                "{logs}"
            );
            assert!(
                fs::read_dir(f.build.parent().unwrap())
                    .unwrap()
                    .next()
                    .is_none()
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "Server cleanup did not shut down"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}
