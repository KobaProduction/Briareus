use super::Site;
use std::{
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

pub(super) const BRANCH: &str = "refs/heads/main";
pub(super) const AUDIT: &str = "refs/resource-controller/audit";
const ZERO: &str = "0000000000000000000000000000000000000000";
pub(super) const INITIAL: &str = concat!(
    "services:\n  provider-chromium:\n    image: owned:fixture\n",
    "    # briareus-resource-controller: v1\n",
    "    cpus: \"1.250\"\n    mem_limit: \"1536m\"\n    pids_limit: 512\n    shm_size: \"128m\"\n",
    "    volumes:\n      - profile:/data\n"
);

pub(super) struct Fixture(TempDir);

impl Fixture {
    pub(super) fn new() -> Self {
        let git = Self(tempfile::tempdir_in("/tmp").unwrap());
        git.output(&["init", "--bare", "--initial-branch=main"], "");
        let base = git.commit(INITIAL, None, "fixture baseline");
        assert!(git.cas(ZERO, ZERO, &base));
        git
    }

    pub(super) fn output(&self, args: &[&str], input: &str) -> String {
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

    pub(super) fn ref_tip(&self, name: &str) -> String {
        self.output(&["rev-parse", "--verify", name], "")
    }

    pub(super) fn commit(&self, document: &str, parent: Option<&str>, audit: &str) -> String {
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

    pub(super) fn cas(&self, previous: &str, audit: &str, wanted: &str) -> bool {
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
