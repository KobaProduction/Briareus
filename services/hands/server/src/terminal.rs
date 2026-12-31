//! Workspace administration, live policy and provider-availability hints.
use crate::{
    jobs::{Jobs, tree_size},
    settings::Policy,
    workspace::project_identifier,
};
use anyhow::{Result, ensure};
use briareus_hand_core::ServiceIdentity;
use briareus_service_discovery_rs::DiscoveryReader;
use chrono::{DateTime, SecondsFormat};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::time::timeout;

#[derive(Clone)]
pub struct OwnerPolicyReader {
    owner: crate::owner_policy::Store,
}
impl OwnerPolicyReader {
    pub fn owned(owner: crate::owner_policy::Store) -> Self {
        Self { owner }
    }
    pub async fn current(&self) -> Result<Policy> {
        Ok(self.owner.read().await?.policy)
    }
}

struct ProviderDiscovery<'a, F> {
    active: &'a BTreeSet<String>,
    inventory: &'a [ServiceIdentity],
    catalog: &'a [ServiceIdentity],
    origin: &'a F,
}

#[derive(Clone)]
pub struct GitGuidance {
    discovery: Option<Arc<DiscoveryReader>>,
    http: reqwest::Client,
    environment: String,
}
#[derive(Deserialize)]
struct Health {
    service: ServiceIdentity,
    environment: String,
    ready: bool,
}
impl GitGuidance {
    pub fn new(discovery: Option<DiscoveryReader>, environment: String) -> Result<Self> {
        Ok(Self {
            discovery: discovery.map(Arc::new),
            environment,
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_millis(750))
                .build()?,
        })
    }
    async fn providers(&self) -> Result<BTreeSet<String>> {
        let Some(discovery) = &self.discovery else {
            return Ok(BTreeSet::new());
        };
        let (active, inventory) = discovery.live_snapshot().await?;
        self.provider_set(&active, &inventory, ServiceIdentity::internal_origin)
            .await
    }
    async fn probe(&self, service: &ServiceIdentity, origin: String) -> bool {
        let response = self
            .http
            .get(format!("{origin}/health/discovery"))
            .send()
            .await;
        let Ok(response) = response else { return false };
        let Some(health) = checked_provider_health(response).await else {
            return false;
        };
        health.ready && health.service == *service && health.environment == self.environment
    }

    fn matches_inventory(
        id: &str,
        inventory: &[ServiceIdentity],
        catalog: &[ServiceIdentity],
    ) -> Option<ServiceIdentity> {
        let service = catalog.iter().find(|candidate| candidate.id == id)?;
        if inventory
            .iter()
            .find(|candidate| candidate.id == id)
            .is_some_and(|candidate| candidate != service)
        {
            return None;
        }
        Some(service.clone())
    }

    async fn provider_ready<F>(&self, id: &str, providers: &ProviderDiscovery<'_, F>) -> bool
    where
        F: Fn(&ServiceIdentity) -> String,
    {
        if !providers.active.contains(id) {
            return false;
        }
        let Some(service) = Self::matches_inventory(id, providers.inventory, providers.catalog)
        else {
            return false;
        };
        self.probe(&service, (providers.origin)(&service)).await
    }

    fn ready_provider_ids(results: [(&'static str, bool); 2]) -> BTreeSet<String> {
        results
            .into_iter()
            .filter_map(|(name, ready)| ready.then_some(name.to_owned()))
            .collect()
    }

    async fn provider_set(
        &self,
        active: &BTreeSet<String>,
        inventory: &[ServiceIdentity],
        origin: impl Fn(&ServiceIdentity) -> String,
    ) -> Result<BTreeSet<String>> {
        let catalog = [
            ServiceIdentity::new("github", "GitHub", "svc")?,
            ServiceIdentity::new("gitlab", "GitLab", "svc")?,
        ];
        let providers = ProviderDiscovery {
            active,
            inventory,
            catalog: &catalog,
            origin: &origin,
        };
        let (github, gitlab) = tokio::join!(
            self.provider_ready("github", &providers),
            self.provider_ready("gitlab", &providers),
        );
        Ok(Self::ready_provider_ids([
            ("github", github),
            ("gitlab", gitlab),
        ]))
    }
    pub async fn annotate(&self, value: Value) -> Value {
        self.annotate_with(value, || self.providers()).await
    }
    async fn annotate_with<F, Fut>(&self, mut value: Value, providers: F) -> Value
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<BTreeSet<String>>>,
    {
        if !failed_git_authentication(&value) {
            return value;
        }
        let Ok(Ok(providers)) = timeout(Duration::from_secs(2), providers()).await else {
            return value;
        };
        if providers.is_empty() {
            return value;
        }
        value["git_auth_hint"] = git_authorization_hint(providers);
        value
    }
}
async fn checked_provider_health(mut response: reqwest::Response) -> Option<Health> {
    if !response.status().is_success() {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > 16384usize.saturating_sub(bytes.len()) {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

const GIT_AUTH_FAILURE_MARKERS: &[&str] = &[
    "fatal: authentication failed",
    "fatal: could not read username",
    "fatal: could not read password",
    "fatal: authentication required",
    "http basic: access denied",
    "permission denied (publickey)",
    "password authentication was removed",
    "invalid username or token",
    "terminal prompts disabled",
];

fn failed_git_authentication(value: &Value) -> bool {
    let failed =
        value["exit_code"].as_i64().is_some_and(|code| code != 0) || value["state"] == "failed";
    if !failed || value["timed_out"] == true {
        return false;
    }
    let output = ["stdout", "stderr", "output"]
        .iter()
        .filter_map(|key| value[*key].as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    GIT_AUTH_FAILURE_MARKERS
        .iter()
        .any(|marker| output.contains(marker))
}

fn git_authorization_hint(providers: BTreeSet<String>) -> Value {
    let mut hint = json!({
            "reason":"git_authentication_failed",
            "message":"The MCP providers listed below are available on this node. Before asking the user for credentials, check the matching provider account and local Git authorization tool. Service availability does not establish account permissions or that the provider's tool is connected in the calling client's session. For already-authorized repository work, authorize the existing checkout and retry the failed command. Respect account identity and publication restrictions; do not switch accounts, copy tokens into chat, or bypass disabled transport policy.",
            "destination":"Local Git destination MUST be relative to SERVER_MOUNT_PATH: destination='projects/ai-science', NEVER destination='/workspace/projects/ai-science'. Terminal cwd/git -C may be absolute; those are DIFFERENT parameters. Prefer the exact 'path' output from checkout_repository(mode='git'). For an existing checkout, identify its root with git -C <working-directory> rev-parse --show-toplevel and remove the SERVER_MOUNT_PATH prefix. Check the correct account and remote; do not create a new checkout just to repair authorization.",
            "if_authorization_fails":"Report the specific MCP account, policy or permission failure. Do not infer separate filesystems from an empty credential file."
    });
    for provider in providers {
        hint[provider] = json!({"accounts_tool":"accounts","authorize_tool":"authorize_local_git",
            "required_arguments":["account_id","repository","destination"]});
    }
    hint
}

fn timestamp(time: SystemTime) -> String {
    DateTime::<chrono::Utc>::from(time).to_rfc3339_opts(SecondsFormat::Micros, false)
}

impl Jobs {
    pub fn workspace_create(&self, id: &str) -> Result<Value> {
        let id = project_identifier(id)?;
        let path = self.runtime().workspace.project_path(id)?;
        let created = !path.exists();
        fs::create_dir_all(&path)?;
        Ok(json!({"workspace_id":id,"path":path,"created":created}))
    }
    pub fn workspace_list(&self) -> Result<Value> {
        let runtime = self.runtime();
        let root = runtime.workspace.resolve("projects", false)?;
        let records = self.records()?;
        let mut items = Vec::new();
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let stat = entry.metadata()?;
            items.push(json!({"workspace_id":name,"path":entry.path(),"modified_at":timestamp(stat.modified()?),
                "active_jobs":records.iter().filter(|r|r.workspace_id==name && matches!(r.state.as_str(),"running"|"cancelling")).count()}));
        }
        items.sort_by_key(|v| v["workspace_id"].as_str().unwrap_or("").to_lowercase());
        Ok(json!({"workspaces":items,"count":items.len()}))
    }
    pub fn workspace_info(&self, id: &str) -> Result<Value> {
        let path = self.runtime().cwd(id, "")?;
        let mut disk = self.runtime().workspace.status()?;
        disk.as_object_mut().unwrap().remove("root");
        let jobs = self
            .records()?
            .iter()
            .filter(|r| r.workspace_id == id)
            .map(|r| self.status(&r.job_id))
            .collect::<Result<Vec<_>>>()?;
        Ok(
            json!({"workspace_id":id,"path":path,"modified_at":timestamp(fs::metadata(&path)?.modified()?),"disk":disk,"jobs":jobs}),
        )
    }
    async fn release_workspace_jobs(&self, id: &str, force: bool) -> Result<()> {
        let active = self
            .records()?
            .into_iter()
            .filter(|record| {
                record.workspace_id == id
                    && matches!(record.state.as_str(), "running" | "cancelling")
            })
            .collect::<Vec<_>>();
        crate::rejection::require_request!(force || active.is_empty(), "workspace has active jobs");
        for job in active {
            let status = self.cancel(&job.job_id, 1.0).await?;
            ensure!(
                !matches!(status["state"].as_str(), Some("running" | "cancelling")),
                "workspace still has active jobs"
            );
        }
        Ok(())
    }

    pub async fn workspace_delete(&self, id: &str, force: bool) -> Result<Value> {
        let id = project_identifier(id)?;
        let path = self.runtime().cwd(id, "")?;
        self.release_workspace_jobs(id, force).await?;
        let bytes = tree_size(&path)?;
        fs::remove_dir_all(&path)?;
        Ok(json!({"workspace_id":id,"deleted":true,"freed_bytes":bytes,
            "reason":if force{"forced_manual_delete"}else{"manual_delete"}}))
    }
    pub fn terminal_status(&self) -> Result<Value> {
        let runtime = self.runtime();
        let mut disk = runtime.workspace.status()?;
        disk.as_object_mut().unwrap().remove("root");
        let jobs = terminal_job_counts(self)?;
        let tools = available_native_tools(&runtime.settings.path);
        let ssh = ssh_public_keys(&runtime.settings.home);
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let groups = current_group_names(gid);
        let serial = serial_devices();
        Ok(json!({
            "resources":resources(), "uid":uid, "gid":gid, "groups":groups,
            "home":runtime.settings.home, "workspace_root":runtime.workspace.root(),
            "shell":runtime.settings.shell, "workspaces":self.workspace_list()?["count"],
            "jobs":jobs, "disk":disk, "tools":tools, "serial_devices":serial,
            "ssh_public_keys":ssh,
            "git_configured":runtime.settings.home.join(".gitconfig").is_file(),
        }))
    }
}
fn terminal_job_counts(jobs: &Jobs) -> Result<BTreeMap<String, usize>> {
    let mut counts = BTreeMap::new();
    for record in jobs.records()? {
        *counts.entry(record.state).or_default() += 1;
    }
    Ok(counts)
}

const NATIVE_STATUS_TOOLS: &[&str] = &[
    "bash", "git", "gh", "ssh", "curl", "wget", "rg", "make", "gcc", "g++", "cmake", "ninja",
    "python", "uv", "picocom", "gdb", "strace", "socat",
];

fn available_native_tools(path: &str) -> BTreeMap<&'static str, String> {
    let mut tools = BTreeMap::new();
    for name in NATIVE_STATUS_TOOLS {
        let found = std::env::split_paths(path)
            .map(|directory| directory.join(name))
            .find(|path| path.is_file() && access(path, libc::X_OK))
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        tools.insert(*name, found);
    }
    tools
}

fn ssh_public_keys(home: &Path) -> Vec<String> {
    let mut keys = Vec::new();
    if let Ok(entries) = fs::read_dir(home.join(".ssh")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".pub") {
                keys.push(name);
            }
        }
    }
    keys.sort();
    keys
}

fn effective_group_ids(gid: u32) -> Vec<u32> {
    let mut ids = vec![gid];
    // SAFETY: count first, then fill a bounded and appropriately sized buffer.
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    if count > 0 && count <= 65536 {
        let mut list = vec![0; count as usize];
        if unsafe { libc::getgroups(count, list.as_mut_ptr()) } >= 0 {
            ids.extend(list);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn group_name(group: u32, group_file: &str) -> &str {
    group_file
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            fields.next()?;
            let gid = fields.next()?.parse::<u32>().ok()?;
            (gid == group).then_some(name)
        })
        .next()
        .unwrap_or("")
}

fn current_group_names(gid: u32) -> Vec<Value> {
    let group_file = fs::read_to_string("/etc/group").unwrap_or_default();
    effective_group_ids(gid)
        .into_iter()
        .map(|gid| json!({"gid":gid,"name":group_name(gid, &group_file)}))
        .collect()
}

fn serial_device_entry(entry: fs::DirEntry, only_ttys: bool) -> Option<Value> {
    let path = entry.path();
    let name = entry.file_name();
    if only_ttys
        && !name.to_string_lossy().starts_with("ttyUSB")
        && !name.to_string_lossy().starts_with("ttyACM")
    {
        return None;
    }
    Some(json!({"path":path,"readable":access(&path,libc::R_OK),
        "writable":access(&path,libc::W_OK)}))
}

fn serial_devices() -> Vec<Value> {
    let mut serial = Vec::new();
    for dir in ["/dev", "/dev/serial/by-id"] {
        if let Ok(entries) = fs::read_dir(dir) {
            serial.extend(
                entries
                    .flatten()
                    .filter_map(|entry| serial_device_entry(entry, dir == "/dev")),
            );
        }
    }
    serial.sort_by_key(|row| row["path"].as_str().unwrap_or("").to_owned());
    serial
}

fn access(path: &Path, mode: i32) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .is_ok_and(|p| unsafe { libc::access(p.as_ptr(), mode) == 0 })
}
fn cgroup_number(name: &str) -> Option<u64> {
    fs::read_to_string(Path::new("/sys/fs/cgroup").join(name))
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
}

fn cgroup_cpu_cores() -> Option<f64> {
    let value = fs::read_to_string("/sys/fs/cgroup/cpu.max").ok()?;
    let mut parts = value.split_whitespace();
    let quota = parts.next()?.parse::<f64>().ok()?;
    let period = parts.next()?.parse::<f64>().ok()?;
    (period > 0.0).then_some(quota / period)
}

fn process_is_zombie(entry: &fs::DirEntry) -> bool {
    let name = entry.file_name().to_string_lossy().into_owned();
    name.bytes().all(|byte| byte.is_ascii_digit())
        && fs::read_to_string(entry.path().join("stat"))
            .ok()
            .and_then(|value| {
                value
                    .rsplit_once(')')
                    .map(|(_, tail)| tail.split_whitespace().next() == Some("Z"))
            })
            .unwrap_or(false)
}

fn zombie_process_count() -> usize {
    fs::read_dir("/proc")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(process_is_zombie)
        .count()
}

fn resources() -> Value {
    json!({
        "available":Path::new("/sys/fs/cgroup/cpu.max").exists(),
        "cpu_cores":cgroup_cpu_cores(),
        "memory_bytes":cgroup_number("memory.max"),
        "pids_limit":cgroup_number("pids.max"),
        "pids_current":cgroup_number("pids.current"),
        "zombie_processes":zombie_process_count(),
    })
}

#[cfg(test)]
#[path = "../test_support/terminal.rs"]
mod tests;
