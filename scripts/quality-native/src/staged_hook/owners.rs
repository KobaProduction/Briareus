//! Known compiled owners for staged Rust outside an independently locked package.
use super::{owner, snapshot::Snapshot, workspace::Workspace};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const SHARED: &str = "shared/git/Cargo.toml";
const REPLAY: &str = "shared/git/tests/support/replay.rs";
const PROVIDERS: [&str; 2] = [
    "services/hands/svc/github/Cargo.toml",
    "services/hands/svc/gitlab/Cargo.toml",
];
const SOURCES: [&str; 12] = [
    "src/accounts.rs",
    "src/ci.rs",
    "src/collaboration.rs",
    "src/domain.rs",
    "src/local_git.rs",
    "src/mcp.rs",
    "src/mutation.rs",
    "src/provision.rs",
    "src/review.rs",
    "src/runtime.rs",
    "src/workflow.rs",
    "tests/mcp_contract.rs",
];

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Plan {
    pub manifest: PathBuf,
    pub primary: PathBuf,
}

pub(super) fn grouped(
    root: &Path,
    files: &BTreeSet<String>,
) -> Result<BTreeMap<Plan, BTreeSet<String>>> {
    let mut grouped: BTreeMap<Plan, BTreeSet<String>> = BTreeMap::new();
    for name in files {
        for plan in routes(root, name)? {
            grouped.entry(plan).or_default().insert(name.clone());
        }
    }
    Ok(grouped)
}

fn routes(root: &Path, name: &str) -> Result<Vec<Plan>> {
    let primary = owner(root, name)?;
    let Some(relative) = name.strip_prefix("shared/git/") else {
        return Ok(vec![Plan::direct(&primary)]);
    };
    ensure!(
        primary == Path::new(SHARED),
        "Unexpected shared Git package owner: {name}"
    );
    if matches!(name, REPLAY | super::owner_build::SOURCE) {
        return Ok(PROVIDERS.iter().map(|p| Plan::direct(p)).collect());
    }
    ensure!(
        SOURCES.contains(&relative),
        "No verified locked Clippy owner for staged {name}"
    );
    Ok(provider_plans(&primary))
}

fn provider_plans(primary: &Path) -> Vec<Plan> {
    PROVIDERS
        .iter()
        .map(|p| Plan {
            manifest: (*p).into(),
            primary: primary.to_owned(),
        })
        .collect()
}

impl Plan {
    fn direct(path: impl AsRef<Path>) -> Self {
        let manifest = path.as_ref().to_owned();
        Self {
            primary: manifest.clone(),
            manifest,
        }
    }

    pub(super) fn roots<'a>(&self, view: &'a Path) -> Result<super::coverage::Roots<'a>> {
        let cargo = if self.primary == self.manifest {
            view
        } else {
            view.parent().context("Missing virtual workspace root")?
        };
        Ok(super::coverage::Roots { view, cargo })
    }

    pub fn configure(&self, snapshot: &Snapshot, cmd: &mut Command) -> Result<Option<Workspace>> {
        if self.manifest == self.primary {
            cmd.arg(&self.manifest).arg("--all-features");
            return Ok(None);
        }
        let workspace = Workspace::open(snapshot, self)?;
        cmd.arg(workspace.manifest())
            .args(["--package", "briareus-git", "--all-features"]);
        Ok(Some(workspace))
    }

    pub(super) fn validate(&self, view: &Path, data: &Value) -> Result<String> {
        let bound = package(data, &view.join(&self.primary))?;
        let host = package(data, &view.join(&self.manifest))?;
        require_host(host, &self.manifest)?;
        require_featureless(bound)?;
        ensure!(
            data["resolve"]["root"] == host["id"],
            "Unexpected owning workspace root"
        );
        ensure!(
            direct_dependency(data, host, bound)?,
            "Provider no longer directly owns briareus-git"
        );
        Ok(bound["id"]
            .as_str()
            .context("Missing shared package ID")?
            .to_owned())
    }
}

fn require_host(host: &Value, manifest: &Path) -> Result<()> {
    let name = manifest
        .parent()
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .context("Invalid provider name")?;
    ensure!(
        host["name"].as_str() == Some(format!("briareus-{name}").as_str()),
        "Unexpected owning provider package identity"
    );
    Ok(())
}

fn require_featureless(bound: &Value) -> Result<()> {
    ensure!(
        bound["name"] == "briareus-git",
        "Unexpected shared Git package identity"
    );
    ensure!(
        bound["features"].as_object().is_some_and(|f| f.is_empty()),
        "Shared Git features changed; no verified all-feature locked plan"
    );
    Ok(())
}

fn package<'a>(data: &'a Value, path: &Path) -> Result<&'a Value> {
    let name = path.to_str().context("Non-UTF8 expected manifest")?;
    data["packages"]
        .as_array()
        .context("Missing locked packages")?
        .iter()
        .find(|item| item["manifest_path"] == name)
        .context("Expected package missing from provider lock graph")
}

fn direct_dependency(data: &Value, host: &Value, bound: &Value) -> Result<bool> {
    let node = data["resolve"]["nodes"]
        .as_array()
        .context("Missing dependency nodes")?
        .iter()
        .find(|n| n["id"] == host["id"])
        .context("Missing owner resolve node")?;
    let deps = node["deps"]
        .as_array()
        .context("Missing owner dependency list")?;
    Ok(deps
        .iter()
        .any(|d| d["pkg"] == bound["id"] && normal_dependency(d)))
}

fn normal_dependency(edge: &Value) -> bool {
    edge["dep_kinds"].as_array().is_some_and(|kinds| {
        kinds
            .iter()
            .any(|k| k.get("kind").is_some_and(Value::is_null))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn package_layout() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join(SHARED);
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(manifest, "").unwrap();
        root
    }

    #[test]
    fn replay_uses_both_primary_provider_test_targets() {
        let root = package_layout();
        let plans = routes(root.path(), REPLAY).unwrap();
        assert_eq!(plans, PROVIDERS.map(Plan::direct));
    }

    #[test]
    fn shared_domain_and_local_git_use_both_locked_shared_package_checks() {
        let root = package_layout();
        let expected = provider_plans(Path::new(SHARED));
        for file in ["shared/git/src/domain.rs", "shared/git/src/local_git.rs"] {
            assert_eq!(routes(root.path(), file).unwrap(), expected);
        }
    }

    #[test]
    fn neighboring_shared_git_paths_have_no_implicit_provider_route() {
        let root = package_layout();
        for file in [
            "shared/git/src/unreviewed.rs",
            "shared/git/tests/support/other.rs",
        ] {
            let error = routes(root.path(), file).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("No verified locked Clippy owner")
            );
        }
    }
}
