//! Actual atomic Git ref compare-and-swap in a disposable bare repository.
//! No remote, credentials, Docker or access to the user's repository.
use briareus_control_panel_api::{
    WorkloadLimits,
    chromium_resource_policy::{Site, Source, patch, reviewed_shape},
};
use std::{
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

const BRANCH: &str = "refs/heads/main";
const AUDIT: &str = "refs/resource-controller/audit";
const ZERO: &str = "0000000000000000000000000000000000000000";
const INITIAL: &str = concat!(
    "services:\n  provider-chromium:\n    image: owned:fixture\n",
    "    # briareus-resource-controller: v1\n",
    "    cpus: \"1.250\"\n    mem_limit: \"1536m\"\n    pids_limit: 512\n    shm_size: \"128m\"\n",
    "    volumes:\n      - profile:/data\n"
);

struct Fixture(TempDir);

impl Fixture {
    fn new() -> Self {
        let git = Self(tempfile::tempdir_in("/tmp").unwrap());
        git.output(&["init", "--bare", "--initial-branch=main"], "");
        let base = git.commit(INITIAL, None, "fixture baseline");
        assert!(git.cas(ZERO, ZERO, &base));
        git
    }

    fn output(&self, args: &[&str], input: &str) -> String {
        let result = run(self.0.path(), args, input);
        assert!(
            result.status.success(),
            "Fixture Git failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    fn ref_tip(&self, name: &str) -> String {
        self.output(&["rev-parse", "--verify", name], "")
    }

    fn commit(&self, document: &str, parent: Option<&str>, audit: &str) -> String {
        let tree = self.tree(document);
        let mut args = vec!["commit-tree", &tree, "-m", audit];
        if let Some(parent) = parent {
            args.extend(["-p", parent]);
        }
        self.output(&args, "")
    }

    fn tree(&self, document: &str) -> String {
        let blob = self.output(&["hash-object", "-w", "--stdin"], document);
        let path = Site::Tambov.path();
        let (directories, name) = path.rsplit_once('/').unwrap();
        let entry = format!("100644 blob {blob}\t{name}\n");
        let mut tree = self.output(&["mktree"], &entry);
        for dir in directories.rsplit('/') {
            let item = format!("040000 tree {tree}\t{dir}\n");
            tree = self.output(&["mktree"], &item);
        }
        tree
    }

    fn cas(&self, previous: &str, audit: &str, wanted: &str) -> bool {
        let cmds = format!(
            "start\nupdate {BRANCH} {wanted} {previous}\nupdate {AUDIT} {wanted} {audit}\nprepare\ncommit\n"
        );
        run(self.0.path(), &["update-ref", "--stdin"], &cmds)
            .status
            .success()
    }
}

fn command(path: &Path) -> Command {
    let mut child = Command::new("git");
    child
        .current_dir(path)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    child
}

fn run(path: &Path, args: &[&str], input: &str) -> Output {
    let mut child = command(path).args(args).spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn initial_limits() -> WorkloadLimits {
    WorkloadLimits {
        cpu_millicores: 1250,
        memory_mib: 1536,
        pids_limit: 512,
        shm_mib: 128,
    }
}
fn candidate(mem: u32) -> String {
    let old = initial_limits();
    let signed = Source {
        site: Site::Tambov,
        approved_shape: reviewed_shape(INITIAL, &old).unwrap(),
        current: old.clone(),
    };
    patch(
        &signed,
        INITIAL,
        &WorkloadLimits {
            memory_mib: mem,
            ..old
        },
    )
    .unwrap()
}

fn race(git: &Fixture, previous: &str, left: &str, right: &str) -> (bool, bool) {
    let gate = std::sync::Barrier::new(2);
    std::thread::scope(|t| {
        let run = |candidate: &str| {
            gate.wait();
            git.cas(previous, previous, candidate)
        };
        let one = t.spawn(move || run(left));
        let two = run(right);
        (one.join().unwrap(), two)
    })
}

#[test]
fn actual_git_atomic_cas_writes_exact_recipe_and_audit_once() {
    let git = Fixture::new();
    let base = git.ref_tip(BRANCH);
    let left = git.commit(
        &candidate(2048),
        Some(&base),
        "node=tambov actor=fixture revision=2 nonce=left",
    );
    let right = git.commit(
        &candidate(4096),
        Some(&base),
        "node=tambov actor=fixture revision=3 nonce=right",
    );
    let (a, b) = race(&git, &base, &left, &right);
    assert_ne!(a, b);
    let accepted = if a { &left } else { &right };
    verify_persisted(&git, accepted, if a { 2048 } else { 4096 });
    verify_atomic_failure(&git, accepted, &base);
}

fn verify_persisted(git: &Fixture, accepted: &str, requested: u32) {
    assert_eq!(git.ref_tip(BRANCH), accepted);
    assert_eq!(git.ref_tip(AUDIT), accepted);
    let spec = format!("{BRANCH}:{}", Site::Tambov.path());
    assert_eq!(
        git.output(&["show", &spec], ""),
        candidate(requested).trim_end()
    );
}

fn verify_atomic_failure(git: &Fixture, head: &str, stale: &str) {
    let replay = git.commit(&candidate(8192), Some(head), "fixture stale audit update");
    assert!(!git.cas(head, stale, &replay));
    // A stale audit reference must leave the branch unchanged, even though its own CAS matched.
    assert_eq!(git.ref_tip(BRANCH), head);
    assert_eq!(git.ref_tip(AUDIT), head);
}
