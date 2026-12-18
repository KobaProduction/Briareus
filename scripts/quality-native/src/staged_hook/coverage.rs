//! Use only dep-info files of artifacts Cargo actually reported for this invocation.
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub(super) struct Roots<'a> {
    pub view: &'a Path,
    pub cargo: &'a Path,
}

pub(super) fn locate(roots: Roots<'_>, owner: &Path, name: &Path) -> Result<Option<String>> {
    let mut found = BTreeSet::new();
    for parent in owner.ancestors().take_while(|p| p.starts_with(roots.cargo)) {
        let Ok(real) = parent.join(name).canonicalize() else {
            continue;
        };
        if let Ok(path) = real.strip_prefix(roots.view) {
            found.insert(path.to_str().context("Non-UTF8 staged path")?.to_owned());
        }
    }
    ensure!(found.len() <= 1, "Ambiguous staged dependency: {name:?}");
    Ok(found.pop_first())
}

fn dep_candidates(file: &Path) -> Vec<PathBuf> {
    let Some(stem) = file.file_stem().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    [Some(stem), stem.strip_prefix("lib")]
        .into_iter()
        .flatten()
        .map(|name| file.with_file_name(format!("{name}.d")))
        .collect()
}

fn input_name(rule: &str) -> Option<String> {
    let name = rule.strip_suffix(':')?;
    if !name.ends_with(".rs") {
        return None;
    }
    Some(
        name.replace("\\ ", " ")
            .replace("$$", "$")
            .replace("\\#", "#")
            .replace("\\:", ":")
            .replace("\\\\", "\\"),
    )
}

#[derive(Default)]
pub(super) struct Coverage {
    files: BTreeSet<String>,
    visited: BTreeSet<PathBuf>,
    owner_build: bool,
}

impl Coverage {
    pub(super) fn artifact(
        &mut self,
        roots: Roots<'_>,
        event: &Value,
        staged: &BTreeSet<String>,
    ) -> Result<()> {
        let name = event["manifest_path"]
            .as_str()
            .context("Artifact without manifest")?;
        let manifest = Path::new(name);
        if !manifest.starts_with(roots.view) {
            return Ok(());
        }
        let owner = manifest
            .parent()
            .context("Artifact without package directory")?;
        let source = event["target"]["src_path"]
            .as_str()
            .context("Artifact without source")?;
        if let Some(path) = locate(roots, owner, Path::new(source))? {
            self.files.insert(path);
        }
        self.build_artifact(owner, event, staged)?;
        self.outputs(roots, owner, event)
    }

    fn build_artifact(
        &mut self,
        owner: &Path,
        event: &Value,
        staged: &BTreeSet<String>,
    ) -> Result<()> {
        use super::owner_build;
        if staged.contains(owner_build::SOURCE)
            && event["target"]["kind"] == serde_json::json!(["custom-build"])
        {
            ensure!(!self.owner_build, "Ambiguous owner custom-build artifacts");
            owner_build::verify(owner, event)?;
            self.owner_build = true;
            self.files.insert(owner_build::SOURCE.into());
        }
        Ok(())
    }

    fn outputs(&mut self, roots: Roots<'_>, owner: &Path, event: &Value) -> Result<()> {
        let names = event["filenames"]
            .as_array()
            .context("Artifact without filenames")?;
        for value in names {
            let file = Path::new(value.as_str().context("Invalid artifact filename")?);
            for dep in dep_candidates(file) {
                self.read_deps(roots, owner, dep)?;
            }
        }
        Ok(())
    }

    fn read_deps(&mut self, roots: Roots<'_>, owner: &Path, dep: PathBuf) -> Result<()> {
        if !dep.is_file() || !self.visited.insert(dep.clone()) {
            return Ok(());
        }
        for name in std::fs::read_to_string(dep)?.lines().filter_map(input_name) {
            if let Some(path) = locate(roots, owner, Path::new(&name))? {
                self.files.insert(path);
            }
        }
        Ok(())
    }

    pub(super) fn require(&self, staged: &BTreeSet<String>) -> Result<()> {
        ensure!(
            !staged.contains(super::owner_build::SOURCE) || self.owner_build,
            "Missing primary owner custom-build evidence"
        );
        let absent: Vec<_> = staged.difference(&self.files).collect();
        if !absent.is_empty() {
            bail!("Staged Rust not covered by compiler target/dep-info: {absent:?}");
        }
        Ok(())
    }
}
