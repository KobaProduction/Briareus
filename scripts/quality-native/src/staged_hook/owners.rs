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
const GATEWAY: (&str, &str) = ("services/gateway/Cargo.toml", "briareus-gateway");
const PANEL: (&str, &str) = (
    "services/control-panel/api/Cargo.toml",
    "briareus-control-panel-api",
);
const SKILLS_OWNERS: [(&str, &str); 3] = [
    GATEWAY,
    PANEL,
    (
        "services/hands/skills-manager/Cargo.toml",
        "briareus-skills-manager",
    ),
];
const CATALOG: &str = "shared/services/catalog/Cargo.toml";
const CATALOG_PKG: &str = "briareus-service-catalog";
const CATALOG_OWNERS: [(&str, &str); 2] = [GATEWAY, PANEL];
const REPLAY: &str = "shared/git/tests/support/replay.rs";
const PROVIDERS: [&str; 2] = [
    "services/hands/svc/github/Cargo.toml",
    "services/hands/svc/gitlab/Cargo.toml",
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
    // Provider extension contracts are compiled by the account integration
    // suite. The staged coverage check still requires a real rustc dep-info hit.
    if name.starts_with("tests/fixtures/provider-extension/") {
        return Ok(vec![Plan::direct("shared/provider-accounts/Cargo.toml")]);
    }
    let primary = owner(root, name)?;
    if let Some((_, hosts)) = locked_contract(&primary) {
        return contract_plans(&primary, name, hosts);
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
        ["src/", "tests/", "test_support/"]
            .iter()
            .any(|d| relative.starts_with(d)),
        "No verified locked Clippy owner for staged {name}"
    );
    Ok(provider_plans(primary))
}

type Hosts = &'static [(&'static str, &'static str)];

fn locked_contract(path: &Path) -> Option<(&'static str, Hosts)> {
    if path == Path::new(SKILLS) {
        Some((SKILLS_PKG, &SKILLS_OWNERS))
    } else if path == Path::new(CATALOG) {
        Some((CATALOG_PKG, &CATALOG_OWNERS))
    } else {
        None
    }
}

fn contract_plans(primary: &Path, name: &str, hosts: Hosts) -> Result<Vec<Plan>> {
    let source = primary.with_file_name("src");
    ensure!(
        Path::new(name).starts_with(source),
        "No verified locked Clippy owner for staged {name}"
    );
    Ok(hosts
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
    pub(super) fn is_contract(&self) -> bool {
        locked_contract(&self.primary).is_some()
    }

    fn contract_packages(&self) -> Result<(&'static str, &'static str)> {
        let (package, hosts) = locked_contract(&self.primary).context("Unknown contract")?;
        let (_, host) = hosts
            .iter()
            .find(|(path, _)| self.manifest == Path::new(path))
            .context("Undeclared contract owner")?;
        Ok((host, package))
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
        if self.is_contract() {
            let (host, package) = self.contract_packages()?;
            cmd.args(["--package", host, "--package", package, "--all-features"]);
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
        if !self.is_contract() {
            require_host(host, &self.manifest)?;
            return require_featureless(bound, "briareus-git");
        }
        let (consumer, package) = self.contract_packages()?;
        ensure!(
            host["name"] == consumer,
            "Unexpected contract owner identity"
        );
        let dependencies = bound["dependencies"]
            .as_array()
            .context("Missing contract dependencies")?;
        ensure!(
            dependencies.iter().all(|dep| dep["kind"] != "dev"),
            "Unverified contract dev dependency"
        );
        require_featureless(bound, package)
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
        for path in [
            "contracts/skills/src/lib.rs",
            "contracts/skills/src/operator.rs",
        ] {
            let owners = routes(root.path(), path).unwrap();
            assert_eq!(owners.len(), 3);
            for (plan, (manifest, package)) in owners.iter().zip(SKILLS_OWNERS) {
                assert_eq!(plan.manifest, Path::new(manifest));
                assert_eq!(plan.contract_packages().unwrap().0, package);
            }
        }
        assert!(routes(root.path(), "contracts/skills/unknown.rs").is_err());
    }

    #[test]
    fn external_extension_fixture_uses_locked_account_suite() {
        let root = package_layout();
        let routes = routes(root.path(), "tests/fixtures/provider-extension/mod.rs").unwrap();
        assert_eq!(
            routes,
            [Plan::direct("shared/provider-accounts/Cargo.toml")]
        );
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
        for file in [
            "shared/git/src/domain.rs",
            "shared/git/src/local_git.rs",
            "shared/git/src/application.rs",
            "shared/git/test_support/denial.rs",
            "shared/git/tests/support/catalog_provider.rs",
        ] {
            assert_eq!(routes(root.path(), file).unwrap(), expected);
        }
    }

    #[test]
    fn catalog_sources_require_both_real_hosts() {
        let root = tempfile::tempdir().unwrap();
        let manifest = root.path().join(CATALOG);
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(manifest, "").unwrap();
        let bound = routes(root.path(), "shared/services/catalog/src/lib.rs").unwrap();
        assert_eq!(bound.len(), 2);
        for plan in bound {
            assert_eq!(plan.contract_packages().unwrap().1, CATALOG_PKG);
        }
    }

    #[test]
    fn neighboring_shared_git_paths_have_no_implicit_provider_route() {
        let root = package_layout();
        for file in [
            "shared/git/src-other/unreviewed.rs",
            "shared/git/tests-other/support/other.rs",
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
