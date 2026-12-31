//! Disposable Cargo workspace metadata adjacent to (never inside) the staged checkout.
#[cfg(test)]
mod contract;
use super::{clippy, owners::Plan, snapshot::Snapshot};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

const EXCLUDED: &str = "[\"src/shared/hand-required/hand-core\",\"src/shared/hand-required/mcp-runtime\",\"src/shared/provider-accounts\",\"src/shared/hand-required/service-discovery\",\"src/shared/telemetry\",\"src/shared/contracts/guidance\"]";
const PROFILES: &str = "[profile.dev]\ndebug = 0\nincremental = false\n\n[profile.test]\ndebug = 0\nincremental = false\n";
const CONTRACT_PROFILES: &str = "[profile.dev]\ndebug = 0\nincremental = false\n\n[profile.test]\ndebug = 0\nincremental = false\n\n[profile.release]\nstrip = true\nlto = \"thin\"\ncodegen-units = 8\npanic = \"abort\"\n";
const META: [&str; 5] = [
    "metadata",
    "--frozen",
    "--all-features",
    "--format-version=1",
    "--manifest-path",
];

pub(super) struct Workspace {
    manifest: PrivateFile,
    lock: PrivateFile,
    original_lock: Vec<u8>,
}

struct PrivateFile(PathBuf);

impl PrivateFile {
    fn new(path: PathBuf, data: &[u8]) -> Result<Self> {
        let mut file: File = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)?;
        let owned = Self(path);
        file.write_all(data)?;
        Ok(owned)
    }
}

impl Drop for PrivateFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn workspace_text(owner: &Path, source: &str) -> Result<String> {
    let dir = owner
        .parent()
        .context("Missing owner directory")?
        .to_str()
        .context("Invalid owner path")?;
    let profiles = match source.find("[profile.") {
        None => "",
        Some(i) if source[i..].trim() == PROFILES.trim() => PROFILES,
        _ => anyhow::bail!("Unverified Cargo profile in locked owner"),
    };
    Ok(format!(
        "[workspace]\nresolver = '3'\nmembers = ['src/shared/git','src/{dir}']\nexclude = {EXCLUDED}\n{profiles}"
    ))
}

fn contract_workspace(view: &Path, plan: &Plan, source: &str, data: &Value) -> Result<String> {
    let profiles = source
        .find("[profile.")
        .context("Missing contract owner Cargo profiles")?;
    ensure!(
        source[profiles..].trim() == CONTRACT_PROFILES.trim(),
        "Unverified contract owner profiles"
    );
    let primary = workspace_dir(&plan.primary)?;
    let owner = workspace_dir(&plan.manifest)?;
    let excluded = contract_exclusions(view, plan, data)?;
    Ok(format!(
        "[workspace]\nresolver = '3'\nmembers = {members}\nexclude = {excluded}\n{CONTRACT_PROFILES}",
        members = serde_json::to_string(&[primary, owner])?,
    ))
}

fn workspace_dir(manifest: &Path) -> Result<String> {
    let dir = manifest
        .parent()
        .context("Missing local package directory")?;
    Ok(Path::new("src")
        .join(dir)
        .to_str()
        .context("Non-UTF8 package directory")?
        .to_owned())
}

fn contract_exclusions(view: &Path, plan: &Plan, data: &Value) -> Result<String> {
    let packages = data["packages"]
        .as_array()
        .context("Missing contract owner packages")?;
    let mut paths = BTreeSet::new();
    for package in packages.iter().filter(|pkg| pkg["source"].is_null()) {
        let relative = local_manifest(view, package)?;
        if relative != plan.primary && relative != plan.manifest {
            paths.insert(workspace_dir(relative)?);
        }
    }
    Ok(serde_json::to_string(&paths)?)
}

fn local_manifest<'a>(view: &Path, package: &'a Value) -> Result<&'a Path> {
    let path = package["manifest_path"]
        .as_str()
        .context("Missing local manifest")?;
    Path::new(path)
        .strip_prefix(view)
        .context("Local dependency outside the snapshot")
}

pub(super) fn metadata(snapshot: &Snapshot, source: &Path) -> Result<Value> {
    let output = clippy::cargo(snapshot)?.args(META).arg(source).output()?;
    ensure!(
        output.status.success(),
        "Locked provider metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

impl Workspace {
    pub(super) fn open(snapshot: &Snapshot, plan: &Plan) -> Result<Self> {
        let owner = snapshot.view.join(&plan.manifest);
        let lock = read_lock(&owner)?;
        let original = metadata(snapshot, &owner)?;
        let package = plan.validate(&snapshot.view, &original)?;
        let workspace = Self::create(snapshot, plan, &original, lock)?;
        let staged = metadata(snapshot, &workspace.manifest.0)?;
        verify_members(&staged, &original, &package)?;
        let git_exception = (!plan.is_contract()).then_some(package.as_str());
        ensure!(
            graph_with_exception(&original, git_exception)?
                == graph_with_exception(&staged, git_exception)?,
            "Owner resolution or activated features drifted"
        );
        workspace.verify()?;
        Ok(workspace)
    }

    fn create(
        snapshot: &Snapshot,
        plan: &Plan,
        original: &Value,
        original_lock: Vec<u8>,
    ) -> Result<Self> {
        let base = private_parent(snapshot)?;
        let source = std::fs::read_to_string(snapshot.view.join(&plan.manifest))?;
        let model = if plan.is_contract() {
            contract_workspace(&snapshot.view, plan, &source, original)?
        } else {
            workspace_text(&plan.manifest, &source)?
        };
        let manifest = PrivateFile::new(base.join("Cargo.toml"), model.as_bytes())?;
        let lock = PrivateFile::new(base.join("Cargo.lock"), &original_lock)?;
        Ok(Self {
            manifest,
            lock,
            original_lock,
        })
    }

    pub(super) fn finish(self) -> Result<()> {
        self.verify()?;
        let manifest = self.manifest.0.clone();
        let lock = self.lock.0.clone();
        drop(self);
        ensure!(
            !manifest.try_exists()? && !lock.try_exists()?,
            "Failed to remove private Cargo workspace metadata"
        );
        Ok(())
    }

    pub(super) fn manifest(&self) -> &Path {
        &self.manifest.0
    }

    pub(super) fn verify(&self) -> Result<()> {
        ensure!(
            std::fs::read(&self.lock.0)? == self.original_lock,
            "Owner lock content changed"
        );
        Ok(())
    }
}

fn read_lock(owner: &Path) -> Result<Vec<u8>> {
    let file = owner.with_file_name("Cargo.lock");
    ensure!(
        file.symlink_metadata()
            .with_context(|| format!("Missing tracked provider lock: {file:?}"))?
            .is_file(),
        "Expected a regular staged provider lock: {file:?}"
    );
    Ok(std::fs::read(file)?)
}

fn private_parent(snapshot: &Snapshot) -> Result<&Path> {
    ensure!(
        snapshot.view.file_name().is_some_and(|name| name == "src"),
        "Unexpected snapshot layout"
    );
    snapshot
        .view
        .parent()
        .context("Missing private snapshot parent")
}

fn verify_members(after: &Value, before: &Value, shared: &str) -> Result<()> {
    let root = before["resolve"]["root"]
        .as_str()
        .context("Missing real provider root")?;
    let members: BTreeSet<_> = after["workspace_members"]
        .as_array()
        .context("Missing workspace members")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    ensure!(
        members == BTreeSet::from([root, shared]),
        "Unexpected temporary workspace membership"
    );
    Ok(())
}

#[cfg(test)]
fn graph(data: &Value, shared: &str) -> Result<BTreeSet<String>> {
    graph_with_exception(data, Some(shared))
}

fn graph_with_exception(data: &Value, shared: Option<&str>) -> Result<BTreeSet<String>> {
    let mut entries = BTreeSet::new();
    for node in data["resolve"]["nodes"]
        .as_array()
        .context("Missing locked nodes")?
    {
        let id = node["id"].as_str().context("Invalid node identity")?;
        entries.insert(serde_json::to_string(&(id, &node["features"]))?);
        for dependency in node["deps"]
            .as_array()
            .context("Missing resolved dependencies")?
        {
            graph_edge(&mut entries, id, shared, dependency)?;
        }
    }
    Ok(entries)
}

fn graph_edge(
    entries: &mut BTreeSet<String>,
    id: &str,
    shared: Option<&str>,
    dep: &Value,
) -> Result<()> {
    for kind in dep["dep_kinds"]
        .as_array()
        .context("Missing dependency kinds")?
    {
        if Some(id) == shared
            && kind["kind"] == "dev"
            && matches!(dep["name"].as_str(), Some("rmcp" | "tokio"))
        {
            continue;
        }
        entries.insert(serde_json::to_string(&(
            id,
            &dep["name"],
            &dep["pkg"],
            kind,
        ))?);
    }
    Ok(())
}

#[cfg(test)]
mod contract_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn contract_resolution_does_not_ignore_git_dev_edges() {
        let without = json!({"resolve": {"nodes": [{"id": "shared", "features": [], "deps": []}]}});
        let with = json!({"resolve": {"nodes": [{"id": "shared", "features": [], "deps": [{
            "name": "tokio", "pkg": "dep", "dep_kinds": [{"kind": "dev"}]
        }]}]}});
        assert_ne!(
            graph_with_exception(&without, None).unwrap(),
            graph_with_exception(&with, None).unwrap()
        );
        assert_eq!(
            graph(&without, "shared").unwrap(),
            graph(&with, "shared").unwrap()
        );
    }
}
