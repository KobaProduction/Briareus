//! Real Git commits and real Cargo build-script targets; no provider API calls.
use super::{Repo, independent_ifs};

const SOURCE: &str = "shared/git/owner_build.rs";
const WRAPPER: &str = "include!(\"../../../../shared/git/owner_build.rs\");\n";
const SECOND: &str = "services/hands/svc/gitlab";

fn seed(repo: &Repo) {
    repo.write(
        "shared/git/Cargo.toml",
        "[package]\nname='briareus-git'\nversion='0.1.0'\nedition='2024'\n",
    );
    repo.write(SOURCE, "fn main() {}\n");
    for name in ["github", "gitlab"] {
        provider(repo, name);
    }
}

fn provider(repo: &Repo, name: &str) {
    let root = format!("services/hands/svc/{name}");
    let identity = format!("name = \"briareus-{name}\"\nversion = \"0.1.0\"");
    repo.write(
        &format!("{root}/Cargo.toml"),
        &format!("[package]\n{identity}\nedition='2024'\n"),
    );
    repo.write(
        &format!("{root}/Cargo.lock"),
        &format!("version = 4\n[[package]]\n{identity}\n"),
    );
    repo.write(&format!("{root}/build.rs"), WRAPPER);
    repo.write(&format!("{root}/src/lib.rs"), "pub fn library() {}\n");
}

fn commit(repo: &Repo, source: &str, success: bool) -> String {
    repo.write(SOURCE, source);
    repo.git_ok(&["add", SOURCE]);
    repo.write(SOURCE, "fn main() {}\n");
    let result = repo.git(&["commit", "-m", "verify the staged build include"]);
    let log = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.success(), success, "{log}");
    log.into_owned()
}

#[test]
#[ignore = "local isolated Cargo and Git commit fixture"]
fn both_custom_builds_compile_and_actual_clippy_warns_despite_allow() {
    let repo = Repo::with_seed(seed);
    let pass = commit(
        &repo,
        "fn main() { println!(\"cargo:rerun-if-changed=build.rs\"); }\n",
        true,
    );
    for name in ["github", "gitlab"] {
        assert!(pass.contains(&format!("svc/{name}/Cargo.toml")), "{pass}");
    }
    let bad = format!(
        "fn main() {{}}\n#[allow(clippy::cognitive_complexity)]\n{}",
        independent_ifs(15)
    );
    assert!(commit(&repo, &bad, false).contains("cognitive complexity"));
}

#[test]
#[ignore = "local isolated Cargo and Git commit fixture"]
fn missing_second_lock_and_workspace_substituted_lock_fail_closed() {
    let repo = Repo::with_seed(seed);
    let lock = format!("{SECOND}/Cargo.lock");
    repo.git_ok(&["rm", &lock]);
    let source = "fn main() { /* owner lock fixture */ }\n";
    let missing = commit(&repo, source, false);
    assert!(
        missing.contains("Missing staged owner input") && missing.contains(&lock),
        "{missing}"
    );
    repo.git_ok(&["restore", "--source=HEAD", "--staged", "--worktree", &lock]);
    rejected_workspace(&repo, source);
}

fn rejected_workspace(repo: &Repo, source: &str) {
    repo.write(
        "Cargo.toml",
        "[workspace]\nmembers=['services/hands/svc/*']\n",
    );
    repo.git_ok(&["add", "Cargo.toml"]);
    let inherited = commit(repo, source, false);
    assert!(
        inherited.contains("Clippy would not use this provider lock"),
        "{inherited}"
    );
}

#[test]
#[ignore = "local isolated Cargo and Git commit fixture"]
fn disabled_custom_build_is_not_replaced_by_an_incidental_library_include() {
    let repo = Repo::with_seed(seed);
    let manifest = format!("{SECOND}/Cargo.toml");
    let library = format!("{SECOND}/src/lib.rs");
    let old = std::fs::read_to_string(repo.root.join(&manifest)).unwrap();
    repo.write(&manifest, &format!("{old}build=false\n"));
    repo.write(
        &library,
        "mod incidental { include!(\"../../../../../shared/git/owner_build.rs\"); }\n",
    );
    repo.git_ok(&["add", &manifest, &library]);
    let log = commit(&repo, "fn main() { /* build disabled */ }\n", false);
    assert!(
        log.contains("Missing primary owner custom-build evidence"),
        "{log}"
    );
}

#[test]
#[ignore = "local isolated Cargo and Git commit fixture"]
fn second_provider_library_is_not_evidence_for_its_build_script() {
    let repo = Repo::with_seed(seed);
    let wrapper = format!("{SECOND}/build.rs");
    let library = format!("{SECOND}/src/lib.rs");
    repo.write(&wrapper, "fn main() {}\n");
    repo.write(
        &library,
        "mod incidental { include!(\"../../../../../shared/git/owner_build.rs\"); }\n",
    );
    repo.git_ok(&["add", &wrapper, &library]);
    let log = commit(&repo, "fn main() { /* library only on GitLab */ }\n", false);
    assert!(
        log.contains("Expected the unconditional owner build include"),
        "{log}"
    );
}
