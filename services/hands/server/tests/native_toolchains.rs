use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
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
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let project = workspace.join("projects/example");
        let cache = workspace.join("caches/server/data");
        let decorators = root.path().join("decorators");
        let originals = root.path().join("originals");
        for path in [&project, &cache, &decorators, &originals] {
            fs::create_dir_all(path).unwrap();
        }
        let fixture = Self {
            _root: root,
            workspace,
            cache,
            project,
            decorators,
            originals,
        };
        let executable = option_env!("CARGO_BIN_EXE_briareus-toolchain")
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
            });
        assert!(
            executable.is_file(),
            "Cargo must build the native decorator fixture"
        );
        symlink(&executable, fixture.decorators.join("briareus-toolchain")).unwrap();
        for tool in [
            "bun", "bunx", "uv", "uvx", "cargo", "npm", "npx", "go", "cmake", "gradle", "mvn",
            "ccache",
        ] {
            symlink(&executable, fixture.decorators.join(tool)).unwrap();
            fixture.script(tool, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n");
        }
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
            .env("HOME", self._root.path())
            .env("BRIAREUS_SERVER_WORKSPACE", &self.workspace)
            .env("BRIAREUS_SERVER_CACHE_ROOT", &self.cache)
            .env("BUN_INSTALL_CACHE_DIR", self.cache.join("bun"))
            .env("UV_CACHE_DIR", self.cache.join("uv"))
            .env("npm_config_cache", self.cache.join("npm"))
            .env("GOCACHE", self.cache.join("go-build"))
            .env("GOMODCACHE", self.cache.join("go-mod"))
            .env("CCACHE_DIR", self.cache.join("ccache"))
            .env("GRADLE_USER_HOME", self._root.path().join(".gradle"));
        command
    }

    fn fake_cargo(&self) {
        self.script("cargo", r#"#!/bin/sh
for a in "$@"; do
    if [ "$a" = metadata ]; then
        build="$PWD/target"
        if [ -n "${CARGO_BUILD_BUILD_DIR:-}" ]; then
            build="$BRIAREUS_SERVER_CACHE_ROOT/builds/cargo/ab/0123456789abcd"
        fi
        printf '{"workspace_root":"%s","target_directory":"%s/target","build_directory":"%s"}\n' "$PWD" "$PWD" "$build"
        exit 0
    fi
done
printf '%s\n' "${CARGO_BUILD_BUILD_DIR:-native}"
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

#[test]
fn package_install_uses_shared_store_and_preserves_explicit_overrides() {
    let f = Fixture::new();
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
        let result = f.command(tool, &args).output().unwrap();
        assert!(result.status.success());
        assert_eq!(stdout(&result), args.join("\n") + "\n");
        assert!(
            stderr(&result).contains("[Server Hand]"),
            "{tool}: {:?}",
            result
        );
        let mut explicit = f.command(tool, &args);
        explicit.env(var, f._root.path().join("custom"));
        if tool == "go" {
            explicit.env("GOMODCACHE", f._root.path().join("other-modules"));
        }
        let explicit = explicit.output().unwrap();
        assert!(explicit.status.success());
        assert_eq!(stderr(&explicit), "", "{tool}");
    }
}

#[test]
fn cargo_build_uses_native_separate_build_dir_without_redirecting_target() {
    let f = Fixture::new();
    f.fake_cargo();
    let result = f
        .command("cargo", &["build", "--release"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", stderr(&result));
    let expected = f.cache.join("builds/cargo/{workspace-path-hash}");
    assert_eq!(
        stdout(&result),
        format!("{}\nbuild\n--release\n", expected.display())
    );
    assert!(stderr(&result).contains("managed build"));
    for args in [
        vec!["build", "--target-dir", "/custom"],
        vec!["build", "--build-dir", "/custom"],
        vec!["build", "--config", "build.target-dir='custom'"],
    ] {
        let first = f.command("cargo", &args).output().unwrap();
        assert_eq!(first.status.code(), Some(1));
        assert!(stdout(&first).is_empty());
        assert!(stderr(&first).contains("WARNING: Cargo build override"));
        assert!(stderr(&first).contains("--server-cache-confirm"));
        assert!(stderr(&first).contains("has NOT started"));

        let mut confirmed_args = vec!["--server-cache-confirm"];
        confirmed_args.extend(args.iter().copied());
        let approved = f.command("cargo", &confirmed_args).output().unwrap();
        assert!(approved.status.success(), "{}", stderr(&approved));
        assert!(stdout(&approved).starts_with("native\n"));
        assert!(stderr(&approved).contains("explicitly confirmed"));
        assert!(!stdout(&approved).contains("--server-cache-confirm"));
    }
    let help = f.command("cargo", &["build", "--help"]).output().unwrap();
    assert!(help.status.success());
    assert!(stdout(&help).starts_with("native\n"));
    assert_eq!(stderr(&help), "");
    for key in [
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        "CARGO_BUILD_BUILD_DIR",
    ] {
        let result = f
            .command("cargo", &["build"])
            .env(key, "/custom")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{key}");
        assert!(stdout(&result).is_empty(), "{key}");
        assert!(stderr(&result).contains(key), "{key}");
        let acknowledged = f
            .command("cargo", &["build", "--server-cache-confirm"])
            .env(key, "/custom")
            .output()
            .unwrap();
        assert!(
            acknowledged.status.success(),
            "{key}: {}",
            stderr(&acknowledged)
        );
        let build_dir = if key == "CARGO_BUILD_BUILD_DIR" {
            "/custom"
        } else {
            "native"
        };
        assert!(
            stdout(&acknowledged).starts_with(&format!("{build_dir}\nbuild\n")),
            "{key}: {}",
            stdout(&acknowledged)
        );
        assert!(!stdout(&acknowledged).contains("--server-cache-confirm"));
        assert!(stderr(&acknowledged).contains("explicitly confirmed"));
    }
}

#[test]
fn unavailable_ssd_cache_requires_explicit_one_command_confirmation() {
    let f = Fixture::new();
    f.fake_cargo();
    fs::remove_dir_all(&f.cache).unwrap();
    let result = f.command("cargo", &["build"]).output().unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(stdout(&result).is_empty());
    assert!(stderr(&result).contains("managed Server SSD cache is unavailable"));
    assert!(stderr(&result).contains("has NOT started"));
    let approved = f
        .command("cargo", &["--server-cache-confirm", "build"])
        .output()
        .unwrap();
    assert!(approved.status.success(), "{}", stderr(&approved));
    assert_eq!(stdout(&approved), "native\nbuild\n");
    assert!(stderr(&approved).contains("acknowledged"));
    let metadata = f
        .command("cargo", &["metadata", "--no-deps"])
        .output()
        .unwrap();
    assert!(metadata.status.success());
}

#[test]
fn confirmation_is_not_persistent_and_program_arguments_are_preserved() {
    let f = Fixture::new();
    f.fake_cargo();

    let pass_through = f
        .command("cargo", &["run", "--", "--server-cache-confirm"])
        .output()
        .unwrap();
    assert!(pass_through.status.success(), "{}", stderr(&pass_through));
    assert!(stdout(&pass_through).contains("run\n--\n--server-cache-confirm\n"));
    assert!(stderr(&pass_through).contains("managed build"));

    let duplicate = f
        .command(
            "cargo",
            &["--server-cache-confirm", "build", "--server-cache-confirm"],
        )
        .output()
        .unwrap();
    assert_eq!(duplicate.status.code(), Some(1));
    assert!(stderr(&duplicate).contains("duplicate --server-cache-confirm"));

    let first = f
        .command("cargo", &["build", "--target-dir", "/custom"])
        .output()
        .unwrap();
    assert_eq!(first.status.code(), Some(1));
    let second = f
        .command(
            "cargo",
            &["--server-cache-confirm", "build", "--target-dir", "/custom"],
        )
        .output()
        .unwrap();
    assert!(second.status.success());
    let third = f
        .command("cargo", &["build", "--target-dir", "/custom"])
        .output()
        .unwrap();
    assert_eq!(
        third.status.code(),
        Some(1),
        "confirmation leaked to next build"
    );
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
        f.project.join("target").to_string_lossy().as_ref()
    );
}

#[test]
fn managed_cleanup_refuses_active_package_store() {
    let f = Fixture::new();
    f.script(
        "bun",
        "#!/bin/sh\nif [ \"$1\" = install ]; then printf 'ready\\n'; exec sleep 30; fi\n",
    );
    let mut active = f
        .command("bun", &["install"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    use std::io::{BufRead, BufReader};
    let mut line = String::new();
    BufReader::new(active.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    let blocked = f.command("bun", &["pm", "cache", "rm"]).output().unwrap();
    let _ = active.kill();
    let _ = active.wait();
    assert!(!blocked.status.success());
    assert!(stderr(&blocked).contains("active"));
}

#[test]
fn outside_workspace_remains_native_but_project_config_bypass_is_blocked() {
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
    assert_eq!(result.status.code(), Some(1));
    assert!(stdout(&result).is_empty());
    assert!(stderr(&result).contains("Cargo configuration override"));
    let acknowledged = f
        .command("cargo", &["--server-cache-confirm", "build"])
        .output()
        .unwrap();
    assert!(acknowledged.status.success(), "{}", stderr(&acknowledged));
    assert!(stdout(&acknowledged).starts_with("native\nbuild\n"));
    let metadata = f
        .command("cargo", &["metadata", "--no-deps"])
        .output()
        .unwrap();
    assert!(metadata.status.success());
}

#[test]
fn explicit_managed_cache_path_cannot_bypass_active_lease() {
    let f = Fixture::new();
    f.script(
        "uv",
        "#!/bin/sh\nif [ \"$1\" = sync ]; then printf 'ready\\n'; exec sleep 30; fi\n",
    );
    let mut active = f
        .command("uv", &["sync"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    use std::io::{BufRead, BufReader};
    let mut line = String::new();
    BufReader::new(active.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    let cache = f.cache.join("uv");
    let blocked = f
        .command(
            "uv",
            &["--cache-dir", cache.to_str().unwrap(), "cache", "clean"],
        )
        .current_dir(&f.workspace)
        .output()
        .unwrap();
    let _ = active.kill();
    let _ = active.wait();
    assert!(!blocked.status.success());
    assert!(stderr(&blocked).contains("active"));
    let released = f.command("uv", &["cache", "clean"]).output().unwrap();
    assert!(released.status.success());
}

#[test]
fn nested_cargo_explicit_paths_require_confirmation_without_leaking_defaults() {
    let f = Fixture::new();
    f.fake_cargo();
    let managed = f.cache.join("builds/cargo/{workspace-path-hash}");
    let result = f
        .command("cargo", &["build", "--target-dir", "/custom"])
        .env("CARGO_BUILD_BUILD_DIR", &managed)
        .env("BRIAREUS_SERVER_CARGO_DEFAULT", &managed)
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(stdout(&result).is_empty());
    assert!(stderr(&result).contains("WARNING: Cargo build override"));
    let acknowledged = f
        .command(
            "cargo",
            &["--server-cache-confirm", "build", "--target-dir", "/custom"],
        )
        .env("CARGO_BUILD_BUILD_DIR", &managed)
        .env("BRIAREUS_SERVER_CARGO_DEFAULT", &managed)
        .output()
        .unwrap();
    assert!(acknowledged.status.success(), "{}", stderr(&acknowledged));
    assert!(stdout(&acknowledged).starts_with("native\nbuild\n"));
    assert!(stderr(&acknowledged).contains("explicitly confirmed"));

    let permitted = f
        .command("cargo", &["build"])
        .env("CARGO_BUILD_BUILD_DIR", &managed)
        .env("BRIAREUS_SERVER_CARGO_DEFAULT", &managed)
        .output()
        .unwrap();
    assert!(permitted.status.success(), "{}", stderr(&permitted));
    assert!(stderr(&permitted).contains("managed build"));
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

#[test]
fn files_api_does_not_expose_private_cache_through_direct_or_canonical_paths() {
    use briareus_server::workspace::Workspace;
    let f = Fixture::new();
    fs::write(f.cache.join("private-package"), b"private").unwrap();
    fs::create_dir_all(f.workspace.join(".state/server")).unwrap();
    fs::write(f.workspace.join(".state/server/private"), b"state").unwrap();
    fs::create_dir_all(f.workspace.join("caches/public")).unwrap();
    fs::write(f.workspace.join("caches/public/data"), b"public").unwrap();
    symlink(&f.cache, f.project.join("cache-alias")).unwrap();
    let w = Workspace::new(&f.workspace).unwrap();
    for path in [
        "caches/server/data/private-package",
        "/caches/server/data/private-package",
        "projects/example/cache-alias/private-package",
        ".state/server/private",
    ] {
        assert!(w.read(path, 0, 64).is_err(), "{path}");
        assert!(w.info(path).is_err(), "{path}");
    }
    let list = w.list("caches", 0, 100).unwrap();
    assert_eq!(list["total"], 1);
    assert_eq!(list["entries"][0]["name"], "public");
    assert!(
        w.transfer("caches", "projects/example/copied", false, false)
            .is_err()
    );
    assert!(w.delete("caches", true).is_err());
    assert!(f.cache.join("private-package").is_file());
    assert!(w.read("caches/public/data", 0, 64).is_ok());
}

#[test]
fn jvm_native_home_and_aliases_preserve_arguments() {
    let f = Fixture::new();
    fs::create_dir_all(f.cache.join("gradle/caches")).unwrap();
    fs::create_dir_all(f.cache.join("maven/repository")).unwrap();
    fs::create_dir_all(f._root.path().join(".gradle")).unwrap();
    fs::create_dir_all(f._root.path().join(".m2")).unwrap();
    symlink(
        f.cache.join("gradle/caches"),
        f._root.path().join(".gradle/caches"),
    )
    .unwrap();
    symlink(
        f.cache.join("maven/repository"),
        f._root.path().join(".m2/repository"),
    )
    .unwrap();
    for tool in ["gradle", "mvn"] {
        let r = f
            .command(tool, &["build", "--no-build-cache"])
            .output()
            .unwrap();
        assert!(r.status.success());
        assert_eq!(stdout(&r), "build\n--no-build-cache\n");
        assert!(stderr(&r).contains("shared native JVM store"), "{tool}");
        let r = f.command(tool, &["--version"]).output().unwrap();
        assert_eq!(stderr(&r), "");
    }
    let r = f
        .command(
            "gradle",
            &["--gradle-user-home", "/custom", "assembleDebug"],
        )
        .output()
        .unwrap();
    assert_eq!(stderr(&r), "");
    let r = f
        .command("mvn", &["-Dmaven.repo.local=/custom", "package"])
        .output()
        .unwrap();
    assert_eq!(stderr(&r), "");
    for tool in ["bunx", "uvx", "npx"] {
        let r = f
            .command(tool, &["example", "--", "with spaces"])
            .output()
            .unwrap();
        assert!(r.status.success());
        assert_eq!(stdout(&r), "example\n--\nwith spaces\n");
        assert!(stderr(&r).contains("managed package/cache store"), "{tool}");
    }
    let r = f
        .command("ccache", &["gcc", "-c", "example.c"])
        .output()
        .unwrap();
    assert!(r.status.success());
    assert_eq!(stderr(&r), "");
}

#[test]
fn parallel_ccache_compile_is_not_mistaken_for_cache_cleanup() {
    let f = Fixture::new();
    f.script("ccache", "#!/bin/sh\nif [ \"$1\" = gcc ]; then printf 'ready\\n'; if [ \"$3\" = hold.c ]; then exec sleep 30; fi; fi\n");
    let mut active = f
        .command("ccache", &["gcc", "-c", "hold.c"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    use std::io::{BufRead, BufReader};
    let mut line = String::new();
    BufReader::new(active.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "ready\n");
    let parallel = f
        .command("ccache", &["gcc", "-c", "other.c"])
        .output()
        .unwrap();
    let blocked = f.command("ccache", &["-c"]).output().unwrap();
    let _ = active.kill();
    let _ = active.wait();
    assert!(parallel.status.success(), "{}", stderr(&parallel));
    assert_eq!(stderr(&parallel), "");
    assert!(!blocked.status.success());
    assert!(stderr(&blocked).contains("active"));
}

#[test]
fn cargo_owner_records_native_build_directory_and_refuses_collision() {
    let f = Fixture::new();
    f.fake_cargo();
    let owner = f.cache.join(".owners/cargo/ab0123456789abcd.json");
    let build = f.cache.join("builds/cargo/ab/0123456789abcd");
    let metadata = f
        .command("cargo", &["metadata", "--no-deps"])
        .output()
        .unwrap();
    assert!(metadata.status.success());
    assert!(!owner.exists());
    let result = f.command("cargo", &["build"]).output().unwrap();
    assert!(result.status.success(), "{}", stderr(&result));
    let record: Value = serde_json::from_slice(&fs::read(&owner).unwrap()).unwrap();
    assert_eq!(
        record["workspace_root"],
        f.project.to_string_lossy().as_ref()
    );
    assert_eq!(record["build_directory"], build.to_string_lossy().as_ref());
    fs::create_dir_all(&build).unwrap();
    fs::write(build.join("fixture.o"), b"cache").unwrap();
    let other = f.workspace.join("projects/other");
    fs::create_dir_all(&other).unwrap();
    let collision = f
        .command("cargo", &["build"])
        .current_dir(&other)
        .output()
        .unwrap();
    assert!(!collision.status.success());
    assert!(stderr(&collision).contains("different owner"));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&owner).unwrap()).unwrap(),
        record
    );
    let status = f
        .command("briareus-toolchain", &["cache-status"])
        .output()
        .unwrap();
    assert!(status.status.success(), "{}", stderr(&status));
    let json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(json["entries"][0]["owner_state"], "present");
    assert_eq!(json["entries"][0]["active_lease"], false);
    assert!(json["entries"][0]["allocated_bytes"].as_u64().unwrap() > 0);
    fs::remove_dir_all(&f.project).unwrap();
    let status = f
        .command("briareus-toolchain", &["cache-status"])
        .current_dir(&f.workspace)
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
fn cache_inventory_preserves_legacy_roots_and_reports_active_leases() {
    let f = Fixture::new();
    f.fake_cargo();
    let native = fs::read_to_string(f.originals.join("cargo")).unwrap();
    f.script(
        "cargo",
        &(native + "\nif [ \"$1\" = build ]; then printf 'ready\\n'; exec sleep 30; fi\n"),
    );
    let build = f.cache.join("builds/cargo/ab/0123456789abcd");
    let legacy = f.cache.join("builds/cargo/ff/1234567890abcd");
    fs::create_dir_all(&build).unwrap();
    fs::create_dir_all(&legacy).unwrap();
    fs::write(legacy.join("old.o"), b"legacy").unwrap();
    let mut child = f
        .command("cargo", &["build"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    use std::io::{BufRead, BufReader};
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    for _ in 0..3 {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "ready\n" {
            break;
        }
    }
    let status = f
        .command("briareus-toolchain", &["cache-status"])
        .output()
        .unwrap();
    let _ = child.kill();
    let _ = child.wait();
    assert!(status.status.success(), "{}", stderr(&status));
    let json: Value = serde_json::from_slice(&status.stdout).unwrap();
    let entries = json["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["owner_state"], "present");
    assert_eq!(entries[0]["active_lease"], true);
    assert_eq!(entries[1]["owner_state"], "unregistered");
    assert!(entries[1]["active_lease"].is_null());
    assert!(legacy.join("old.o").is_file());
    let owner = f.cache.join(".owners/cargo/ab0123456789abcd.json");
    fs::write(owner, b"not-json").unwrap();
    let status = f
        .command("briareus-toolchain", &["cache-status"])
        .output()
        .unwrap();
    let json: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(json["entries"][0]["owner_state"], "invalid");
}

#[test]
fn managed_cache_does_not_follow_symlinked_build_roots_or_owner_records() {
    let f = Fixture::new();
    f.fake_cargo();
    let outside = f._root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::create_dir_all(f.cache.join("builds/cargo")).unwrap();
    symlink(&outside, f.cache.join("builds/cargo/ab")).unwrap();
    let r = f.command("cargo", &["build"]).output().unwrap();
    assert!(r.status.success());
    assert!(stdout(&r).starts_with("native\n"));
    assert!(!f.cache.join(".owners").exists());
    fs::remove_file(f.cache.join("builds/cargo/ab")).unwrap();
    fs::create_dir_all(f.cache.join("builds/cargo/ab/0123456789abcd")).unwrap();
    symlink(&outside, f.cache.join(".owners")).unwrap();
    let r = f.command("cargo", &["build"]).output().unwrap();
    assert!(!r.status.success());
    assert!(stderr(&r).contains("invalid cache directory"));
    let r = f
        .command("briareus-toolchain", &["cache-status"])
        .output()
        .unwrap();
    assert!(!r.status.success());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}
