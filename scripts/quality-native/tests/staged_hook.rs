//! Commits in an isolated synthetic repository using the real strict hook binary.
#![cfg(unix)]
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Instant;

#[path = "staged_hook/build_owner.rs"]
mod build_owner;
#[path = "staged_hook/locked_owner.rs"]
mod locked_owner;

fn fixture_dir() -> tempfile::TempDir {
    let base = std::env::var_os("BRIAREUS_STAGED_FIXTURES_DIR")
        .or_else(|| std::env::var_os("CARGO_TARGET_DIR"))
        .expect("real commit fixtures require an external build cache");
    let path = PathBuf::from(base);
    assert!(path.is_absolute(), "expected an absolute fixture cache");
    tempfile::Builder::new()
        .prefix("staged-commit-")
        .tempdir_in(path)
        .unwrap()
}

const SOURCE: &str = "services/example/src/lib.rs";
const CARGO: &str = "[package]\nname='fixture'\nversion='0.1.0'\nedition='2024'\n";
const LOCK: &str = "version = 4\n\n[[package]]\nname = \"fixture\"\nversion = \"0.1.0\"\n";

struct Repo {
    dir: tempfile::TempDir,
    root: PathBuf,
}

impl Repo {
    fn new() -> Self {
        Self::with_seed(|_| {})
    }

    fn with_seed(extra: impl FnOnce(&Self)) -> Self {
        let dir = fixture_dir();
        let root = dir.path().join("repo");
        fs::create_dir(&root).unwrap();
        let repo = Self { dir, root };
        repo.git_ok(&["init", "--quiet"]);
        repo.git_ok(&["config", "user.name", "Strict Hook Fixture"]);
        repo.git_ok(&["config", "user.email", "fixture@invalid.example"]);
        repo.seed();
        extra(&repo);
        repo.git_ok(&["add", "."]);
        repo.git_ok(&["commit", "--quiet", "-m", "fixture base"]);
        let hook = repo.root.join(".git/hooks/pre-commit");
        symlink(env!("CARGO_BIN_EXE_briareus-staged"), hook).unwrap();
        repo
    }

    fn seed(&self) {
        self.write(SOURCE, "pub fn base() {}\n");
        self.write("services/example/src/legacy.rs", &independent_ifs(15));
        self.write(
            "services/example/src/nested/fixture.txt",
            "name resolution fixture",
        );
        self.write("services/example/Cargo.toml", CARGO);
        self.write("services/example/Cargo.lock", LOCK);
        self.write(
            ".githooks/clippy.toml",
            include_str!("../../../.githooks/clippy.toml"),
        );
    }

    fn write(&self, name: &str, data: &str) {
        let path = self.root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn git(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.root).args(args);
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
        ] {
            cmd.env_remove(key);
        }
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", Path::new("/dev/null"));
        cmd.env("CARGO_TARGET_DIR", self.dir.path().join("target"));
        cmd.output().unwrap()
    }

    fn git_ok(&self, args: &[&str]) {
        let output = self.git(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn stage(&self, source: &str) {
        self.write(SOURCE, source);
        self.git_ok(&["add", SOURCE]);
    }

    fn rejects(&self, bad: &str, reason: &str) {
        self.stage(bad);
        self.write(SOURCE, "pub fn unstaged_fix() {}\n");
        let out = self.git(&["commit", "-m", "must be blocked"]);
        let diagnostic = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "bad staged change was committed");
        assert!(
            diagnostic.contains(reason),
            "Expected {reason:?}: {diagnostic}"
        );
    }
}

fn lines(n: usize) -> String {
    format!(
        "pub fn lines() {{\n{}}}\n",
        "    std::hint::black_box(3);\n".repeat(n - 2)
    )
}

fn bool_chain(score: usize) -> String {
    let parts: Vec<_> = (0..=score).map(|i| format!("n != {i}")).collect();
    format!(
        "pub fn chain(n: i32) -> bool {{ {} }}\n",
        parts.join(" && ")
    )
}

fn independent_ifs(branches: usize) -> String {
    let cases: String = (0..branches)
        .map(|i| format!("if n == {i} {{ count += 1; }} "))
        .collect();
    // Keep compiler-only fixtures independent of the unexpanded syn decision count.
    format!(
        "pub fn steps(n: i32) -> i32 {{ let mut count = 0; macro_rules! steps {{ () => {{{{ {cases} }}}} }} steps!(); count }}\n"
    )
}

#[test]
#[ignore = "local real-commit acceptance; see docs/operations/staged-rust.md"]
fn each_excess_blocks_git_commit_even_when_the_unstaged_copy_is_fixed() {
    let repo = Repo::new();
    repo.rejects(&lines(21), "body lines 21 > 20");
    repo.rejects(&bool_chain(16), "AST score 16 > 15");
    repo.rejects(
        "pub fn nest(n: i32){if n>0 {if n>1 {if n>2 {if n>3 {}}}}}",
        "nesting 4 > 3",
    );
    repo.rejects(
        "pub fn args(_:u8,_:u8,_:u8,_:u8,_:u8,_:u8){}",
        "parameters 6 > 5",
    );
    repo.rejects("pub fn flags(_:bool,_:bool){}", "bool parameters 2 > 1");
    repo.stage(
        &("pub fn exact(_: Vec<Vec<Vec<Vec<u8>>>>) {}\n".to_owned() + &"// line\n".repeat(499)),
    );
    repo.git_ok(&["commit", "--quiet", "-m", "exact type and file boundaries"]);
}

#[test]
#[ignore = "local real-commit acceptance; see docs/operations/staged-rust.md"]
fn file_decision_and_type_limits_apply_to_the_index() {
    let repo = Repo::new();
    repo.rejects(&bool_chain(10), "cyclomatic complexity 11 > 10");
    repo.rejects(&"// line\n".repeat(501), "file lines 501 > 500");
    repo.rejects(
        "#[allow(clippy::type_complexity)] pub fn complex(_: Vec<Vec<Vec<Vec<Vec<u8>>>>>) {}",
        "very complex type",
    );
    repo.stage(
        &("pub fn exact(_: Vec<Vec<Vec<Vec<u8>>>>) {}\n".to_owned() + &"// line\n".repeat(499)),
    );
    repo.git_ok(&["commit", "--quiet", "-m", "exact type and file boundaries"]);
}

#[test]
#[ignore = "local real-commit acceptance; see docs/operations/staged-rust.md"]
fn exact_boundaries_and_an_unstaged_violation_allow_the_staged_commit() {
    let repo = Repo::new();
    let mut source = lines(20) + &bool_chain(9) + &independent_ifs(14);
    source += "pub fn edges(n:i32,_:u8,_:u8,_:u8,_:bool){if n>0 {if n>1 {if n>2 {}}}}\n";
    repo.stage(&source);
    repo.write(SOURCE, &lines(21));
    let now = Instant::now();
    repo.git_ok(&["commit", "--quiet", "-m", "allowed staged boundaries"]);
    eprintln!("strict fixture cold commit: {:?}", now.elapsed());
    repo.stage(&(source.clone() + "pub fn another() {}\n"));
    let now = Instant::now();
    repo.git_ok(&["commit", "--quiet", "-m", "warm check"]);
    eprintln!("strict fixture warm commit: {:?}", now.elapsed());
}

#[test]
#[ignore = "local real-commit acceptance; see docs/operations/staged-rust.md"]
fn suppression_and_unstaged_dependency_do_not_hide_a_violation() {
    let repo = Repo::new();
    let suppressed = format!(
        "#[allow(clippy::cognitive_complexity)]\n{}",
        independent_ifs(15)
    );
    repo.rejects(&suppressed, "Strict staged Clippy");
    repo.write(
        "services/example/src/unstaged_only.rs",
        "pub fn manual_fix() {}\n",
    );
    repo.rejects("mod unstaged_only;\n", "Clippy failed");
}

#[test]
#[ignore = "local real-commit acceptance; see docs/operations/staged-rust.md"]
fn config_only_change_cannot_weaken_the_threshold() {
    let repo = Repo::new();
    repo.write(
        ".githooks/clippy.toml",
        "cognitive-complexity-threshold = 99\n",
    );
    repo.git_ok(&["add", ".githooks/clippy.toml"]);
    let out = repo.git(&["commit", "-m", "must not weaken policy"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cognitive-complexity-threshold = 15"));
}

#[test]
#[ignore = "local real-commit acceptance; see docs/operations/staged-rust.md"]
fn unrelated_complexity_is_reported_but_staging_its_aliased_source_blocks() {
    let repo = Repo::new();
    repo.stage("mod legacy;\npub fn good() {}\n");
    let out = repo.git(&["commit", "-m", "other file is not staged"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let notes = String::from_utf8_lossy(&out.stderr);
    assert!(notes.contains("non-staged complexity diagnostics") && !notes.contains("0 non-staged"));
    repo.stage("#[path=\"nested/../legacy.rs\"] mod legacy;\n");
    let name = "services/example/src/legacy.rs";
    repo.write(name, &(independent_ifs(15) + "// changed\n"));
    repo.git_ok(&["add", name]);
    let out = repo.git(&["commit", "-m", "staged aliased source must block"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains(name));
}

#[test]
#[ignore = "local real-commit acceptance; see docs/operations/staged-rust.md"]
fn no_clippy_coverage_is_not_a_pass() {
    let repo = Repo::new();
    let name = "services/example/src/orphan.rs";
    repo.write(name, &independent_ifs(15));
    repo.git_ok(&["add", name]);
    let out = repo.git(&["commit", "-m", "uncompiled source must not pass"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("not covered by compiler"));
}
