//! Bind this one unconditional shared include to its primary Cargo build-script artifact.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

pub(super) const SOURCE: &str = "shared/git/owner_build.rs";
const INCLUDE: &str = "../../../../shared/git/owner_build.rs";

pub(super) fn verify(owner: &Path, event: &Value) -> Result<()> {
    check_source(owner, event)?;
    let reported = reported_binary(event)?;
    let name = owner
        .file_name()
        .and_then(|n| n.to_str())
        .context("Unknown owner")?;
    let hashed = hashed_binary(reported, name)?;
    same_binary(reported, &hashed)?;
    let rules = regular_text(&hashed.with_extension("d"))?;
    require_rule(&rules, &hashed)
}

fn check_source(owner: &Path, event: &Value) -> Result<()> {
    let script = owner.join("build.rs");
    ensure!(
        event["target"]["src_path"].as_str().map(Path::new) == Some(&script),
        "Wrong owner build script"
    );
    ensure!(
        event["target"]["name"] == "build-script-build",
        "Unexpected custom-build name"
    );
    let wrapper = regular_text(&script)?;
    ensure!(
        wrapper.trim() == format!("include!(\"{INCLUDE}\");"),
        "Expected the unconditional owner build include"
    );
    Ok(())
}

pub(super) fn lock(snapshot: &super::snapshot::Snapshot, manifest: &Path) -> Result<()> {
    let path = snapshot.view.join(manifest);
    let owner = path.parent().context("Missing provider directory")?;
    for source in [&path, &owner.join("Cargo.lock"), &owner.join("build.rs")] {
        ensure!(
            source
                .canonicalize()
                .with_context(|| format!("Missing staged owner input: {source:?}"))?
                == *source
                && source.is_file(),
            "Expected a tracked regular owner input: {source:?}"
        );
    }
    let meta = metadata(snapshot, &path)?;
    ensure!(
        meta["workspace_root"].as_str().map(Path::new) == Some(owner),
        "Clippy would not use this provider lock"
    );
    Ok(())
}

fn metadata(snapshot: &super::snapshot::Snapshot, path: &Path) -> Result<Value> {
    let output = super::clippy::cargo(snapshot)?
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(path)
        .output()?;
    ensure!(
        output.status.success(),
        "Provider lock metadata failed for {path:?}"
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn regular_text(path: &Path) -> Result<String> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Not a regular owner evidence file: {path:?}"
    );
    Ok(fs::read_to_string(path)?)
}

fn reported_binary(event: &Value) -> Result<&Path> {
    let names = event["filenames"]
        .as_array()
        .context("Missing custom-build outputs")?;
    let [item] = names.as_slice() else {
        anyhow::bail!("Expected exactly one custom-build output");
    };
    let path = Path::new(item.as_str().context("Invalid build script path")?);
    ensure!(
        path.file_name().is_some_and(|n| n == "build-script-build"),
        "Unexpected reported custom-build executable"
    );
    let target = std::env::var_os("CARGO_TARGET_DIR").context("No external target")?;
    ensure!(
        path.canonicalize()?.starts_with(fs::canonicalize(target)?),
        "Build artifact outside target directory"
    );
    Ok(path)
}

fn hashed_binary(reported: &Path, owner: &str) -> Result<PathBuf> {
    let directory = reported.parent().context("No build directory")?;
    let name = directory
        .file_name()
        .and_then(|n| n.to_str())
        .context("Unknown build directory")?;
    let prefix = format!("briareus-{owner}-");
    let hash = name
        .strip_prefix(&prefix)
        .context("Wrong owner in artifact path")?;
    ensure!(
        hash.len() == 16 && hash.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid custom-build hash"
    );
    Ok(directory.join(format!("build_script_build-{hash}")))
}

#[cfg(unix)]
fn same_binary(reported: &Path, hashed: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let (a, b) = (reported.symlink_metadata()?, hashed.symlink_metadata()?);
    ensure!(
        a.is_file() && b.is_file(),
        "Expected two regular build artifacts"
    );
    ensure!(
        (a.dev(), a.ino()) == (b.dev(), b.ino()),
        "Custom-build output identity differs"
    );
    Ok(())
}

#[cfg(not(unix))]
fn same_binary(_: &Path, _: &Path) -> Result<()> {
    anyhow::bail!("Cannot verify build-script artifact identity on this platform")
}

fn require_rule(rules: &str, binary: &Path) -> Result<()> {
    let target = format!("{}: ", binary.to_str().context("Non-UTF8 build artifact")?);
    let mut matches = rules.lines().filter_map(|line| line.strip_prefix(&target));
    let inputs = matches
        .next()
        .context("Missing exact custom-build target rule")?;
    ensure!(
        matches.next().is_none(),
        "Duplicate custom-build target rule"
    );
    let mut words = inputs.split_ascii_whitespace();
    ensure!(
        words.clone().any(|w| w == "build.rs") && words.any(|w| w == INCLUDE),
        "Missing owner build script / include pair in dep-info"
    );
    Ok(())
}
