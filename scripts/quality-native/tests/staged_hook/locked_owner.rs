//! No library lockfile is created in these tests: both real fixture provider locks are tracked.
use super::{Repo, independent_ifs};
use std::fs;

const SOURCE: &str = "shared/git/src/ci.rs";
const LIB: &str = "[package]\nname='briareus-git'\nversion='0.1.0'\nedition='2024'\n";

fn provider(repo: &Repo, host: &str) {
    let root = format!("services/hands/svc/{host}");
    let package = format!("briareus-{host}");
    let manifest = format!(
        "[package]\nname='{package}'\nversion='0.1.0'\nedition='2024'\n[dependencies]\nbriareus-git={{path='../../../../shared/git'}}\n"
    );
    let lock = format!(
        "version = 4\n\n[[package]]\nname = \"briareus-git\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"{package}\"\nversion = \"0.1.0\"\ndependencies = [\"briareus-git\"]\n"
    );
    repo.write(&format!("{root}/Cargo.toml"), &manifest);
    repo.write(&format!("{root}/Cargo.lock"), &lock);
    repo.write(&format!("{root}/src/lib.rs"), "pub use briareus_git::*;");
}

fn seed(repo: &Repo) {
    repo.write("shared/git/Cargo.toml", LIB);
    repo.write("shared/git/src/lib.rs", "pub mod ci;\n");
    repo.write(SOURCE, "pub fn before() {}\n");
    provider(repo, "github");
    provider(repo, "gitlab");
}

fn candidate(repo: &Repo, content: &str) {
    repo.write(SOURCE, content);
    repo.git_ok(&["add", SOURCE]);
}

fn result(repo: &Repo, success: bool) -> String {
    let output = repo.git(&["commit", "-m", "check both real fixture locks"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.success(), success, "{stderr}");
    assert!(!repo.root.join("shared/git/Cargo.lock").exists());
    stderr.into_owned()
}

#[test]
#[ignore = "real locked nested Cargo and Git; run on the approved SSD"]
fn two_owner_locks_compile_a_primary_package_and_block_real_cognitive_excess() {
    let repo = Repo::with_seed(seed);
    candidate(&repo, "pub fn after() {}\n");
    let pass = result(&repo, true);
    assert!(
        pass.contains("svc/github/Cargo.toml") && pass.contains("svc/gitlab/Cargo.toml"),
        "{pass}"
    );
    candidate(&repo, &independent_ifs(15));
    repo.write(SOURCE, "pub fn unstaged_fix() {}\n");
    assert!(result(&repo, false).contains("cognitive complexity"));
}

#[test]
#[ignore = "real locked nested Cargo and Git; run on the approved SSD"]
fn missing_second_lock_or_new_features_cannot_silently_reduce_coverage() {
    let repo = Repo::with_seed(seed);
    candidate(&repo, "pub fn after() {}\n");
    let second = "services/hands/svc/gitlab/Cargo.lock";
    repo.git_ok(&["rm", second]);
    let fail = result(&repo, false);
    assert!(
        fail.contains("Cargo.lock") || fail.contains("No such file"),
        "{fail}"
    );
    repo.git_ok(&["restore", "--source=HEAD", "--staged", "--worktree", second]);
    repo.write(
        "shared/git/Cargo.toml",
        &format!("{LIB}[features]\nadded=[]\n"),
    );
    repo.git_ok(&["add", "shared/git/Cargo.toml"]);
    assert!(result(&repo, false).contains("features changed"));
}

#[test]
#[ignore = "real locked nested Cargo and Git; run on the approved SSD"]
fn unknown_paths_and_changed_direct_dependency_fail_closed() {
    let repo = Repo::with_seed(seed);
    check_unmapped_source(&repo);
    check_dependency_removed(&repo);
}

fn check_unmapped_source(repo: &Repo) {
    let extra = "shared/git/src/unmapped.rs";
    repo.write(extra, "pub fn unowned() {}\n");
    repo.git_ok(&["add", extra]);
    let failure = result(repo, false);
    assert!(
        failure.contains("Staged Rust not covered by compiler target/dep-info"),
        "{failure}"
    );
    assert!(failure.contains(extra));
    repo.git_ok(&["rm", "--cached", extra]);
    fs::remove_file(repo.root.join(extra)).unwrap();
}

fn check_dependency_removed(repo: &Repo) {
    candidate(repo, "pub fn after() {}\n");
    let path = "services/hands/svc/github/Cargo.toml";
    let data = fs::read_to_string(repo.root.join(path)).unwrap();
    repo.write(path, data.split("[dependencies]").next().unwrap());
    repo.git_ok(&["add", path]);
    let fail = result(repo, false);
    assert!(
        fail.contains("Locked provider metadata failed")
            || fail.contains("Expected package missing"),
        "{fail}"
    );
}
