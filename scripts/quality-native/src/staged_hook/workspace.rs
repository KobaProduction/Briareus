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

const EXCLUDED: &str = "[\"src/shared/hand-required/hand-core\",\"src/shared/hand-required/mcp-runtime\",\"src/shared/provider-accounts\",\"src/shared/services/catalog\",\"src/shared/hand-required/service-discovery\",\"src/shared/telemetry\"]";
const PROFILES: &str = "[profile.dev]\ndebug = 0\nincremental = false\n\n[profile.test]\ndebug = 0\nincremental = false\n";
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
        let workspace = Self::create(snapshot, plan, &owner, lock)?;
        let staged = metadata(snapshot, &workspace.manifest.0)?;
        verify_members(&staged, &original, &package)?;
        ensure!(
            graph(&original, &package)? == graph(&staged, &package)?,
            "Owner resolution or activated features drifted"
        );
        workspace.verify()?;
        Ok(workspace)
    }

    fn create(
        snapshot: &Snapshot,
        plan: &Plan,
        owner: &Path,
        original_lock: Vec<u8>,
    ) -> Result<Self> {
        let base = private_parent(snapshot)?;
        let source = std::fs::read_to_string(owner)?;
        let model = workspace_text(&plan.manifest, &source)?;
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

fn graph(data: &Value, shared: &str) -> Result<BTreeSet<String>> {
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

fn graph_edge(entries: &mut BTreeSet<String>, id: &str, shared: &str, dep: &Value) -> Result<()> {
    for kind in dep["dep_kinds"]
        .as_array()
        .context("Missing dependency kinds")?
    {
        if id == shared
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
