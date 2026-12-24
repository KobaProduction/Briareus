use super::*;
use std::cell::Cell;
use tempfile::TempDir;

fn fixture() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    git(root, &["init", "-q"]).unwrap();
    git(root, &["config", "user.name", "Quality Fixture"]).unwrap();
    git(root, &["config", "user.email", "quality@example.invalid"]).unwrap();
    // This disposable fixture has no project hooks. Never change real hooks.
    fs::create_dir(root.join(".git/fixture-hooks")).unwrap();
    git(root, &["config", "core.hooksPath", ".git/fixture-hooks"]).unwrap();
    fs::write(root.join("src.rs"), "fn main() {}\n").unwrap();
    git(root, &["add", "src.rs"]).unwrap();
    git(root, &["commit", "-qm", "fixture"]).unwrap();
    dir
}

fn stage_change(root: &Path) {
    fs::write(
        root.join("src.rs"),
        "fn main() { println!(\"fixture\"); }\n",
    )
    .unwrap();
    git(root, &["add", "src.rs"]).unwrap();
}

#[test]
fn rejects_unstaged_and_untracked_source() {
    let dir = fixture();
    let root = dir.path();
    fs::write(root.join("src.rs"), "changed").unwrap();
    assert!(
        hook_paths(root, Mode::Staged, "")
            .unwrap_err()
            .to_string()
            .contains("Stage all")
    );
    git(root, &["add", "src.rs"]).unwrap();
    fs::write(root.join("new.rs"), "untracked").unwrap();
    assert!(hook_paths(root, Mode::Staged, "").is_err());
    fs::remove_file(root.join("new.rs")).unwrap();
    assert_eq!(
        hook_paths(root, Mode::Staged, "").unwrap(),
        BTreeSet::from(["src.rs".into()])
    );
}

fn assert_legacy_python_rejected(root: &Path) {
    let error = verify_implementation_language(root).unwrap_err();
    assert!(error.to_string().contains("legacy.py"));
}

fn assert_retired_python_dependencies_rejected(root: &Path) {
    for input in [
        "pyproject.toml",
        "uv.lock",
        ".ruff.toml",
        "mypy.ini",
        "requirements-dev.txt",
        "stub.pyi",
    ] {
        fs::write(root.join(input), "retired Python dependency").unwrap();
        let error = verify_implementation_language(root).unwrap_err();
        assert!(error.to_string().contains(input), "{error}");
        fs::remove_file(root.join(input)).unwrap();
    }
}

#[test]
fn rejects_reintroduced_python_in_index_or_worktree() {
    let dir = fixture();
    let root = dir.path();
    verify_implementation_language(root).unwrap();
    fs::write(root.join("legacy.py"), "print('legacy')\n").unwrap();
    assert_legacy_python_rejected(root);
    git(root, &["add", "legacy.py"]).unwrap();
    fs::remove_file(root.join("legacy.py")).unwrap();
    assert_legacy_python_rejected(root);
    assert_retired_python_dependencies_rejected(root);
}

#[test]
fn outgoing_non_head_and_dirty_push_are_rejected() {
    let dir = fixture();
    let root = dir.path();
    let head = git_text(root, &["rev-parse", "HEAD"]).unwrap();
    let zero = "0".repeat(head.len());
    let other = "a".repeat(head.len());
    let update = |local: &str| format!("refs/heads/test {local} refs/heads/test {zero}\n");
    assert!(hook_paths(root, Mode::Push, &update(&other)).is_err());
    assert_eq!(
        hook_paths(root, Mode::Push, &update(&head)).unwrap(),
        BTreeSet::from(["scripts/quality-native/Cargo.toml".into()])
    );
    assert!(hook_paths(root, Mode::Push, "invalid line").is_err());
    stage_change(root);
    assert!(hook_paths(root, Mode::Push, &update(&head)).is_err());
}

#[test]
fn fingerprint_includes_git_mode_and_worktree_bytes() {
    let dir = fixture();
    let root = dir.path();
    let initial = fingerprint(root).unwrap();
    git(root, &["update-index", "--chmod=+x", "src.rs"]).unwrap();
    assert_ne!(fingerprint(root).unwrap(), initial);
    git(root, &["update-index", "--chmod=-x", "src.rs"]).unwrap();
    assert_eq!(fingerprint(root).unwrap(), initial);
    fs::write(root.join("src.rs"), "changed").unwrap();
    assert_ne!(fingerprint(root).unwrap(), initial);
}

fn count_fixture_call(calls: &Cell<u8>) -> Result<()> {
    calls.set(calls.get() + 1);
    Ok(())
}

fn validate_counted_sqlite(root: &Path, static_calls: &Cell<u8>, test_calls: &Cell<u8>) {
    validate_with(
        root,
        Backend::Sqlite,
        true,
        |_| count_fixture_call(static_calls),
        |_, _| count_fixture_call(test_calls),
    )
    .unwrap();
}

#[test]
fn receipts_are_reused_only_for_identical_source() {
    let dir = fixture();
    let root = dir.path();
    let static_calls = Cell::new(0);
    let test_calls = Cell::new(0);
    let validate = || validate_counted_sqlite(root, &static_calls, &test_calls);
    validate();
    let first = receipts(root).unwrap();
    validate();
    assert_eq!((static_calls.get(), test_calls.get()), (1, 1));
    stage_change(root);
    validate();
    let second = receipts(root).unwrap();
    assert_ne!(first["tests_sqlite"], second["tests_sqlite"]);
    assert_eq!(second["tests_sqlite"], second["static"]);
    assert_eq!((static_calls.get(), test_calls.get()), (2, 2));
}

fn validate_static_only(root: &Path) {
    validate_with(
        root,
        Backend::Sqlite,
        false,
        |_| Ok(()),
        |_, _| panic!("static-only ran tests"),
    )
    .unwrap();
}

fn validate_cached_fixture_suite(root: &Path, expected: Backend) {
    validate_with(
        root,
        expected,
        true,
        |_| panic!("static cache not reused"),
        |_, actual| {
            assert_eq!(actual, expected);
            Ok(())
        },
    )
    .unwrap();
}

#[test]
fn backend_specific_receipt_and_static_only_never_authorize_another_suite() {
    let dir = fixture();
    let root = dir.path();
    validate_static_only(root);
    assert!(require_receipt(root, Backend::Sqlite).is_err());
    validate_cached_fixture_suite(root, Backend::Sqlite);
    require_receipt(root, Backend::Sqlite).unwrap();
    assert!(require_receipt(root, Backend::Postgresql).is_err());
    assert!(require_receipt(root, Backend::Both).is_err());
    validate_cached_fixture_suite(root, Backend::Postgresql);
    require_receipt(root, Backend::Sqlite).unwrap();
    require_receipt(root, Backend::Postgresql).unwrap();
    assert!(require_receipt(root, Backend::Both).is_err());
}

fn assert_failed_suite_writes_no_receipt(root: &Path) {
    let result = validate_with(
        root,
        Backend::Sqlite,
        true,
        |_| Ok(()),
        |_, _| bail!("fixture failure"),
    );
    assert!(result.is_err());
    assert!(receipts(root).unwrap().is_empty());
}

#[test]
fn failed_tests_and_source_change_cannot_issue_receipt() {
    let dir = fixture();
    let root = dir.path();
    assert_failed_suite_writes_no_receipt(root);
    let result = validate_with(
        root,
        Backend::Sqlite,
        true,
        |r| {
            fs::write(r.join("src.rs"), "changed")?;
            Ok(())
        },
        |_, _| Ok(()),
    );
    assert!(result.unwrap_err().to_string().contains("Source changed"));
    assert!(receipts(root).unwrap().is_empty());
}

#[test]
fn stale_and_legacy_receipts_are_rejected() {
    let dir = fixture();
    let root = dir.path();
    let before = fingerprint(root).unwrap();
    fs::write(
        root.join(".git/briareus-quality.json"),
        serde_json::to_vec(&serde_json::json!({"static":before,"tests_sqlite":before})).unwrap(),
    )
    .unwrap();
    assert!(require_receipt(root, Backend::Sqlite).is_err());
    validate_with(root, Backend::Sqlite, true, |_| Ok(()), |_, _| Ok(())).unwrap();
    stage_change(root);
    assert!(require_receipt(root, Backend::Sqlite).is_err());
    assert_eq!(receipts(root).unwrap()["tests_sqlite"], before);
}

#[test]
fn receipt_survives_commit_of_exact_staged_tree() {
    let dir = fixture();
    let root = dir.path();
    stage_change(root);
    validate_with(root, Backend::Sqlite, true, |_| Ok(()), |_, _| Ok(())).unwrap();
    let before = fingerprint(root).unwrap();
    require_receipt(root, Backend::Sqlite).unwrap();
    git(root, &["commit", "-qm", "validated fixture"]).unwrap();
    assert_eq!(fingerprint(root).unwrap(), before);
    require_receipt(root, Backend::Sqlite).unwrap();
}

#[test]
fn database_selection_requires_native_postgres_for_both_supported_modes() {
    assert!(!Backend::Sqlite.requires_postgres());
    assert!(Backend::Postgresql.requires_postgres());
    assert!(Backend::Both.requires_postgres());
    assert_eq!(
        POSTGRES_ARGS,
        ["--test", "native_postgres", "--", "--ignored"]
    );
    assert_eq!(Backend::parse(" sqlite ").unwrap(), Backend::Sqlite);
    assert_eq!(Backend::parse("POSTGRESQL").unwrap(), Backend::Postgresql);
    assert!(Backend::parse("invalid").is_err());
}

fn assert_runtime_build_order(built: &[&str]) {
    assert_eq!(
        built,
        [
            "briareus-gateway",
            "briareus-control-panel-api",
            "briareus-gitlab",
            "briareus-server"
        ]
    );
}

fn assert_runtime_contract_env(root: &Path, env: &[(&str, PathBuf)]) {
    assert_eq!(
        env,
        [
            (
                "BRIAREUS_TEST_GATEWAY_BINARY",
                root.join("briareus-gateway")
            ),
            (
                "BRIAREUS_TEST_API_BINARY",
                root.join("briareus-control-panel-api")
            ),
            ("BRIAREUS_TEST_GITLAB_BINARY", root.join("briareus-gitlab")),
            ("BRIAREUS_TEST_SERVER_BINARY", root.join("briareus-server")),
        ]
    );
}

#[test]
fn aggregate_builds_all_runtime_fixtures_before_contracts() {
    let dir = tempfile::tempdir().unwrap();
    let built = std::cell::RefCell::new(Vec::new());
    native_runtime_contracts_with(
        dir.path(),
        |root, fixture| {
            let path = root.join(fixture.binary);
            fs::write(&path, "fixture").unwrap();
            built.borrow_mut().push(fixture.binary);
            Ok(path)
        },
        |root, env| {
            assert_runtime_build_order(built.borrow().as_slice());
            assert_runtime_contract_env(root, env);
            Ok(())
        },
    )
    .unwrap();
}

fn missing_or_failed_fixture(root: &Path, binary: &str, fail_build: bool) -> Result<PathBuf> {
    let path = root.join(binary);
    if binary == "briareus-control-panel-api" {
        if fail_build {
            bail!("fixture build failed");
        }
        return Ok(path);
    }
    fs::write(&path, "fixture").unwrap();
    Ok(path)
}

#[test]
fn missing_or_failed_runtime_fixture_prevents_contract_execution() {
    let dir = tempfile::tempdir().unwrap();
    for fail_build in [false, true] {
        let result = native_runtime_contracts_with(
            dir.path(),
            |root, fixture| missing_or_failed_fixture(root, fixture.binary, fail_build),
            |_, _| panic!("contracts ran without all native fixtures"),
        );
        assert!(result.is_err());
    }
}

#[test]
fn cargo_artifact_message_selects_actual_executable() {
    let output = concat!(
        r#"{"reason":"compiler-artifact","target":{"name":"dependency"},"executable":null}"#,
        "\n",
        r#"{"reason":"compiler-artifact","target":{"name":"other"},"executable":"/other"}"#,
        "\n",
        r#"{"reason":"compiler-artifact","target":{"name":"fixture"},"executable":"/custom/target/debug/fixture"}"#,
        "\n",
        r#"{"reason":"build-finished","success":true}"#,
        "\n",
    );
    assert_eq!(
        fixture_executable(output.as_bytes(), "fixture").unwrap(),
        PathBuf::from("/custom/target/debug/fixture")
    );
    assert!(fixture_executable(output.as_bytes(), "missing").is_err());
    assert!(fixture_executable(b"not a Cargo message", "fixture").is_err());
}

#[test]
fn full_suite_fixture_requires_all_postgres_executables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    assert!(
        postgres_fixture_tools(path.clone())
            .unwrap_err()
            .to_string()
            .contains("initdb")
    );
    make_postgres_fixture_tools(&path);
    assert_eq!(postgres_fixture_tools(path.clone()).unwrap(), path);
    fs::remove_file(dir.path().join("pg_ctl")).unwrap();
    assert!(
        postgres_fixture_tools(path)
            .unwrap_err()
            .to_string()
            .contains("pg_ctl")
    );
}

fn make_postgres_fixture_tools(path: &Path) {
    for name in ["initdb", "pg_ctl", "postgres", "psql"] {
        let tool = path.join(name);
        fs::write(&tool, "fixture").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
}
