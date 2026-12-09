//! Workspace administration, live policy and provider-availability hints.
use crate::{
    jobs::{Jobs, tree_size},
    settings::Policy,
    workspace::project_identifier,
};
use anyhow::{Result, ensure};
use briareus_hand_core::{JsonHttp, ServiceIdentity};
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
pub struct PolicyClient {
    owner: Option<crate::owner_policy::Store>,
    http: Option<JsonHttp>,
    cache: Option<briareus_cache::CacheReader>,
}
impl PolicyClient {
    pub fn new(panel: &str, token: &str) -> Result<Self> {
        Ok(Self {
            owner: None,
            http: Some(JsonHttp::new(
                panel,
                "Authorization",
                &format!("Bearer {token}"),
                true,
                None,
            )?),
            cache: None,
        })
    }
    pub fn local() -> Self {
        Self {
            owner: None,
            http: None,
            cache: None,
        }
    }
    pub fn owned(store: crate::owner_policy::Store) -> Self {
        Self {
            owner: Some(store),
            http: None,
            cache: None,
        }
    }
    pub fn with_cache(mut self, cache: briareus_cache::CacheReader) -> Self {
        self.cache = Some(cache);
        self
    }
    pub async fn current(&self) -> Result<Policy> {
        if let Some(owner) = &self.owner {
            return Ok(owner.read().await?.policy);
        }
        if let Some(cache) = &self.cache
            && let Some(value) = cache.get_json(&["system", "runtime", "terminal"]).await
            && value.is_object()
        {
            // Match the existing V1 typed-cache validation and fallback.
            return Ok(serde_json::from_value::<Policy>(value)
                .ok()
                .and_then(|v| v.validate().ok())
                .unwrap_or_default());
        }
        let Some(client) = &self.http else {
            return Ok(Policy::default());
        };
        let result = client
            .json(
                reqwest::Method::GET,
                &["internal", "runtime-settings", "terminal"],
                &[],
                None,
            )
            .await;
        // Preserve the existing V1 default if the panel is unavailable.
        Ok(result
            .ok()
            .and_then(|v| serde_json::from_value::<Policy>(v).ok())
            .and_then(|v| v.validate().ok())
            .unwrap_or_default())
    }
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
        let (active, inventory) =
            tokio::try_join!(discovery.active_services(), discovery.inventory())?;
        self.provider_set(&active, &inventory, ServiceIdentity::internal_origin)
            .await
    }
    async fn probe(&self, service: &ServiceIdentity, origin: String) -> bool {
        async {
            let mut response = self
                .http
                .get(format!("{origin}/health/discovery"))
                .send()
                .await
                .ok()?;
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
            let health: Health = serde_json::from_slice(&bytes).ok()?;
            Some(
                health.ready
                    && health.service == *service
                    && health.environment == self.environment,
            )
        }
        .await
        .unwrap_or(false)
    }
    async fn provider_set(
        &self,
        active: &BTreeSet<String>,
        inventory: &[ServiceIdentity],
        origin: impl Fn(&ServiceIdentity) -> String,
    ) -> Result<BTreeSet<String>> {
        let catalog = briareus_service_catalog::builtin_services()?;
        let check = |id: &str| {
            let service = catalog.iter().find(|s| s.id == id).cloned();
            let origin = service.as_ref().map(&origin);
            let active = active.contains(id);
            let consistent = service.as_ref().is_some_and(|s| {
                inventory
                    .iter()
                    .find(|i| i.id == s.id)
                    .is_none_or(|i| i == s)
            });
            async move {
                if active
                    && consistent
                    && let (Some(service), Some(origin)) = (service, origin)
                {
                    self.probe(&service, origin).await
                } else {
                    false
                }
            }
        };
        let (github, gitlab) = tokio::join!(check("github"), check("gitlab"));
        let mut result = BTreeSet::new();
        if github {
            result.insert("github".into());
        }
        if gitlab {
            result.insert("gitlab".into());
        }
        Ok(result)
    }
    pub async fn annotate(&self, value: Value) -> Value {
        self.annotate_with(value, || self.providers()).await
    }
    async fn annotate_with<F, Fut>(&self, mut value: Value, providers: F) -> Value
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<BTreeSet<String>>>,
    {
        let failed =
            value["exit_code"].as_i64().is_some_and(|c| c != 0) || value["state"] == "failed";
        if !failed || value["timed_out"] == true {
            return value;
        }
        let output = ["stdout", "stderr", "output"]
            .iter()
            .filter_map(|k| value[*k].as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase();
        if ![
            "fatal: authentication failed",
            "fatal: could not read username",
            "fatal: could not read password",
            "fatal: authentication required",
            "http basic: access denied",
            "permission denied (publickey)",
            "password authentication was removed",
            "invalid username or token",
            "terminal prompts disabled",
        ]
        .iter()
        .any(|marker| output.contains(marker))
        {
            return value;
        }
        let Ok(Ok(providers)) = timeout(Duration::from_secs(2), providers()).await else {
            return value;
        };
        if providers.is_empty() {
            return value;
        }
        let mut hint = json!({
            "reason":"git_authentication_failed",
            "message":"The MCP providers listed below are available on this node. Before asking the user for credentials, check the matching provider account and local Git authorization tool. Service availability does not establish account permissions or that the provider's tool is connected in the calling client's session. For already-authorized repository work, authorize the existing checkout and retry the failed command. Respect account identity and publication restrictions; do not switch accounts, copy tokens into chat, or bypass disabled transport policy.",
            "destination":"Local Git destination MUST be relative to SERVER_MOUNT_PATH: destination='projects/ai-science', NEVER destination='/workspace/projects/ai-science'. Terminal cwd/git -C may be absolute; those are DIFFERENT parameters. Prefer the exact 'path' output from checkout_repository(mode='git'). For an existing checkout, identify its root with git -C <working-directory> rev-parse --show-toplevel and remove the SERVER_MOUNT_PATH prefix. Check the correct account and remote; do not create a new checkout just to repair authorization.",
            "if_authorization_fails":"Report the specific MCP account, policy or permission failure. Do not infer separate filesystems from an empty credential file."
        });
        for provider in providers {
            hint[provider] = json!({"accounts_tool":"accounts","authorize_tool":"authorize_local_git","required_arguments":["account_id","repository","destination"]});
        }
        value["git_auth_hint"] = hint;
        value
    }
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
    pub async fn workspace_delete(&self, id: &str, force: bool) -> Result<Value> {
        let id = project_identifier(id)?;
        let path = self.runtime().cwd(id, "")?;
        let active: Vec<_> = self
            .records()?
            .into_iter()
            .filter(|r| {
                r.workspace_id == id && matches!(r.state.as_str(), "running" | "cancelling")
            })
            .collect();
        crate::rejection::require_request!(force || active.is_empty(), "workspace has active jobs");
        for job in active {
            let status = self.cancel(&job.job_id, 1.0).await?;
            ensure!(
                !matches!(status["state"].as_str(), Some("running" | "cancelling")),
                "workspace still has active jobs"
            );
        }
        let bytes = tree_size(&path)?;
        fs::remove_dir_all(&path)?;
        Ok(
            json!({"workspace_id":id,"deleted":true,"freed_bytes":bytes,"reason":if force{"forced_manual_delete"}else{"manual_delete"}}),
        )
    }
    pub fn terminal_status(&self) -> Result<Value> {
        let runtime = self.runtime();
        let mut disk = runtime.workspace.status()?;
        disk.as_object_mut().unwrap().remove("root");
        let mut jobs = BTreeMap::<String, usize>::new();
        for record in self.records()? {
            *jobs.entry(record.state).or_default() += 1;
        }
        let mut tools = BTreeMap::new();
        for name in [
            "bash", "git", "gh", "ssh", "curl", "wget", "rg", "make", "gcc", "g++", "cmake",
            "ninja", "python", "uv", "picocom", "gdb", "strace", "socat",
        ] {
            let found = std::env::split_paths(&runtime.settings.path)
                .map(|p| p.join(name))
                .find(|p| p.is_file() && access(p, libc::X_OK))
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            tools.insert(name, found);
        }
        let mut ssh = Vec::new();
        if let Ok(entries) = fs::read_dir(runtime.settings.home.join(".ssh")) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.ends_with(".pub") {
                    ssh.push(name);
                }
            }
        }
        ssh.sort();
        // SAFETY: simple process identity queries.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let mut gids = vec![gid];
        // SAFETY: getgroups(0,NULL) queries count; second call fills sized buffer.
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if count > 0 && count <= 65536 {
            let mut list = vec![0; count as usize];
            if unsafe { libc::getgroups(count, list.as_mut_ptr()) } >= 0 {
                gids.extend(list);
            }
        }
        gids.sort_unstable();
        gids.dedup();
        let group_file = fs::read_to_string("/etc/group").unwrap_or_default();
        let groups: Vec<_> = gids
            .into_iter()
            .map(|gid| {
                let name = group_file
                    .lines()
                    .filter_map(|line| {
                        let mut fields = line.split(':');
                        let name = fields.next()?;
                        fields.next()?;
                        let group = fields.next()?.parse::<u32>().ok()?;
                        (group == gid).then_some(name)
                    })
                    .next()
                    .unwrap_or("");
                json!({"gid":gid,"name":name})
            })
            .collect();
        let mut serial = Vec::new();
        for dir in ["/dev", "/dev/serial/by-id"] {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if dir != "/dev" || name.starts_with("ttyUSB") || name.starts_with("ttyACM") {
                        let path = entry.path();
                        serial.push(json!({"path":path,"readable":access(&path,libc::R_OK),"writable":access(&path,libc::W_OK)}));
                    }
                }
            }
        }
        serial.sort_by_key(|v| v["path"].as_str().unwrap_or("").to_owned());
        Ok(
            json!({"resources":resources(),"uid":uid,"gid":gid,"groups":groups,
            "home":runtime.settings.home,"workspace_root":runtime.workspace.root(),"shell":runtime.settings.shell,
            "workspaces":self.workspace_list()?["count"],"jobs":jobs,"disk":disk,"tools":tools,"serial_devices":serial,
            "ssh_public_keys":ssh,"git_configured":runtime.settings.home.join(".gitconfig").is_file()}),
        )
    }
}
fn access(path: &Path, mode: i32) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        .is_ok_and(|p| unsafe { libc::access(p.as_ptr(), mode) == 0 })
}
fn resources() -> Value {
    let root = Path::new("/sys/fs/cgroup");
    let number = |name: &str| {
        fs::read_to_string(root.join(name))
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    let cpu = fs::read_to_string(root.join("cpu.max")).ok().and_then(|v| {
        let mut parts = v.split_whitespace();
        let quota = parts.next()?.parse::<f64>().ok()?;
        let period = parts.next()?.parse::<f64>().ok()?;
        (period > 0.0).then_some(quota / period)
    });
    let zombies = fs::read_dir("/proc")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.bytes().all(|b| b.is_ascii_digit())
                && fs::read_to_string(entry.path().join("stat"))
                    .ok()
                    .and_then(|v| {
                        v.rsplit_once(')')
                            .map(|(_, tail)| tail.split_whitespace().next() == Some("Z"))
                    })
                    .unwrap_or(false)
        })
        .count();
    json!({"available":root.join("cpu.max").exists(),"cpu_cores":cpu,"memory_bytes":number("memory.max"),
        "pids_limit":number("pids.max"),"pids_current":number("pids.current"),"zombie_processes":zombies})
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    #[tokio::test]
    async fn git_guidance_probes_only_live_catalog_providers_and_keeps_output() {
        let catalog = briareus_service_catalog::builtin_services().unwrap();
        let github = catalog.iter().find(|s| s.id == "github").unwrap().clone();
        let gitlab = catalog.iter().find(|s| s.id == "gitlab").unwrap().clone();
        let count = Arc::new(AtomicUsize::new(0));
        let state = Arc::new(MutexFixture::default());
        let app=axum::Router::new()
            .route("/github/health/discovery",axum::routing::get({
                let state=state.clone();let count=count.clone();let github=github.clone();
                move||{let state=state.clone();let count=count.clone();let github=github.clone();async move{
                    count.fetch_add(1,Ordering::Relaxed);
                    axum::Json(json!({"service":github,"environment":"test","ready":state.github.load(Ordering::Relaxed)}))
                }}
            }))
            .route("/gitlab/health/discovery",axum::routing::get({
                let state=state.clone();let count=count.clone();let gitlab=gitlab.clone();
                move||{let state=state.clone();let count=count.clone();let gitlab=gitlab.clone();async move{
                    count.fetch_add(1,Ordering::Relaxed);
                    axum::Json(json!({"service":gitlab,"environment":if state.gitlab.load(Ordering::Relaxed){"test"}else{"wrong"},"ready":true}))
                }}
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let guidance = GitGuidance::new(None, "test".into()).unwrap();
        let origin = |s: &ServiceIdentity| format!("{url}/{}", s.id);
        let inventory = vec![github.clone(), gitlab.clone()];
        let active = BTreeSet::from(["github".into(), "gitlab".into()]);
        let original =
            json!({"exit_code":128,"stderr":"fatal: Authentication failed private-fixture-token"});
        for (g, l) in [(false, false), (true, false), (false, true), (true, true)] {
            state.github.store(g, Ordering::Relaxed);
            state.gitlab.store(l, Ordering::Relaxed);
            let value = guidance
                .annotate_with(original.clone(), || {
                    guidance.provider_set(&active, &inventory, origin)
                })
                .await;
            assert_eq!(value["stderr"], original["stderr"]);
            if !g && !l {
                assert_eq!(value, original);
                continue;
            }
            let hint = &value["git_auth_hint"];
            assert_eq!(hint.get("github").is_some(), g);
            assert_eq!(hint.get("gitlab").is_some(), l);
            assert!(!hint.to_string().contains("private-fixture-token"));
            if g {
                assert_eq!(
                    hint["github"]["required_arguments"],
                    json!(["account_id", "repository", "destination"])
                );
            }
        }
        let count_before = count.load(Ordering::Relaxed);
        for value in [
            json!({"exit_code":0,"stderr":"fatal: Authentication failed"}),
            json!({"exit_code":128,"timed_out":true,"stderr":"fatal: Authentication failed"}),
            json!({"state":"running","output":"fatal: Authentication failed"}),
            json!({"exit_code":1,"stderr":"npm ERR! Authentication failed"}),
        ] {
            assert_eq!(
                guidance
                    .annotate_with(value.clone(), || guidance
                        .provider_set(&active, &inventory, origin))
                    .await,
                value
            );
        }
        assert_eq!(count.load(Ordering::Relaxed), count_before);
        assert!(
            guidance
                .provider_set(&BTreeSet::new(), &inventory, origin)
                .await
                .unwrap()
                .is_empty()
        );
        let mut bad = github.clone();
        bad.group = "unexpected".into();
        let wrong = guidance
            .provider_set(&BTreeSet::from(["github".into()]), &[bad], origin)
            .await
            .unwrap();
        assert!(wrong.is_empty());
        assert_eq!(
            guidance
                .annotate_with(original.clone(), || async {
                    anyhow::bail!("registry unavailable")
                })
                .await,
            original
        );
        server.abort();
    }
    #[derive(Default)]
    struct MutexFixture {
        github: std::sync::atomic::AtomicBool,
        gitlab: std::sync::atomic::AtomicBool,
    }
}
