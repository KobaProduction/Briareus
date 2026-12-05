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

#[test]
fn outgoing_non_head_and_dirty_push_are_rejected() {
    let dir = fixture();
    let root = dir.path();
    let head = git_text(root, &["rev-parse", "HEAD"]).unwrap();
    let zero = "0".repeat(head.len());
    let other = "a".repeat(head.len());
    assert!(
        hook_paths(
            root,
            Mode::Push,
            &format!("refs/heads/test {other} refs/heads/test {zero}\n")
        )
        .is_err()
    );
    assert!(
        !hook_paths(
            root,
            Mode::Push,
            &format!("refs/heads/test {head} refs/heads/test {zero}\n")
        )
        .unwrap()
        .is_empty()
    );
    assert!(hook_paths(root, Mode::Push, "invalid line").is_err());
    stage_change(root);
    assert!(
        hook_paths(
            root,
            Mode::Push,
            &format!("refs/heads/test {head} refs/heads/test {zero}\n")
        )
        .is_err()
    );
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

#[test]
fn receipts_are_reused_only_for_identical_source() {
    let dir = fixture();
    let root = dir.path();
    let static_calls = Cell::new(0);
    let test_calls = Cell::new(0);
    let validate = || {
        validate_with(
            root,
            Backend::Sqlite,
            true,
            |_| {
                static_calls.set(static_calls.get() + 1);
                Ok(())
            },
            |_, _| {
                test_calls.set(test_calls.get() + 1);
                Ok(())
            },
        )
    };
    validate().unwrap();
    let first = receipts(root).unwrap();
    validate().unwrap();
    assert_eq!((static_calls.get(), test_calls.get()), (1, 1));
    stage_change(root);
    validate().unwrap();
    let second = receipts(root).unwrap();
    assert_ne!(first["tests_sqlite"], second["tests_sqlite"]);
    assert_eq!(second["tests_sqlite"], second["static"]);
    assert_eq!((static_calls.get(), test_calls.get()), (2, 2));
}

#[test]
fn backend_specific_receipt_and_static_only_never_authorize_another_suite() {
    let dir = fixture();
    let root = dir.path();
    validate_with(
        root,
        Backend::Sqlite,
        false,
        |_| Ok(()),
        |_, _| panic!("static-only ran tests"),
    )
    .unwrap();
    assert!(require_receipt(root, Backend::Sqlite).is_err());
    validate_with(
        root,
        Backend::Sqlite,
        true,
        |_| panic!("static cache not reused"),
        |_, b| {
            assert_eq!(b, Backend::Sqlite);
            Ok(())
        },
    )
    .unwrap();
    require_receipt(root, Backend::Sqlite).unwrap();
    assert!(require_receipt(root, Backend::Postgresql).is_err());
    assert!(require_receipt(root, Backend::Both).is_err());
    validate_with(
        root,
        Backend::Postgresql,
        true,
        |_| panic!("static cache not reused"),
        |_, b| {
            assert_eq!(b, Backend::Postgresql);
            Ok(())
        },
    )
    .unwrap();
    require_receipt(root, Backend::Sqlite).unwrap();
    require_receipt(root, Backend::Postgresql).unwrap();
    assert!(require_receipt(root, Backend::Both).is_err());
}

#[test]
fn failed_tests_and_source_change_cannot_issue_receipt() {
    let dir = fixture();
    let root = dir.path();
    let result = validate_with(
        root,
        Backend::Sqlite,
        true,
        |_| Ok(()),
        |_, _| bail!("fixture failure"),
    );
    assert!(result.is_err());
    assert!(receipts(root).unwrap().is_empty());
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
fn database_coverage_requires_exact_backend_and_real_coverage() {
    let mut report = serde_json::json!({"passed":true,"database_backend":"sqlite","sqlite_migration_coverage":true,"postgres_coverage":false});
    database_coverage(&report, Backend::Sqlite).unwrap();
    assert!(database_coverage(&report, Backend::Postgresql).is_err());
    report["database_backend"] = "both".into();
    assert!(database_coverage(&report, Backend::Both).is_err());
    report["postgres_coverage"] = true.into();
    database_coverage(&report, Backend::Both).unwrap();
    report["passed"] = false.into();
    assert!(database_coverage(&report, Backend::Both).is_err());
    assert_eq!(Backend::parse(" sqlite ").unwrap(), Backend::Sqlite);
    assert_eq!(Backend::parse("POSTGRESQL").unwrap(), Backend::Postgresql);
    assert!(Backend::parse("invalid").is_err());
}
