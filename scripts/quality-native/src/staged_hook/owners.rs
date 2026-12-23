//! Known compiled owners for staged Rust outside an independently locked package.
use super::{owner, snapshot::Snapshot, workspace::Workspace};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const SHARED: &str = "shared/git/Cargo.toml";
const SKILLS: &str = "contracts/skills/Cargo.toml";
const SKILLS_PKG: &str = "briareus-skills-contracts";
const SKILLS_OWNERS: [(&str, &str); 3] = [
    ("services/gateway/Cargo.toml", "briareus-gateway"),
    (
        "services/control-panel/api/Cargo.toml",
        "briareus-control-panel-api",
    ),
    (
        "services/hands/skills-manager/Cargo.toml",
        "briareus-skills-manager",
    ),
];
const SKILLS_SOURCES: [&str; 2] = [
    "contracts/skills/src/lib.rs",
    "contracts/skills/src/operator.rs",
];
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
    if name.starts_with("contracts/skills/") {
        return skills_plans(&primary, name);
    }
    let Some(relative) = name.strip_prefix("shared/git/") else {
        return Ok(vec![Plan::direct(&primary)]);
    };
    git_routes(&primary, name, relative)
}

fn git_routes(primary: &Path, name: &str, relative: &str) -> Result<Vec<Plan>> {
    ensure!(
        primary == Path::new(SHARED),
        "Unexpected shared Git package owner: {name}"
    );
    if matches!(name, REPLAY | super::owner_build::SOURCE) {
        return Ok(PROVIDERS.iter().map(Plan::direct).collect());
    }
    ensure!(
        SOURCES.contains(&relative),
        "No verified locked Clippy owner for staged {name}"
    );
    Ok(provider_plans(primary))
}

fn skills_plans(primary: &Path, name: &str) -> Result<Vec<Plan>> {
    ensure!(
        primary == Path::new(SKILLS) && SKILLS_SOURCES.contains(&name),
        "No verified locked Clippy owner for staged {name}"
    );
    Ok(SKILLS_OWNERS
        .iter()
        .map(|(owner, _)| Plan {
            manifest: (*owner).into(),
            primary: primary.to_owned(),
        })
        .collect())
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
    pub(super) fn skills(&self) -> bool {
        self.primary == Path::new(SKILLS)
    }

    fn skills_host(&self) -> Result<&'static str> {
        SKILLS_OWNERS
            .iter()
            .find(|(path, _)| self.manifest == Path::new(path))
            .map(|(_, name)| *name)
            .context("Undeclared Skills owner")
    }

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
        cmd.arg(workspace.manifest());
        if self.skills() {
            cmd.args([
                "--package",
                self.skills_host()?,
                "--package",
                SKILLS_PKG,
                "--all-features",
            ]);
        } else {
            cmd.args(["--package", "briareus-git", "--all-features"]);
        }
        Ok(Some(workspace))
    }

    pub(super) fn validate(&self, view: &Path, data: &Value) -> Result<String> {
        let bound = package(data, &view.join(&self.primary))?;
        let host = package(data, &view.join(&self.manifest))?;
        self.require_identity(host, bound)?;
        ensure!(
            data["resolve"]["root"] == host["id"],
            "Unexpected owning workspace root"
        );
        ensure!(
            direct_dependency(data, host, bound)?,
            "Provider no longer directly owns the bound package"
        );
        Ok(bound["id"]
            .as_str()
            .context("Missing shared package ID")?
            .to_owned())
    }

    fn require_identity(&self, host: &Value, bound: &Value) -> Result<()> {
        if !self.skills() {
            require_host(host, &self.manifest)?;
            return require_featureless(bound, "briareus-git");
        }
        ensure!(
            host["name"] == self.skills_host()?,
            "Unexpected Skills owner identity"
        );
        let dependencies = bound["dependencies"]
            .as_array()
            .context("Missing Skills dependencies")?;
        ensure!(
            dependencies.iter().all(|dep| dep["kind"] != "dev"),
            "Unverified Skills dev dependency"
        );
        require_featureless(bound, SKILLS_PKG)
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

fn require_featureless(bound: &Value, name: &str) -> Result<()> {
    ensure!(bound["name"] == name, "Unexpected shared package identity");
    ensure!(
        bound["features"].as_object().is_some_and(|f| f.is_empty()),
        "Shared package features changed; no verified all-feature locked plan"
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
    fn skills_sources_require_all_three_exact_locked_owners() {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join(SKILLS);
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(manifest, "").unwrap();
        for path in SKILLS_SOURCES {
            let owners = routes(root.path(), path).unwrap();
            assert_eq!(owners.len(), 3);
            assert!(
                owners
                    .iter()
                    .zip(SKILLS_OWNERS)
                    .all(|(plan, (manifest, package))| {
                        plan.manifest == Path::new(manifest)
                            && plan.skills_host().unwrap() == package
                    })
            );
        }
        assert!(routes(root.path(), "contracts/skills/src/unknown.rs").is_err());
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
