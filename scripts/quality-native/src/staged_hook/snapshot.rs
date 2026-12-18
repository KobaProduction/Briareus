use anyhow::{Context, Result, ensure};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub struct Snapshot {
    pub view: PathBuf,
    gitdir: PathBuf,
    _lock: File,
}

fn checked(result: Output) -> Result<Vec<u8>> {
    ensure!(
        result.status.success(),
        "Git failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(result.stdout)
}

pub fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    checked(Command::new("git").current_dir(root).args(args).output()?)
}

fn lock(dir: &Path) -> Result<File> {
    std::fs::create_dir_all(dir)?;
    let handle = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))?;
    handle
        .lock()
        .context("Lock the per-worktree staged lint cache")?;
    Ok(handle)
}

fn shadow(gitdir: &Path, base: &Path) -> Command {
    let view = base.join("src");
    let mut command = Command::new("git");
    command
        .current_dir(&view)
        .env("GIT_DIR", gitdir)
        .env("GIT_WORK_TREE", view);
    command.env("GIT_INDEX_FILE", base.join("index"));
    command
}

fn verify_clean(gitdir: &Path, base: &Path) -> Result<()> {
    checked(
        shadow(gitdir, base)
            .args(["diff-files", "--quiet"])
            .output()?,
    )?;
    let others = checked(
        shadow(gitdir, base)
            .args(["ls-files", "--others", "-z"])
            .output()?,
    )?;
    ensure!(
        others.is_empty(),
        "Unexpected files in generated staged lint snapshot: {}",
        base.display()
    );
    Ok(())
}

fn checkout(gitdir: &Path, base: &Path, oid: &str) -> Result<()> {
    checked(
        shadow(gitdir, base)
            .args(["read-tree", "--reset", "-u", "--no-sparse-checkout", oid])
            .output()?,
    )?;
    Ok(())
}

impl Snapshot {
    pub fn verify(&self) -> Result<()> {
        verify_clean(
            &self.gitdir,
            self.view
                .parent()
                .context("Invalid private staged snapshot")?,
        )
    }

    pub fn open(root: &Path, oid: &str) -> Result<Self> {
        let gitdir = PathBuf::from(super::text(&git(
            root,
            &["rev-parse", "--absolute-git-dir"],
        )?)?);
        let base = gitdir.join("briareus-staged-v1");
        let lock = lock(&base)?;
        let view = base.join("src");
        std::fs::create_dir_all(&view)?;
        verify_clean(&gitdir, &base)?;
        checkout(&gitdir, &base, oid)?;
        Ok(Self {
            view,
            gitdir,
            _lock: lock,
        })
    }
}
