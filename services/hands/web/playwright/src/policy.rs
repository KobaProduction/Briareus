//! Preserve the existing profile policy and extension manifest, without
//! silently enabling access when a persisted policy cannot be decoded.
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};
use thiserror::Error;

const STATE_LIMIT: u64 = 1024 * 1024;

#[derive(Debug, Error)]
pub enum PolicyError {
    #[error("invalid browser policy")]
    Invalid,
    #[error("browser policy storage failed")]
    Storage,
    #[error("browser agent access is disabled by operator")]
    AgentDisabled,
    #[error("browser developer access is disabled by operator")]
    DeveloperDisabled,
    #[error("browser page is locked by operator")]
    PageLocked,
}
type Result<T> = std::result::Result<T, PolicyError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ColorScheme {
    System,
    Light,
    #[default]
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TabPolicy {
    pub max_tabs: usize,
    pub idle_close_enabled: bool,
    pub idle_timeout_seconds: u64,
}
impl Default for TabPolicy {
    fn default() -> Self {
        Self {
            max_tabs: 20,
            idle_close_enabled: true,
            idle_timeout_seconds: 300,
        }
    }
}
impl TabPolicy {
    pub fn validate(&self) -> Result<()> {
        if !(1..=100).contains(&self.max_tabs) || !(30..=86400).contains(&self.idle_timeout_seconds)
        {
            return Err(PolicyError::Invalid);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub agent_access_enabled: bool,
    pub developer_access_enabled: bool,
    pub color_scheme: ColorScheme,
    pub blocked_target_ids: BTreeSet<String>,
    pub tab_policy: TabPolicy,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            agent_access_enabled: true,
            developer_access_enabled: false,
            color_scheme: ColorScheme::Dark,
            blocked_target_ids: BTreeSet::new(),
            tab_policy: TabPolicy::default(),
        }
    }
}
impl Policy {
    fn validate(&self) -> Result<()> {
        self.tab_policy.validate()?;
        if self.blocked_target_ids.iter().any(|id| !valid_target(id)) {
            return Err(PolicyError::Invalid);
        }
        Ok(())
    }
    pub fn page_access(&self, id: &str) -> bool {
        !self.blocked_target_ids.contains(id)
    }
    pub fn agent_access(&self, id: &str) -> bool {
        self.agent_access_enabled && self.page_access(id)
    }
    pub fn require_agent(&self, id: &str) -> Result<()> {
        if !self.agent_access_enabled {
            return Err(PolicyError::AgentDisabled);
        }
        if !self.page_access(id) {
            return Err(PolicyError::PageLocked);
        }
        Ok(())
    }
    pub fn require_developer(&self, id: &str) -> Result<()> {
        self.require_agent(id)?;
        if !self.developer_access_enabled {
            return Err(PolicyError::DeveloperDisabled);
        }
        Ok(())
    }
}
fn valid_target(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub struct PolicyStore {
    path: PathBuf,
    policy: Mutex<Policy>,
}

impl PolicyStore {
    pub fn open(profile: &Path) -> Result<Self> {
        if !profile.is_absolute() {
            return Err(PolicyError::Invalid);
        }
        let path = profile.join("koba-browser-policy.json");
        let policy = read_json::<Policy>(&path)?.unwrap_or_default();
        policy.validate()?;
        Ok(Self {
            path,
            policy: Mutex::new(policy),
        })
    }
    pub fn snapshot(&self) -> Result<Policy> {
        self.policy
            .lock()
            .map(|p| p.clone())
            .map_err(|_| PolicyError::Storage)
    }
    /// Persist before publishing. Failed writes leave the active policy intact.
    pub fn update(&self, apply: impl FnOnce(&mut Policy)) -> Result<Policy> {
        let mut policy = self.policy.lock().map_err(|_| PolicyError::Storage)?;
        let mut next = policy.clone();
        apply(&mut next);
        next.validate()?;
        write_json(&self.path, &next)?;
        *policy = next.clone();
        Ok(next)
    }
}

pub(crate) fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_file() => return Err(PolicyError::Storage),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(PolicyError::Storage),
    }
    let file = File::open(path).map_err(|_| PolicyError::Storage)?;
    let mut bytes = Vec::new();
    file.take(STATE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PolicyError::Storage)?;
    if bytes.len() as u64 > STATE_LIMIT {
        return Err(PolicyError::Invalid);
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|_| PolicyError::Invalid)
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().ok_or(PolicyError::Storage)?;
    fs::create_dir_all(parent).map_err(|_| PolicyError::Storage)?;
    let bytes = serde_json::to_vec(value).map_err(|_| PolicyError::Invalid)?;
    if bytes.len() as u64 > STATE_LIMIT {
        return Err(PolicyError::Invalid);
    }
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|_| PolicyError::Storage)?;
    temp.write_all(&bytes).map_err(|_| PolicyError::Storage)?;
    temp.as_file()
        .sync_all()
        .map_err(|_| PolicyError::Storage)?;
    temp.persist(path).map_err(|_| PolicyError::Storage)?;
    Ok(())
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Extension {
    pub id: String,
    pub path: PathBuf,
}
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ExtensionFile {
    extensions: Vec<Extension>,
}

pub struct Extensions {
    path: PathBuf,
    workspace: PathBuf,
    items: Mutex<BTreeMap<String, Extension>>,
}
fn admitted_extension(item: &Extension, workspace: &Path) -> bool {
    !item.id.trim().is_empty()
        && item.path.is_absolute()
        && item.path.starts_with(workspace)
        && item
            .path
            .components()
            .all(|part| !matches!(part, std::path::Component::ParentDir))
        && !item
            .path
            .canonicalize()
            .is_ok_and(|path| !path.starts_with(workspace))
}

fn registered_extensions(file: ExtensionFile, workspace: &Path) -> BTreeMap<String, Extension> {
    file.extensions
        .into_iter()
        .filter(|item| admitted_extension(item, workspace))
        .map(|item| (item.id.clone(), item))
        .collect()
}

fn persist_extensions(path: &Path, items: &BTreeMap<String, Extension>) -> Result<()> {
    write_json(
        path,
        &ExtensionFile {
            extensions: items.values().cloned().collect(),
        },
    )
}

impl Extensions {
    pub fn open(profile: &Path, workspace: &Path) -> Result<Self> {
        let workspace = workspace.canonicalize().map_err(|_| PolicyError::Storage)?;
        let path = profile
            .parent()
            .ok_or(PolicyError::Invalid)?
            .join("dev-extensions.json");
        // Preserve temporarily unavailable directories but never admit
        // a registry entry resolving outside the owned workspace.
        let file = read_json::<ExtensionFile>(&path)?.unwrap_or_default();
        let items = registered_extensions(file, &workspace);
        Ok(Self {
            path,
            workspace,
            items: Mutex::new(items),
        })
    }
    pub fn items(&self) -> Result<Vec<Extension>> {
        Ok(self
            .items
            .lock()
            .map_err(|_| PolicyError::Storage)?
            .values()
            .cloned()
            .collect())
    }
    pub fn record(&self, id: &str, path: &Path) -> Result<()> {
        let id = id.trim();
        let path = path.canonicalize().map_err(|_| PolicyError::Invalid)?;
        if id.is_empty() || !path.is_dir() || !path.starts_with(&self.workspace) {
            return Err(PolicyError::Invalid);
        }
        let mut items = self.items.lock().map_err(|_| PolicyError::Storage)?;
        let mut next = items.clone();
        next.insert(
            id.into(),
            Extension {
                id: id.into(),
                path,
            },
        );
        persist_extensions(&self.path, &next)?;
        *items = next;
        Ok(())
    }
    pub fn remove(&self, id: &str) -> Result<()> {
        let mut items = self.items.lock().map_err(|_| PolicyError::Storage)?;
        if !items.contains_key(id.trim()) {
            return Ok(());
        }
        let mut next = items.clone();
        next.remove(id.trim());
        write_json(
            &self.path,
            &ExtensionFile {
                extensions: next.values().cloned().collect(),
            },
        )?;
        *items = next;
        Ok(())
    }
    pub fn clear(&self) -> Result<()> {
        let mut items = self.items.lock().map_err(|_| PolicyError::Storage)?;
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(PolicyError::Storage),
        }
        items.clear();
        Ok(())
    }
    pub fn load_paths(&self) -> Result<Vec<PathBuf>> {
        Ok(self
            .items()?
            .into_iter()
            .filter_map(|item| {
                let path = item.path.canonicalize().ok()?;
                (path.is_dir() && path.starts_with(&self.workspace)).then_some(path)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn old_policy(root: &Path) -> PolicyStore {
        let path = root.join("koba-browser-policy.json");
        fs::write(&path,r#"{"agent_access_enabled":true,"developer_access_enabled":false,"color_scheme":"light","blocked_target_ids":["A1"],"tab_policy":{"max_tabs":12,"idle_close_enabled":true,"idle_timeout_seconds":120}}"#).unwrap();
        PolicyStore::open(root).unwrap()
    }

    fn extension_fixture() -> (
        tempfile::TempDir,
        Extensions,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        let profile = root.path().join("browser/profile");
        fs::create_dir_all(&workspace).unwrap();
        fs::create_dir_all(&profile).unwrap();
        let valid = workspace.join("extension");
        fs::create_dir(&valid).unwrap();
        let registry = Extensions::open(&profile, &workspace).unwrap();
        (root, registry, workspace, valid)
    }

    #[test]
    fn old_policy_is_loaded_and_failed_updates_do_not_publish() {
        let root = tempfile::tempdir().unwrap();
        let store = old_policy(root.path());
        assert!(matches!(
            store.snapshot().unwrap().require_agent("A1"),
            Err(PolicyError::PageLocked)
        ));
        assert!(matches!(
            store.snapshot().unwrap().require_developer("A2"),
            Err(PolicyError::DeveloperDisabled)
        ));
        assert_eq!(store.snapshot().unwrap().tab_policy.max_tabs, 12);
    }

    #[test]
    fn invalid_policy_change_is_not_published_and_valid_change_persists() {
        let root = tempfile::tempdir().unwrap();
        let store = old_policy(root.path());
        assert!(
            store
                .update(|policy| policy.tab_policy.max_tabs = 101)
                .is_err()
        );
        assert_eq!(store.snapshot().unwrap().tab_policy.max_tabs, 12);
        store
            .update(|policy| policy.agent_access_enabled = false)
            .unwrap();
        assert!(
            !PolicyStore::open(root.path())
                .unwrap()
                .snapshot()
                .unwrap()
                .agent_access_enabled
        );
    }

    #[test]
    fn corrupt_legacy_policy_is_not_silently_repaired() {
        let root = tempfile::tempdir().unwrap();
        old_policy(root.path());
        fs::write(root.path().join("koba-browser-policy.json"), "{invalid").unwrap();
        assert!(PolicyStore::open(root.path()).is_err());
    }
    #[test]
    fn extension_paths_cannot_escape_workspace() {
        let (root, registry, workspace, valid) = extension_fixture();
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        registry.record("good", &valid).unwrap();
        assert!(registry.record("bad", &outside).is_err());
        std::os::unix::fs::symlink(&outside, workspace.join("link")).unwrap();
        assert!(registry.record("bad", &workspace.join("link")).is_err());
        assert_eq!(registry.load_paths().unwrap(), vec![valid]);
    }

    #[test]
    fn extension_remove_is_persistent() {
        let (root, registry, workspace, valid) = extension_fixture();
        registry.record("good", &valid).unwrap();
        registry.remove("good").unwrap();
        let profile = root.path().join("browser/profile");
        assert!(
            Extensions::open(&profile, &workspace)
                .unwrap()
                .items()
                .unwrap()
                .is_empty()
        );
    }
}
