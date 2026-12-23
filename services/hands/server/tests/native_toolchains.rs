use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

struct Fixture {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    cache: PathBuf,
    project: PathBuf,
    decorators: PathBuf,
    originals: PathBuf,
}

impl Fixture {
    fn decorator_binary() -> PathBuf {
        option_env!("CARGO_BIN_EXE_briareus-toolchain")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("CARGO_BIN_EXE_briareus-toolchain").map(PathBuf::from))
            .unwrap_or_else(|| {
                std::env::current_exe()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("briareus-toolchain")
            })
    }

    fn install_decorators(&self) {
        let executable = Self::decorator_binary();
        assert!(
            executable.is_file(),
            "Cargo must build the native decorator fixture"
        );
        symlink(&executable, self.decorators.join("briareus-toolchain")).unwrap();
        for tool in [
            "bun", "bunx", "uv", "uvx", "cargo", "npm", "npx", "go", "cmake", "gradle", "mvn",
            "ccache",
        ] {
            symlink(&executable, self.decorators.join(tool)).unwrap();
            self.script(tool, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n");
        }
    }

    fn configure_cache_environment(&self, command: &mut Command) {
        command
            .env("BRIAREUS_SERVER_WORKSPACE", &self.workspace)
            .env("BRIAREUS_SERVER_CACHE_ROOT", &self.cache)
            .env("BUN_INSTALL_CACHE_DIR", self.cache.join("bun"))
            .env("UV_CACHE_DIR", self.cache.join("uv"))
            .env("npm_config_cache", self.cache.join("npm"))
            .env("GOCACHE", self.cache.join("go-build"))
            .env("GOMODCACHE", self.cache.join("go-mod"))
            .env("CCACHE_DIR", self.cache.join("ccache"))
            .env("GRADLE_USER_HOME", self._root.path().join(".gradle"));
    }

    fn prepare_layout(root: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf, PathBuf) {
        let workspace = root.join("workspace");
        let project = workspace.join("projects/example");
        let cache = workspace.join("caches/server/data");
        let decorators = root.join("decorators");
        let originals = root.join("originals");
        for path in [&project, &cache, &decorators, &originals] {
            fs::create_dir_all(path).unwrap();
        }
        (workspace, project, cache, decorators, originals)
    }

    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let (workspace, project, cache, decorators, originals) = Self::prepare_layout(root.path());
        let fixture = Self {
            _root: root,
            workspace,
            cache,
            project,
            decorators,
            originals,
        };
        fixture.install_decorators();
        fixture
    }

    fn script(&self, tool: &str, body: &str) {
        let path = self.originals.join(tool);
        fs::write(&path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, tool: &str, args: &[&str]) -> Command {
        let mut command = Command::new(self.decorators.join(tool));
        command
            .args(args)
            .current_dir(&self.project)
            .env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}:/usr/bin:/bin",
                    self.decorators.display(),
                    self.originals.display()
                ),
            )
            .env("HOME", self._root.path());
        self.configure_cache_environment(&mut command);
        command
    }

    fn fake_cargo(&self) {
        self.script("cargo", r#"#!/bin/sh
for a in "$@"; do
    if [ "$a" = metadata ]; then
        build="$PWD/target"
        if [ -n "${CARGO_BUILD_BUILD_DIR:-}" ]; then
            cache="${BRIAREUS_SERVER_CACHE_ROOT:-$(dirname "$(dirname "$PWD")")/caches/server/data}"
        build="$cache/builds/cargo/ab/0123456789abcd"
        fi
        target="${CARGO_TARGET_DIR:-$PWD/target}"
        printf '{"workspace_root":"%s","target_directory":"%s","build_directory":"%s"}\n' "$PWD" "$target" "$build"
        exit 0
    fi
done
printf '%s\n' "${CARGO_BUILD_BUILD_DIR:-native}" "${CARGO_TARGET_DIR:-native}"
printf '%s\n' "$@"
"#);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}
fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

#[test]
fn standard_command_passthrough_preserves_output_arguments_and_exit() {
    let f = Fixture::new();
    f.script("bun", "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 23\n");
    let result = f
        .command("bun", &["--version", "with spaces", "", "--", "$literal"])
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(23));
    assert_eq!(stdout(&result), "--version\nwith spaces\n\n--\n$literal\n");
    assert_eq!(stderr(&result), "");
}

fn await_tool_readiness(child: &mut std::process::Child) {
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut ready = false;
    for _ in 0..6 {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "ready\n" {
            ready = true;
            break;
        }
    }
    assert!(ready, "managed tool fixture never became ready");
}

fn start_active_operation(fixture: &Fixture, tool: &str, args: &[&str]) -> std::process::Child {
    let mut child = fixture
        .command(tool, args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    await_tool_readiness(&mut child);
    child
}

fn stop_active_operation(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn assert_managed_package(fixture: &Fixture, tool: &str, args: &[&str]) {
    let result = fixture.command(tool, args).output().unwrap();
    assert!(result.status.success());
    assert_eq!(stdout(&result), args.join("\n") + "\n");
    assert!(
        stderr(&result).contains("[Server Hand]"),
        "{tool}: {:?}",
        result
    );
}

fn assert_package_override(fixture: &Fixture, tool: &str, args: &[&str], var: &str) {
    let mut command = fixture.command(tool, args);
    command.env(var, fixture._root.path().join("custom"));
    if tool == "go" {
        command.env("GOMODCACHE", fixture._root.path().join("other-modules"));
    }
    let result = command.output().unwrap();
    assert!(result.status.success());
    assert_eq!(stderr(&result), "", "{tool}");
}

#[test]
fn package_install_uses_shared_store_and_preserves_explicit_overrides() {
    let fixture = Fixture::new();
    for (tool, args, var) in [
        (
            "bun",
            vec!["install", "--frozen-lockfile"],
            "BUN_INSTALL_CACHE_DIR",
        ),
        ("uv", vec!["sync", "--locked"], "UV_CACHE_DIR"),
        ("npm", vec!["ci"], "npm_config_cache"),
        ("go", vec!["build", "./..."], "GOCACHE"),
    ] {
        assert_managed_package(&fixture, tool, &args);
        assert_package_override(&fixture, tool, &args, var);
    }
}

fn assert_managed_cargo_build(fixture: &Fixture) {
    let result = fixture
        .command("cargo", &["build", "--release"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", stderr(&result));
    let expected = fixture.cache.join("builds/cargo/{workspace-path-hash}");
    let target = fixture.cache.join("builds/cargo/ab/0123456789abcd");
    assert_eq!(
        stdout(&result),
        format!(
            "{}\n{}\nbuild\n--release\n",
            expected.display(),
            target.display()
        )
    );
    assert!(stderr(&result).contains("managed SSD output"));
}

fn assert_explicit_cargo_targets(fixture: &Fixture) {
    for args in [
        vec!["build", "--target-dir", "/custom"],
        vec!["build", "--config", "build.target-dir='custom'"],
        vec!["build", "--help"],
    ] {
        let result = fixture.command("cargo", &args).output().unwrap();
        assert!(stdout(&result).starts_with("native\n"));
        assert_eq!(stderr(&result), "");
    }
    let result = fixture
        .command("cargo", &["build"])
        .env("CARGO_TARGET_DIR", "/custom")
        .output()
        .unwrap();
    assert!(stdout(&result).starts_with("native\n"));
}

#[test]
fn cargo_build_uses_managed_ssd_build_and_target_directories() {
    let fixture = Fixture::new();
    fixture.fake_cargo();
    assert_managed_cargo_build(&fixture);
    assert_explicit_cargo_targets(&fixture);
}

#[test]
fn managed_cargo_routes_when_terminal_environment_is_scrubbed() {
    let fixture = Fixture::new();
    fixture.fake_cargo();
    let result = fixture
        .command("cargo", &["build"])
        .env_remove("BRIAREUS_SERVER_WORKSPACE")
        .env_remove("BRIAREUS_SERVER_CACHE_ROOT")
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", stderr(&result));
    assert!(
        stdout(&result).starts_with(
            &fixture
                .cache
                .join("builds/cargo/{workspace-path-hash}")
                .to_string_lossy()
                .to_string()
        )
    );
}

#[test]
fn managed_cargo_fails_closed_when_separate_build_ssd_is_required() {
    let fixture = Fixture::new();
    fixture.fake_cargo();
    let result = fixture
        .command("cargo", &["build"])
        .env("BRIAREUS_SERVER_REQUIRE_SEPARATE_CACHE_FS", "1")
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(stderr(&result).contains("managed build SSD unavailable"));
}

#[test]
fn metadata_stdout_is_native_json() {
    let f = Fixture::new();
    f.fake_cargo();
    let result = f
        .command("cargo", &["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .unwrap();
    assert!(result.status.success());
    let json: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(
        json["target_directory"],
        f.cache
            .join("builds/cargo/ab/0123456789abcd")
            .to_string_lossy()
            .as_ref()
    );
}

#[test]
fn managed_cleanup_refuses_active_package_store() {
    let fixture = Fixture::new();
    fixture.script(
        "bun",
        "#!/bin/sh\nif [ \"$1\" = install ]; then printf 'ready\\n'; exec sleep 30; fi\n",
    );
    let mut active = start_active_operation(&fixture, "bun", &["install"]);
    let blocked = fixture
        .command("bun", &["pm", "cache", "rm"])
        .output()
        .unwrap();
    stop_active_operation(&mut active);
    assert!(!blocked.status.success());
    assert!(stderr(&blocked).contains("active"));
}

#[test]
fn outside_workspace_and_native_config_are_not_redirected() {
    let f = Fixture::new();
    f.fake_cargo();
    let other = f._root.path().join("outside");
    fs::create_dir_all(&other).unwrap();
    let result = f
        .command("cargo", &["build"])
        .current_dir(other)
        .output()
        .unwrap();
    assert!(stdout(&result).starts_with("native\n"));
    fs::create_dir_all(f.project.join(".cargo")).unwrap();
    fs::write(
        f.project.join(".cargo/config.toml"),
        "[build]\ntarget-dir='target'\n",
    )
    .unwrap();
    let result = f.command("cargo", &["build"]).output().unwrap();
    assert!(stdout(&result).starts_with("native\n"));
}

fn assert_explicit_cache_cleanup_blocked(fixture: &Fixture) {
    let cache = fixture.cache.join("uv");
    let blocked = fixture
        .command(
            "uv",
            &["--cache-dir", cache.to_str().unwrap(), "cache", "clean"],
        )
        .current_dir(&fixture.workspace)
        .output()
        .unwrap();
    assert!(!blocked.status.success());
    assert!(stderr(&blocked).contains("active"));
}

#[test]
fn explicit_managed_cache_path_cannot_bypass_active_lease() {
    let fixture = Fixture::new();
    fixture.script(
        "uv",
        "#!/bin/sh\nif [ \"$1\" = sync ]; then printf 'ready\\n'; exec sleep 30; fi\n",
    );
    let mut active = start_active_operation(&fixture, "uv", &["sync"]);
    assert_explicit_cache_cleanup_blocked(&fixture);
    stop_active_operation(&mut active);
    let released = fixture.command("uv", &["cache", "clean"]).output().unwrap();
    assert!(released.status.success());
}

#[test]
fn nested_cargo_explicit_paths_do_not_inherit_the_managed_default() {
    let f = Fixture::new();
    f.fake_cargo();
    let managed = f.cache.join("builds/cargo/{workspace-path-hash}");
    let result = f
        .command("cargo", &["build", "--target-dir", "/custom"])
        .env("CARGO_BUILD_BUILD_DIR", &managed)
        .env("BRIAREUS_SERVER_CARGO_DEFAULT", &managed)
        .env("CARGO_TARGET_DIR", "/ssd/stale-managed")
        .env("BRIAREUS_SERVER_CARGO_TARGET_DEFAULT", "/ssd/stale-managed")
        .output()
        .unwrap();
    assert!(result.status.success());
    assert!(stdout(&result).starts_with("native\nnative\n"));
}

#[test]
fn native_non_build_operations_do_not_emit_decorator_noise() {
    let f = Fixture::new();
    for (tool, args) in [
        ("cmake", vec!["-S", ".", "-B", "explicit build"]),
        ("bun", vec!["run", "build", "--", "--help"]),
        ("go", vec!["version"]),
        ("uv", vec!["--version"]),
    ] {
        let result = f.command(tool, &args).output().unwrap();
        assert!(result.status.success());
        assert_eq!(stdout(&result), args.join("\n") + "\n");
        assert_eq!(stderr(&result), "");
    }
}

fn private_cache_fixture(fixture: &Fixture) {
    fs::write(fixture.cache.join("private-package"), b"private").unwrap();
    fs::create_dir_all(fixture.workspace.join(".state/server")).unwrap();
    fs::write(fixture.workspace.join(".state/server/private"), b"state").unwrap();
    fs::create_dir_all(fixture.workspace.join("caches/public")).unwrap();
    fs::write(fixture.workspace.join("caches/public/data"), b"public").unwrap();
    symlink(&fixture.cache, fixture.project.join("cache-alias")).unwrap();
}

fn assert_private_cache_rejected(workspace: &briareus_server::workspace::Workspace) {
    for path in [
        "caches/server/data/private-package",
        "/caches/server/data/private-package",
        "projects/example/cache-alias/private-package",
        ".state/server/private",
    ] {
        assert!(workspace.read(path, 0, 64).is_err(), "{path}");
        assert!(workspace.info(path).is_err(), "{path}");
    }
}

fn assert_public_cache_visible(workspace: &briareus_server::workspace::Workspace) {
    let list = workspace.list("caches", 0, 100).unwrap();
    assert_eq!(list["total"], 1);
    assert_eq!(list["entries"][0]["name"], "public");
    assert!(workspace.read("caches/public/data", 0, 64).is_ok());
}

#[test]
fn files_api_does_not_expose_private_cache_through_direct_or_canonical_paths() {
    use briareus_server::workspace::{TransferOptions, Workspace};
    let fixture = Fixture::new();
    private_cache_fixture(&fixture);
    let workspace = Workspace::new(&fixture.workspace).unwrap();
    assert_private_cache_rejected(&workspace);
    assert_public_cache_visible(&workspace);
    assert!(
        workspace
            .transfer(
                "caches",
                "projects/example/copied",
                TransferOptions::copy(false)
            )
            .is_err()
    );
    assert!(workspace.delete("caches", true).is_err());
    assert!(fixture.cache.join("private-package").is_file());
}

fn create_shared_jvm_stores(fixture: &Fixture) {
    fs::create_dir_all(fixture.cache.join("gradle/caches")).unwrap();
    fs::create_dir_all(fixture.cache.join("maven/repository")).unwrap();
    fs::create_dir_all(fixture._root.path().join(".gradle")).unwrap();
    fs::create_dir_all(fixture._root.path().join(".m2")).unwrap();
    symlink(
        fixture.cache.join("gradle/caches"),
        fixture._root.path().join(".gradle/caches"),
    )
    .unwrap();
    symlink(
        fixture.cache.join("maven/repository"),
        fixture._root.path().join(".m2/repository"),
    )
    .unwrap();
}

fn assert_native_jvm_store(fixture: &Fixture) {
    for tool in ["gradle", "mvn"] {
        let result = fixture
            .command(tool, &["build", "--no-build-cache"])
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(stdout(&result), "build\n--no-build-cache\n");
        assert!(
            stderr(&result).contains("shared native JVM store"),
            "{tool}"
        );
        let result = fixture.command(tool, &["--version"]).output().unwrap();
        assert_eq!(stderr(&result), "");
    }
}

fn assert_explicit_jvm_options(fixture: &Fixture) {
    let result = fixture
        .command(
            "gradle",
            &["--gradle-user-home", "/custom", "assembleDebug"],
        )
        .output()
        .unwrap();
    assert_eq!(stderr(&result), "");
    let result = fixture
        .command("mvn", &["-Dmaven.repo.local=/custom", "package"])
        .output()
        .unwrap();
    assert_eq!(stderr(&result), "");
}

fn assert_package_aliases(fixture: &Fixture) {
    for tool in ["bunx", "uvx", "npx"] {
        let result = fixture
            .command(tool, &["example", "--", "with spaces"])
            .output()
            .unwrap();
        assert!(result.status.success());
        assert_eq!(stdout(&result), "example\n--\nwith spaces\n");
        assert!(
            stderr(&result).contains("managed package/cache store"),
            "{tool}"
        );
    }
}

#[test]
fn jvm_native_home_and_aliases_preserve_arguments() {
    let fixture = Fixture::new();
    create_shared_jvm_stores(&fixture);
    assert_native_jvm_store(&fixture);
    assert_explicit_jvm_options(&fixture);
    assert_package_aliases(&fixture);
    let result = fixture
        .command("ccache", &["gcc", "-c", "example.c"])
        .output()
        .unwrap();
    assert!(result.status.success());
    assert_eq!(stderr(&result), "");
}

#[test]
fn parallel_ccache_compile_is_not_mistaken_for_cache_cleanup() {
    let fixture = Fixture::new();
    fixture.script("ccache",
        "#!/bin/sh\nif [ \"$1\" = gcc ]; then printf 'ready\\n'; if [ \"$3\" = hold.c ]; then exec sleep 30; fi; fi\n");
    let mut active = start_active_operation(&fixture, "ccache", &["gcc", "-c", "hold.c"]);
    let parallel = fixture
        .command("ccache", &["gcc", "-c", "other.c"])
        .output()
        .unwrap();
    let blocked = fixture.command("ccache", &["-c"]).output().unwrap();
    stop_active_operation(&mut active);
    assert!(parallel.status.success(), "{}", stderr(&parallel));
    assert_eq!(stderr(&parallel), "");
    assert!(!blocked.status.success());
    assert!(stderr(&blocked).contains("active"));
}

fn create_cargo_owner(fixture: &Fixture) -> (PathBuf, PathBuf, Value) {
    fixture.fake_cargo();
    let owner = fixture.cache.join(".owners/cargo/ab0123456789abcd.json");
    let build = fixture.cache.join("builds/cargo/ab/0123456789abcd");
    let metadata = fixture
        .command("cargo", &["metadata", "--no-deps"])
        .output()
        .unwrap();
    assert!(metadata.status.success());
    assert!(!owner.exists());
    let result = fixture.command("cargo", &["build"]).output().unwrap();
    assert!(result.status.success(), "{}", stderr(&result));
    let record: Value = serde_json::from_slice(&fs::read(&owner).unwrap()).unwrap();
    assert_eq!(
        record["workspace_root"],
        fixture.project.to_string_lossy().as_ref()
    );
    assert_eq!(record["build_directory"], build.to_string_lossy().as_ref());
    (owner, build, record)
}

fn assert_owner_collision(fixture: &Fixture, owner: &PathBuf, build: &PathBuf, record: &Value) {
    fs::create_dir_all(build).unwrap();
    fs::write(build.join("fixture.o"), b"cache").unwrap();
    let other = fixture.workspace.join("projects/other");
    fs::create_dir_all(&other).unwrap();
    let collision = fixture
        .command("cargo", &["build"])
        .current_dir(&other)
        .output()
        .unwrap();
    assert!(!collision.status.success());
    assert!(stderr(&collision).contains("different owner"));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(owner).unwrap()).unwrap(),
        *record
    );
}

fn owner_inventory(fixture: &Fixture) -> Value {
    let output = fixture
        .command("briareus-toolchain", &["cache-status"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_owner_status(fixture: &Fixture, build: &Path) {
    let status = owner_inventory(fixture);
    assert_eq!(status["entries"][0]["owner_state"], "present");
    assert_eq!(status["entries"][0]["active_lease"], false);
    assert!(status["entries"][0]["allocated_bytes"].as_u64().unwrap() > 0);
    fs::remove_dir_all(&fixture.project).unwrap();
    let status = fixture
        .command("briareus-toolchain", &["cache-status"])
        .current_dir(&fixture.workspace)
        .output()
        .unwrap();
    let json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(json["entries"][0]["owner_state"], "missing");
    assert!(
        build.join("fixture.o").is_file(),
        "inventory must not delete"
    );
}

#[test]
fn cargo_owner_records_native_build_directory_and_refuses_collision() {
    let fixture = Fixture::new();
    let (owner, build, record) = create_cargo_owner(&fixture);
    assert_owner_collision(&fixture, &owner, &build, &record);
    assert_owner_status(&fixture, &build);
}

fn prepare_active_inventory(fixture: &Fixture) -> (PathBuf, std::process::Child) {
    fixture.fake_cargo();
    let native = fs::read_to_string(fixture.originals.join("cargo")).unwrap();
    fixture.script(
        "cargo",
        &(native + "\nif [ \"$1\" = build ]; then printf 'ready\\n'; exec sleep 30; fi\n"),
    );
    let build = fixture.cache.join("builds/cargo/ab/0123456789abcd");
    let legacy = fixture.cache.join("builds/cargo/ff/1234567890abcd");
    fs::create_dir_all(&build).unwrap();
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("old.o"), b"legacy").unwrap();
    let active = start_active_operation(fixture, "cargo", &["build"]);
    (legacy, active)
}

fn assert_active_inventory(fixture: &Fixture, legacy: &Path, active: &mut std::process::Child) {
    let output = fixture
        .command("briareus-toolchain", &["cache-status"])
        .output()
        .unwrap();
    stop_active_operation(active);
    assert!(output.status.success(), "{}", stderr(&output));
    let json: Value = serde_json::from_slice(&output.stdout).unwrap();
    let entries = json["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["owner_state"], "present");
    assert_eq!(entries[0]["active_lease"], true);
    assert_eq!(entries[1]["owner_state"], "unregistered");
    assert!(entries[1]["active_lease"].is_null());
    assert!(legacy.join("old.o").is_file());
}

fn assert_invalid_owner_inventory(fixture: &Fixture) {
    let owner = fixture.cache.join(".owners/cargo/ab0123456789abcd.json");
    fs::write(owner, b"not-json").unwrap();
    let status = fixture
        .command("briareus-toolchain", &["cache-status"])
        .output()
        .unwrap();
    let json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(json["entries"][0]["owner_state"], "invalid");
}

#[test]
fn cache_inventory_preserves_legacy_roots_and_reports_active_leases() {
    let fixture = Fixture::new();
    let (legacy, mut active) = prepare_active_inventory(&fixture);
    assert_active_inventory(&fixture, &legacy, &mut active);
    assert_invalid_owner_inventory(&fixture);
}

fn assert_symlinked_build_falls_back(fixture: &Fixture, outside: &Path) {
    fs::create_dir_all(fixture.cache.join("builds/cargo")).unwrap();
    symlink(outside, fixture.cache.join("builds/cargo/ab")).unwrap();
    let result = fixture.command("cargo", &["build"]).output().unwrap();
    assert!(result.status.success());
    assert!(stdout(&result).starts_with("native\n"));
    assert!(!fixture.cache.join(".owners").exists());
}

fn assert_symlinked_owner_rejected(fixture: &Fixture, outside: &Path) {
    fs::remove_file(fixture.cache.join("builds/cargo/ab")).unwrap();
    fs::create_dir_all(fixture.cache.join("builds/cargo/ab/0123456789abcd")).unwrap();
    symlink(outside, fixture.cache.join(".owners")).unwrap();
    let result = fixture.command("cargo", &["build"]).output().unwrap();
    assert!(!result.status.success());
    assert!(stderr(&result).contains("invalid cache directory"));
    let status = fixture
        .command("briareus-toolchain", &["cache-status"])
        .output()
        .unwrap();
    assert!(!status.status.success());
}

#[test]
fn managed_cache_does_not_follow_symlinked_build_roots_or_owner_records() {
    let fixture = Fixture::new();
    fixture.fake_cargo();
    let outside = fixture._root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    assert_symlinked_build_falls_back(&fixture, &outside);
    assert_symlinked_owner_rejected(&fixture, &outside);
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}
