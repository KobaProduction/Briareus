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
    assert_panel_account_sources(&dockerfile);
    assert_panel_account_context(&ignores);
    assert_safe_panel_context(&ignores, owner);
}

fn assert_panel_account_sources(dockerfile: &str) {
    // Native owner accounts also imports Hand core; the production image
    // needs its complete transitive path dependency.
    assert_required_lines(
        dockerfile,
        &[
            "COPY shared/hand-required/hand-core/Cargo.toml shared/hand-required/hand-core/Cargo.toml",
            "COPY shared/hand-required/hand-core/src/ shared/hand-required/hand-core/src/",
            "COPY shared/provider-accounts/Cargo.toml shared/provider-accounts/Cargo.toml",
            "COPY shared/provider-accounts/src/ shared/provider-accounts/src/",
        ],
        "missing owner-local production source ",
    );
}

fn assert_panel_account_context(ignores: &str) {
    assert_required_lines(
        ignores,
        &[
            "!shared/hand-required/hand-core/",
            "!shared/hand-required/hand-core/Cargo.toml",
            "!shared/hand-required/hand-core/src/",
            "!shared/hand-required/hand-core/src/**",
            "!shared/provider-accounts/",
            "!shared/provider-accounts/Cargo.toml",
            "!shared/provider-accounts/src/",
            "!shared/provider-accounts/src/**",
        ],
        "missing owner-local Docker context input ",
    );
}

fn assert_safe_panel_context(ignores: &str, owner: &str) {
    assert_required_lines(
        ignores,
        &[&format!("!{owner}/src/**"), "**/.env", "**/secrets/**"],
        "missing safe build input ",
    );
}

fn assert_required_lines(document: &str, entries: &[&str], context: &str) {
    for &entry in entries {
        assert!(
            document.lines().any(|line| line == entry),
            "{context}{entry}"
        );
    }
}

fn service_dockerfiles(root: &Path) -> Vec<PathBuf> {
    let mut pending = vec![root.join("services")];
    let mut files = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            collect_service_dockerfile(entry.unwrap(), &mut pending, &mut files);
        }
    }
    files
}

fn collect_service_dockerfile(
    entry: fs::DirEntry,
    pending: &mut Vec<PathBuf>,
    files: &mut Vec<PathBuf>,
) {
    let file_type = entry.file_type().unwrap();
    let path = entry.path();
    if file_type.is_dir() {
        pending.push(path);
    } else if file_type.is_file() && entry.file_name().to_str() == Some("Dockerfile") {
        files.push(path);
    }
}

#[test]
fn rust_images_isolate_cargo_caches_and_export_runtime_files() {
    let mut ids = std::collections::BTreeSet::new();
    for path in service_dockerfiles(&root()) {
        let recipe = fs::read_to_string(&path).unwrap();
        if !recipe.contains("cargo build") {
            continue;
        }
        collect_cache_ids(&recipe, &mut ids);
        assert_cache_refresh(&recipe, &path);
        assert!(
            recipe.contains("/cargo/registry,sharing=locked"),
            "{path:?}"
        );
        assert!(recipe.contains("target,sharing=locked"), "{path:?}");
        assert_runtime_exports(&recipe, &path);
    }
    assert!(!ids.is_empty());
}

fn cache_suffix(recipe: &str) -> String {
    let image = recipe
        .lines()
        .find_map(|line| line.strip_prefix("FROM rust:"))
        .unwrap();
    let mut version = image.split('.');
    let major = version.next().unwrap();
    let minor = version.next().unwrap();
    format!("-rust-{major}.{minor}-${{TARGETARCH}},target=/cargo-target,sharing=locked")
}

fn assert_cache_refresh(recipe: &str, path: &Path) {
    let suffix = cache_suffix(recipe);
    let (setup, build) = recipe
        .split_once("cargo build --locked")
        .expect("locked Cargo build");
    assert!(
        setup.lines().any(|line| line == "ARG TARGETARCH"),
        "{path:?}"
    );
    assert!(
        setup.contains(&suffix),
        "{path:?}: missing architecture/toolchain cache namespace"
    );
    assert_inputs_refreshed(setup, build, path);
}

fn assert_inputs_refreshed(setup: &str, build: &str, path: &Path) {
    let copied = setup.rfind("COPY ").unwrap();
    let refresh = setup.rfind("find /src -type f -exec touch {} +").unwrap();
    assert!(
        refresh > copied,
        "{path:?}: restore must not reuse stale source timestamps"
    );
    assert!(
        build
            .lines()
            .next()
            .unwrap()
            .contains("--target-dir /cargo-target"),
        "{path:?}"
    );
}

fn collect_cache_ids(recipe: &str, ids: &mut std::collections::BTreeSet<String>) {
    for mount in recipe.lines().filter(|s| s.contains("--mount=type=cache,")) {
        let fields = mount.split_once("id=").unwrap().1;
        let id = fields.split_once(',').unwrap().0;
        assert!(ids.insert(id.to_owned()), "duplicate cache ID {id}");
    }
}

fn assert_runtime_exports(recipe: &str, path: &Path) {
    let installed: Vec<_> = recipe
        .lines()
        .filter(|line| line.contains("install -D"))
        .flat_map(str::split_whitespace)
        .filter(|word| word.starts_with("/out/"))
        .collect();
    let mut exports = 0;
    for line in recipe.lines() {
        if let Some(copy) = line.strip_prefix("COPY --from=build ") {
            let source = copy.split_whitespace().next().unwrap();
            assert!(source.starts_with("/out/"), "{path:?}: {line}");
            assert!(installed.contains(&source), "{path:?}: {source}");
            exports += 1;
        }
    }
    assert!(exports > 0, "{path:?}");
}

#[test]
fn shared_telemetry_docker_images_include_every_source_module() {
    let root = root();
    let mut consumers = 0;
    for dockerfile in service_dockerfiles(&root) {
        let recipe = fs::read_to_string(&dockerfile).unwrap();
        if uses_complete_telemetry_source(&recipe, &dockerfile) {
            assert_complete_telemetry_context(&root, &dockerfile);
            consumers += 1;
        }
    }
    assert!(consumers > 0, "no Docker images consume shared telemetry");
}

fn uses_complete_telemetry_source(recipe: &str, dockerfile: &Path) -> bool {
    if recipe
        .lines()
        .any(|line| line == "COPY shared/telemetry/src/ shared/telemetry/src/")
    {
        return true;
    }
    assert!(
        !recipe.contains("COPY shared/telemetry/src/lib.rs"),
        "{} copies only the telemetry crate root",
        dockerfile.display()
    );
    false
}

fn assert_complete_telemetry_context(root: &Path, dockerfile: &Path) {
    let ignores = fs::read_to_string(dockerfile.with_file_name("Dockerfile.dockerignore"))
        .unwrap_or_default();
    let owner = dockerfile.strip_prefix(root).unwrap();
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
}

const TOOL_PERMISSION_IMAGE_COPY_RULES: &[&str] = &[
    "COPY shared/tool-permissions/Cargo.toml shared/tool-permissions/Cargo.toml",
    "COPY shared/tool-permissions/src/ shared/tool-permissions/src/",
];

const TOOL_PERMISSION_CONTEXT_RULES: &[&str] = &[
    "!shared/tool-permissions/",
    "!shared/tool-permissions/Cargo.toml",
    "!shared/tool-permissions/src/",
    "!shared/tool-permissions/src/**",
];

#[test]
fn shared_tool_permissions_are_packaged_in_both_consumer_images() {
    for owner in [
        "services/control-panel/api",
        "services/hands/observability/grafana",
    ] {
        assert_tool_permission_image_inputs(owner);
    }
}

fn assert_tool_permission_image_inputs(owner: &str) {
    let dockerfile = fs::read_to_string(root().join(owner).join("Dockerfile")).unwrap();
    let ignores = fs::read_to_string(root().join(owner).join("Dockerfile.dockerignore")).unwrap();
    let context = format!("{owner}: ");
    assert_required_lines(&dockerfile, TOOL_PERMISSION_IMAGE_COPY_RULES, &context);
    assert_required_lines(&ignores, TOOL_PERMISSION_CONTEXT_RULES, &context);
}

#[test]
fn radare2_hand_packages_a_private_engine_client_without_engine_lifecycle() {
    let owner = root().join("services/hands/radare2");
    let recipe = fs::read_to_string(owner.join("Dockerfile")).unwrap();
    let ignores = fs::read_to_string(owner.join("Dockerfile.dockerignore")).unwrap();
    let compose = fs::read_to_string(owner.join("docker-compose.yaml")).unwrap();
    let backend = fs::read_to_string(owner.join("src/backend.rs")).unwrap();
    assert_required_radare2_inputs(&recipe, &compose);
    assert_no_radare2_image_lifecycle(&recipe, &compose);
    assert_no_radare2_backend_lifecycle(&backend, &ignores);
    assert!(!owner.join("native-patches").exists());
    assert!(!owner.join("tests/native-engine").exists());
}

fn assert_required_radare2_inputs(recipe: &str, compose: &str) {
    for text in [
        "ARG CARGO_BUILD_JOBS=8",
        "COPY --from=build /out/briareus-radare2",
    ] {
        assert!(
            recipe.contains(text),
            "missing native packaging input {text}"
        );
    }
    for text in ["RADARE2_PROVIDER_URL:", "RADARE2_PROVIDER_TOKEN:"] {
        assert!(
            compose.contains(text),
            "missing private provider setting {text}"
        );
    }
}

const RETIRED_RADARE2_BUILD_STEPS: &[&str] = &[
    "AS engine-build",
    "AS engine-artifact",
    "make -j",
    "r2pm -i",
    "R2GHIDRA_COMMIT",
    "ADD --checksum",
];
const RETIRED_RADARE2_VOLUMES: &[&str] = &[
    "analysis-state",
    "SERVER_MOUNT_PATH",
    "BRIAREUS_RADARE2_STATE_DIR",
    "source: workspace",
];
const RETIRED_RADARE2_BACKEND_LIFECYCLE: &[&str] = &[
    "ChildStdin",
    "Command::new",
    "kill_on_drop",
    "fn terminate",
    "BRIAREUS_RADARE2_STATE_DIR",
];
const RETIRED_RADARE2_CONTEXT_INPUTS: &[&str] = &[
    "native-patches/",
    "tests/native-engine/",
    "system-packages.txt",
];

fn assert_no_radare2_image_lifecycle(recipe: &str, compose: &str) {
    assert_no_fragments(
        recipe,
        RETIRED_RADARE2_BUILD_STEPS,
        "Hand must not build the external engine: ",
    );
    assert_no_fragments(
        compose,
        RETIRED_RADARE2_VOLUMES,
        "Hand owns no engine state volume: ",
    );
}

fn assert_no_radare2_backend_lifecycle(backend: &str, ignores: &str) {
    assert_no_fragments(
        backend,
        RETIRED_RADARE2_BACKEND_LIFECYCLE,
        "Hand should only forward to engine: ",
    );
    assert_no_fragments(
        ignores,
        RETIRED_RADARE2_CONTEXT_INPUTS,
        "retired bundled engine input: ",
    );
}

fn assert_no_fragments(document: &str, fragments: &[&str], context: &str) {
    for &fragment in fragments {
        assert!(!document.contains(fragment), "{context}{fragment}");
    }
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
    assert_no_legacy_runtime_authority(&values);
}

fn assert_no_legacy_runtime_authority(values: &std::collections::BTreeMap<String, String>) {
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
