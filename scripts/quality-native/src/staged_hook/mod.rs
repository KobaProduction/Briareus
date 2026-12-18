mod clippy;
mod coverage;
mod owner_build;
mod owners;
mod snapshot;
mod workspace;

use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn text(bytes: &[u8]) -> Result<&str> {
    Ok(std::str::from_utf8(bytes)?.trim_end())
}

fn files(root: &Path) -> Result<Vec<String>> {
    let names = snapshot::git(
        root,
        &[
            "diff",
            "--cached",
            "--no-renames",
            "--diff-filter=ACMT",
            "--name-only",
            "-z",
        ],
    )?;
    names
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .map(|b| Ok(std::str::from_utf8(b)?.to_owned()))
        .collect()
}

fn rust_paths(names: Vec<String>) -> BTreeSet<String> {
    names
        .into_iter()
        .filter(|name| name.ends_with(".rs"))
        .collect()
}

fn owner(root: &Path, name: &str) -> Result<PathBuf> {
    let parent = Path::new(name)
        .parent()
        .context("staged path without parent")?;
    for directory in parent.ancestors() {
        let manifest = directory.join("Cargo.toml");
        if root.join(&manifest).is_file() {
            return Ok(manifest);
        }
    }
    anyhow::bail!("Cannot determine Cargo owner for staged {name}");
}

fn validate_ast(
    root: &Path,
    oid: &str,
    paths: &BTreeSet<String>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut sources = BTreeMap::new();
    for path in paths {
        let bytes = snapshot::git(root, &["cat-file", "blob", &format!("{oid}:{path}")])?;
        briareus_quality::rust_structure::strict::check(path, std::str::from_utf8(&bytes)?)?;
        sources.insert(path.clone(), bytes);
    }
    Ok(sources)
}

fn validate_snapshot(view: &Path, sources: BTreeMap<String, Vec<u8>>) -> Result<()> {
    for (name, expected) in sources {
        let path = view.join(&name);
        ensure!(
            path.symlink_metadata()?.is_file(),
            "Not a regular staged Rust file: {name}"
        );
        ensure!(
            std::fs::read(path)? == expected,
            "Checkout filter changed staged Rust: {name}"
        );
    }
    Ok(())
}

pub fn run(root: &Path) -> Result<()> {
    let oid = text(&snapshot::git(root, &["write-tree"])?)?.to_owned();
    let conf = snapshot::git(
        root,
        &["cat-file", "blob", &format!("{oid}:.githooks/clippy.toml")],
    )?;
    clippy::policy(std::str::from_utf8(&conf)?)?;
    let paths = rust_paths(files(root)?);
    if paths.is_empty() {
        return Ok(());
    }
    let sources = validate_ast(root, &oid, &paths)?;
    let snapshot = snapshot::Snapshot::open(root, &oid)?;
    validate_snapshot(&snapshot.view, sources)?;
    for (plan, sources) in owners::grouped(&snapshot.view, &paths)? {
        clippy::check(&snapshot, &plan, &sources)?;
    }
    snapshot.verify()?;
    finish(root, &oid, paths.len())
}

fn finish(root: &Path, oid: &str, count: usize) -> Result<()> {
    ensure!(
        text(&snapshot::git(root, &["write-tree"])?)? == oid,
        "Git index changed while linting"
    );
    println!("Strict staged Rust passed: {count} files, index {oid}");
    Ok(())
}
