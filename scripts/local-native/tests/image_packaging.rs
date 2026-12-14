//! Native executable ownership and immutable image inputs. These contracts
//! replace the former Python-only image-packaging tests.
use briareus_local::local::{ensure_dependency_environment, runtime_values};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

#[test]
fn native_panel_api_docker_context_keeps_nested_rust_modules_and_excludes_secrets() {
    let root = root();
    let owner = "services/control-panel/api";
    let dockerfile = fs::read_to_string(root.join(owner).join("Dockerfile")).unwrap();
    let ignores = fs::read_to_string(root.join(owner).join("Dockerfile.dockerignore")).unwrap();
    assert!(
        dockerfile
            .lines()
            .any(|line| line == format!("COPY {owner}/src/ {owner}/src/"))
    );
    // The production image must package the same owner-local encrypted
    // account dependency used by native builds, including its allowlisted
    // Docker context paths. Source-only Cargo checks cannot detect a missing
    // COPY directive at deploy time.
    for value in [
        // Owner accounts imports the native Hand core: the Docker image needs
        // the complete transitive path dependency, not just its direct owner.
        "COPY shared/hand-core/Cargo.toml shared/hand-core/Cargo.toml",
        "COPY shared/hand-core/src/ shared/hand-core/src/",
        "COPY shared/provider-accounts/Cargo.toml shared/provider-accounts/Cargo.toml",
        "COPY shared/provider-accounts/src/ shared/provider-accounts/src/",
    ] {
        assert!(
            dockerfile.lines().any(|line| line == value),
            "missing owner-local production source {value}"
        );
    }
    for value in [
        "!shared/hand-core/",
        "!shared/hand-core/Cargo.toml",
        "!shared/hand-core/src/",
        "!shared/hand-core/src/**",
        "!shared/provider-accounts/",
        "!shared/provider-accounts/Cargo.toml",
        "!shared/provider-accounts/src/",
        "!shared/provider-accounts/src/**",
    ] {
        assert!(
            ignores.lines().any(|line| line == value),
            "missing owner-local Docker context input {value}"
        );
    }
    for value in [
        format!("!{owner}/src/**"),
        "**/.env".into(),
        "**/secrets/**".into(),
    ] {
        assert!(
            ignores.lines().any(|line| line == value),
            "missing safe build input {value}"
        );
    }
}

fn service_dockerfiles(root: &Path) -> Vec<PathBuf> {
    let mut pending = vec![root.join("services")];
    let mut files = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let file_type = entry.file_type().unwrap();
            let path = entry.path();
            if file_type.is_dir() {
                pending.push(path);
            } else if file_type.is_file() && entry.file_name().to_str() == Some("Dockerfile") {
                files.push(path);
            }
        }
    }
    files
}

#[test]
fn shared_telemetry_docker_images_include_every_source_module() {
    let root = root();
    let mut consumers = 0;
    for dockerfile in service_dockerfiles(&root) {
        let recipe = fs::read_to_string(&dockerfile).unwrap();
        if !recipe
            .lines()
            .any(|line| line == "COPY shared/telemetry/src/ shared/telemetry/src/")
        {
            assert!(
                !recipe.contains("COPY shared/telemetry/src/lib.rs"),
                "{} copies only the telemetry crate root",
                dockerfile.display()
            );
            continue;
        }
        let ignores = fs::read_to_string(dockerfile.with_file_name("Dockerfile.dockerignore"))
            .unwrap_or_default();
        let owner = dockerfile.strip_prefix(&root).unwrap();
        assert!(
            ignores
                .lines()
                .any(|line| line == "!shared/telemetry/src/**"),
            "{} does not allow every shared telemetry source module",
            owner.display()
        );
        assert!(
            !ignores
                .lines()
                .any(|line| line == "!shared/telemetry/src/lib.rs"),
            "{} still has a single-file telemetry allowlist",
            owner.display()
        );
        consumers += 1;
    }
    assert!(consumers > 0, "no Docker images consume shared telemetry");
}

#[test]
fn shared_tool_permissions_are_packaged_in_both_consumer_images() {
    for owner in [
        "services/control-panel/api",
        "services/hands/observability/grafana",
    ] {
        let dockerfile = fs::read_to_string(root().join(owner).join("Dockerfile")).unwrap();
        let ignores =
            fs::read_to_string(root().join(owner).join("Dockerfile.dockerignore")).unwrap();
        for entry in [
            "COPY shared/tool-permissions/Cargo.toml shared/tool-permissions/Cargo.toml",
            "COPY shared/tool-permissions/src/ shared/tool-permissions/src/",
        ] {
            assert!(
                dockerfile.lines().any(|line| line == entry),
                "{owner}: {entry}"
            );
        }
        for entry in [
            "!shared/tool-permissions/",
            "!shared/tool-permissions/Cargo.toml",
            "!shared/tool-permissions/src/",
            "!shared/tool-permissions/src/**",
        ] {
            assert!(
                ignores.lines().any(|line| line == entry),
                "{owner}: {entry}"
            );
        }
    }
}

#[test]
fn radare2_hand_packages_a_private_engine_client_without_engine_lifecycle() {
    let owner = root().join("services/hands/radare2");
    let recipe = fs::read_to_string(owner.join("Dockerfile")).unwrap();
    let ignores = fs::read_to_string(owner.join("Dockerfile.dockerignore")).unwrap();
    let compose = fs::read_to_string(owner.join("docker-compose.yaml")).unwrap();
    let backend = fs::read_to_string(owner.join("src/backend.rs")).unwrap();
    for text in [
        "ARG CARGO_BUILD_JOBS=8",
        "COPY --from=build /out/briareus-radare2",
    ] {
        assert!(
            recipe.contains(text),
            "missing native packaging input {text}"
        );
    }
    for text in ["RADARE2_ENGINE_URL:", "RADARE2_ENGINE_TOKEN:"] {
        assert!(
            compose.contains(text),
            "missing private engine setting {text}"
        );
    }
    for text in [
        "AS engine-build",
        "AS engine-artifact",
        "make -j",
        "r2pm -i",
        "R2GHIDRA_COMMIT",
        "ADD --checksum",
    ] {
        assert!(
            !recipe.contains(text),
            "Hand must not build the external engine: {text}"
        );
    }
    for text in [
        "analysis-state",
        "SERVER_MOUNT_PATH",
        "BRIAREUS_RADARE2_STATE_DIR",
        "source: workspace",
    ] {
        assert!(
            !compose.contains(text),
            "Hand owns no engine state volume: {text}"
        );
    }
    for text in [
        "ChildStdin",
        "Command::new",
        "kill_on_drop",
        "fn terminate",
        "BRIAREUS_RADARE2_STATE_DIR",
    ] {
        assert!(
            !backend.contains(text),
            "Hand should only forward to engine: {text}"
        );
    }
    for text in [
        "native-patches/",
        "tests/native-engine/",
        "system-packages.txt",
    ] {
        assert!(
            !ignores.contains(text),
            "retired bundled engine input: {text}"
        );
    }
    assert!(!owner.join("native-patches").exists());
    assert!(!owner.join("tests/native-engine").exists());
}

#[test]
fn git_provider_runtime_images_include_shellcheck_for_repository_hooks() {
    for name in ["github", "gitlab"] {
        let recipe =
            fs::read_to_string(root().join(format!("services/hands/svc/{name}/Dockerfile")))
                .unwrap();
        assert!(
            recipe.contains("apt-get install -y --no-install-recommends git shellcheck"),
            "native {name} provider needs ShellCheck when running user repository hooks"
        );
    }
}

#[test]
fn dependency_environment_is_idempotent_and_does_not_invent_retired_runtime_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("runtime.env");
    fs::write(&path, "POSTGRES_PASSWORD=keep-this\n").unwrap();
    ensure_dependency_environment(&path).unwrap();
    let first = fs::read(&path).unwrap();
    ensure_dependency_environment(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), first);
    let values = runtime_values(&path).unwrap();
    assert_eq!(values["POSTGRES_PASSWORD"], "keep-this");
    for retired in [
        "BRIAREUS_RUNTIME_BASE",
        "BRIAREUS_GHIDRA_ENGINE_TOKEN",
        "GHIDRA_MCP_URL",
        "GHIDRA_DIRECT_UPLOAD_URL",
    ] {
        assert!(
            !values.contains_key(retired),
            "unexpected legacy runtime authority: {retired}"
        );
    }
}
