//! Native browser owner. It shares the existing Chromium process and profile,
//! and does not create another container or browser context.
mod site_cookies;
use crate::{
    cdp::{Cdp, CdpError},
    control::{BrowserControlState, Control, ControlError},
    download::{Completed, DownloadError, DownloadWorker, Downloads},
    files::{FileError, Workspace},
    launch,
    lifecycle::{Lifecycle, LifecycleError},
    page::{PageConnection, PageError, PageSession},
    policy::{ColorScheme, Extensions, Policy, PolicyError, PolicyStore, TabPolicy},
    settings::Settings,
    tabs::{Activity, CloseLease, ClosedTab, IDLE_TARGET_URL, TabError, Tabs, TargetInfo},
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
pub(crate) use site_cookies::SiteRequest;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::sync::{Mutex, OnceCell};
use url::Url;

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),
    #[error(transparent)]
    Control(#[from] ControlError),
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error(transparent)]
    Tab(#[from] TabError),
    #[error(transparent)]
    Page(#[from] PageError),
    #[error(transparent)]
    File(#[from] FileError),
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error("browser URL must be absolute http(s) or an allowed Chromium settings page")]
    Url,
    #[error("Chromium developer-mode synchronization failed")]
    DeveloperSync,
    #[error("no recently closed browser tab")]
    NoClosedTab,
    #[error("browser profile reset failed")]
    ProfileReset,
    #[error("invalid browser response")]
    Protocol,
    #[error("browser operation worker stopped")]
    Worker,
    /// Snapshot stage is a fixed code label. The original source is preserved
    /// so the caller still receives the precise failure without page content.
    #[error("{source}")]
    Snapshot {
        stage: &'static str,
        #[source]
        source: Box<BrowserError>,
    },
}

fn snapshot_caller_rejection(error: &BrowserError) -> bool {
    matches!(
        error,
        BrowserError::Policy(
            PolicyError::AgentDisabled
                | PolicyError::DeveloperDisabled
                | PolicyError::PageLocked
                | PolicyError::Invalid
        ) | BrowserError::Tab(
            TabError::Missing
                | TabError::Closing
                | TabError::Limit(_)
                | TabError::Label
                | TabError::Operator
        ) | BrowserError::Page(PageError::Input | PageError::StaleRef | PageError::Overlay)
    )
}

fn cdp_failure_category(error: &CdpError) -> &'static str {
    match error {
        CdpError::Deadline => "cdp_deadline",
        CdpError::Disconnected => "cdp_disconnected",
        CdpError::Rejected(_) => "cdp_rejected",
        _ => "cdp_protocol",
    }
}

fn page_failure_category(error: &PageError) -> &'static str {
    match error {
        PageError::Cdp(error) => cdp_failure_category(error),
        PageError::Evaluation => "javascript_exception",
        PageError::Protocol => "invalid_result",
        PageError::LoadTimeout => "load_deadline",
        PageError::EventLoss => "event_loss",
        PageError::Worker => "worker_stopped",
        PageError::Navigation(_) => "navigation",
        PageError::StaleRef | PageError::Overlay | PageError::Input => "caller_state",
    }
}

impl BrowserError {
    fn at_snapshot_stage(self, stage: &'static str) -> Self {
        // Caller-state denials retain their original expected/rejection mapping.
        if snapshot_caller_rejection(&self) {
            return self;
        }
        Self::Snapshot {
            stage,
            source: Box::new(self),
        }
    }

    /// Safe, fixed, bounded failure taxonomy; never serialize error messages.
    pub fn failure_category(&self) -> &'static str {
        match self {
            Self::Snapshot { source, .. } => source.failure_category(),
            Self::Cdp(error) => cdp_failure_category(error),
            Self::Page(error) => page_failure_category(error),
            Self::Protocol => "invalid_result",
            Self::Worker => "worker_stopped",
            Self::Lifecycle(_) => "browser_lifecycle",
            Self::Control(_) => "browser_control",
            Self::Policy(_) => "policy",
            Self::Tab(_) => "target_state",
            Self::File(_) | Self::Download(_) => "workspace",
            Self::Url => "invalid_url",
            Self::DeveloperSync => "developer_sync",
            Self::NoClosedTab => "missing_history",
            Self::ProfileReset => "profile_reset",
        }
    }
}
type Result<T> = std::result::Result<T, BrowserError>;

#[derive(Default)]
struct DeveloperState {
    connection: Option<Cdp>,
    count: usize,
    error: String,
}

// A stalled renderer may delay only its own attachment, never the global
// inventory mutex or another operator's selected target.
struct PageSlot {
    client: Cdp,
    connection: OnceCell<Arc<PageConnection>>,
    gone: AtomicBool,
}
impl PageSlot {
    fn new(client: Cdp) -> Self {
        Self {
            client,
            connection: OnceCell::new(),
            gone: AtomicBool::new(false),
        }
    }
    fn target_closed(&self) {
        self.gone.store(true, Ordering::Release);
        if let Some(connection) = self.connection.get() {
            connection.target_closed();
        }
    }
}

struct Inner {
    settings: Settings,
    workspace: Workspace,
    downloads: Mutex<Option<DownloadWorker>>,
    lifecycle: Lifecycle,
    policy: PolicyStore,
    extensions: Extensions,
    tabs: Tabs,
    inventory: Mutex<()>,
    tab_changes: Mutex<()>,
    sessions: Mutex<BTreeMap<String, Arc<PageSlot>>>,
    cookie_worker: std::sync::Once,
    cookie_timers: Mutex<BTreeMap<String, u64>>,
    operator_changes: Mutex<()>,
    developer: Mutex<DeveloperState>,
}
#[derive(Clone)]
pub struct Browser(Arc<Inner>);

/// Native page operations share a serialized, persistent target attachment.
pub enum Interaction {
    Click {
        reference: String,
    },
    Fill {
        reference: String,
        value: String,
        press_enter: bool,
    },
    Press {
        reference: String,
        key: String,
    },
    Select {
        reference: String,
        value: String,
    },
    Upload {
        reference: String,
        workspace_path: String,
    },
    Viewport {
        width: u32,
        height: u32,
    },
    Wait {
        state: String,
        timeout_seconds: f64,
    },
    Back,
    Reload,
}

const ALLOWED_CHROMIUM_PAGES: &[&str] = &[
    "chrome://extensions",
    "chrome://extensions/",
    "chrome://settings",
    "chrome://settings/",
    "chrome://newtab",
    "chrome://newtab/",
    "chrome://version",
    "chrome://version/",
];

pub fn navigation_url(value: &str) -> Result<String> {
    let value = value.trim();
    if ALLOWED_CHROMIUM_PAGES.contains(&value) {
        return Ok(value.into());
    }
    let parsed = Url::parse(value).map_err(|_| BrowserError::Url)?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(BrowserError::Url);
    }
    Ok(value.into())
}

fn media_features(scheme: ColorScheme) -> Value {
    match scheme {
        ColorScheme::System => json!([]),
        ColorScheme::Light => json!([{"name":"prefers-color-scheme","value":"light"}]),
        ColorScheme::Dark => json!([{"name":"prefers-color-scheme","value":"dark"}]),
    }
}

struct ProfileResetPaths {
    profile: std::path::PathBuf,
    targets: [std::path::PathBuf; 4],
}

fn reset_profile_parent(settings: &Settings, workspace: &Workspace) -> Result<std::path::PathBuf> {
    let profile = &settings.profile_dir;
    let parent = profile.parent().ok_or(BrowserError::ProfileReset)?;
    let canonical =
        |path: &std::path::Path| path.canonicalize().map_err(|_| BrowserError::ProfileReset);
    if profile.file_name().is_none()
        || parent == std::path::Path::new("/")
        || parent.starts_with(workspace.root())
        || workspace.root().starts_with(parent)
        || settings.transfer_dir.starts_with(parent)
        || canonical(parent)? != parent
        || canonical(profile)? != *profile
    {
        return Err(BrowserError::ProfileReset);
    }
    Ok(parent.to_path_buf())
}

impl ProfileResetPaths {
    fn from_settings(settings: &Settings, workspace: &Workspace) -> Result<Self> {
        let profile = settings.profile_dir.clone();
        let parent = reset_profile_parent(settings, workspace)?;
        let targets = [
            profile.clone(),
            parent.join("cache"),
            parent.join("config"),
            parent.join("crash"),
        ];
        Ok(Self { profile, targets })
    }

    fn validate_targets(&self) -> Result<()> {
        for path in &self.targets {
            match std::fs::symlink_metadata(path) {
                Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                    return Err(BrowserError::ProfileReset);
                }
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(BrowserError::ProfileReset),
            }
        }
        Ok(())
    }

    async fn recreate(self) -> Result<()> {
        tokio::task::spawn_blocking(move || {
            for path in self.targets {
                match std::fs::remove_dir_all(path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(BrowserError::ProfileReset),
                }
            }
            std::fs::create_dir_all(self.profile).map_err(|_| BrowserError::ProfileReset)
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }
}

fn restore_closed_url(item: &ClosedTab) -> Result<(String, bool)> {
    let url = match item.url.as_str() {
        "about:blank" => item.url.clone(),
        "chrome://new-tab-page/" | "chrome://new-tab-page-third-party/" => {
            "chrome://newtab/".into()
        }
        other => navigation_url(other)?,
    };
    let native = matches!(
        url.as_str(),
        "chrome://newtab" | "chrome://newtab/" | "chrome://new-tab-page/"
    );
    Ok((url, native))
}

fn owner_lifecycle(settings: &Settings) -> Result<Lifecycle> {
    let control = Control::new(&settings.control_url, settings.control_token.clone())?;
    Ok(Lifecycle::new(
        settings.endpoint.clone(),
        control,
        settings.deadlines,
    ))
}

fn browser_storage(settings: &Settings) -> Result<(PolicyStore, Extensions, Workspace)> {
    let policy = PolicyStore::open(&settings.profile_dir)?;
    let extensions = Extensions::open(&settings.profile_dir, &settings.workspace)?;
    let workspace = Workspace::new(&settings.workspace)?;
    Ok((policy, extensions, workspace))
}

impl Inner {
    fn new(settings: Settings) -> Result<Self> {
        let lifecycle = owner_lifecycle(&settings)?;
        let (policy, extensions, workspace) = browser_storage(&settings)?;
        Ok(Self {
            settings,
            workspace,
            downloads: Mutex::new(None),
            lifecycle,
            policy,
            extensions,
            tabs: Tabs::default(),
            inventory: Mutex::new(()),
            tab_changes: Mutex::new(()),
            sessions: Mutex::new(BTreeMap::new()),
            cookie_worker: std::sync::Once::new(),
            cookie_timers: Mutex::default(),
            operator_changes: Mutex::new(()),
            developer: Mutex::new(DeveloperState::default()),
        })
    }
}

#[derive(Clone, Copy)]
pub struct ScreenshotOptions {
    pub full_page: bool,
    pub overwrite: bool,
}

#[derive(Clone, Copy)]
struct PassiveConnectivity {
    reachable: bool,
    usable: bool,
}

#[derive(Clone, Copy)]
struct DeveloperAccessChange {
    previous: bool,
    allowed: bool,
}

struct RestoredTarget {
    id: String,
    url: String,
    native: bool,
}

struct TargetInventory<'a> {
    targets: &'a [TargetInfo],
    other_contexts: &'a BTreeSet<String>,
}

struct DeveloperSyncAttempt {
    id: String,
    created: bool,
    connection: Result<Arc<PageConnection>>,
}

impl Browser {
    pub fn new(settings: Settings) -> Result<Self> {
        Ok(Self(Arc::new(Inner::new(settings)?)))
    }
    pub fn tabs(&self) -> &Tabs {
        &self.0.tabs
    }
    pub fn policy(&self) -> &PolicyStore {
        &self.0.policy
    }
    pub fn lifecycle(&self) -> &Lifecycle {
        &self.0.lifecycle
    }
    pub fn settings(&self) -> &Settings {
        &self.0.settings
    }
    pub fn extensions(&self) -> &Extensions {
        &self.0.extensions
    }

    async fn read_targets(&self, client: &Cdp) -> Result<(Vec<TargetInfo>, BTreeSet<String>)> {
        let contexts = client
            .call(
                "Target.getBrowserContexts",
                json!({}),
                self.0.settings.timeout,
            )
            .await?;
        let other: BTreeSet<String> = serde_json::from_value(contexts["browserContextIds"].clone())
            .map_err(|_| BrowserError::Protocol)?;
        let result = client
            .call("Target.getTargets", json!({}), self.0.settings.timeout)
            .await?;
        let targets: Vec<TargetInfo> = serde_json::from_value(result["targetInfos"].clone())
            .map_err(|_| BrowserError::Protocol)?;
        Ok((targets, other))
    }

    async fn refresh(&self, client: &Cdp) -> Result<()> {
        let _lock = self.0.inventory.lock().await;
        let (targets, other) = self.read_targets(client).await?;
        self.apply_inventory(client, targets, &other).await
    }

    async fn apply_inventory(
        &self,
        client: &Cdp,
        targets: Vec<TargetInfo>,
        other: &BTreeSet<String>,
    ) -> Result<()> {
        if !client.alive() {
            return Err(CdpError::Disconnected.into());
        }
        self.0.tabs.refresh(targets, other)?;
        self.0.sessions.lock().await.retain(|id, connection| {
            if !self.0.tabs.contains(id) {
                connection.target_closed();
                false
            } else {
                connection.client.same_connection(client)
            }
        });
        Ok(())
    }
    pub async fn ensure(&self) -> Result<Cdp> {
        let client = self.0.lifecycle.ensure().await?;
        self.refresh(&client).await?;
        self.ensure_downloads(&client).await?;
        self.initialize_developer(&client).await;
        Ok(client)
    }

    async fn ensure_downloads(&self, client: &Cdp) -> Result<Downloads> {
        let mut current = self.0.downloads.lock().await;
        if let Some(worker) = current
            .as_ref()
            .filter(|w| w.client.same_connection(client) && !w.task.is_finished())
        {
            return Ok(worker.store.clone());
        }
        if let Some(worker) = current.take() {
            worker.stop().await;
        }
        let store = Downloads::new(self.0.workspace.clone(), &self.0.settings.transfer_dir)?;
        let worker = store.start(client.clone(), self.0.settings.timeout).await?;
        let result = worker.store.clone();
        *current = Some(worker);
        Ok(result)
    }

    async fn stop_downloads(&self) {
        if let Some(worker) = self.0.downloads.lock().await.take() {
            worker.stop().await;
        }
    }

    pub async fn diagnostics(&self) -> Result<Value> {
        let remote = self.0.lifecycle.process_state().await?;
        Ok(
            json!({"cdp_url":self.0.settings.cdp_url,"process_running":remote.running,"manually_stopped":remote.manually_stopped,"profile_dir":self.0.settings.profile_dir}),
        )
    }

    fn merge_status(result: &mut Value, fields: Value) {
        result
            .as_object_mut()
            .expect("fixed browser status map")
            .extend(
                fields
                    .as_object()
                    .expect("fixed browser details map")
                    .clone(),
            );
    }

    async fn attached_browser_usable(&self, reachable: bool) -> Result<bool> {
        if reachable && let Some(client) = self.0.lifecycle.attached() {
            let usable = client
                .call("Browser.getVersion", json!({}), Duration::from_secs(2))
                .await
                .is_ok();
            if usable {
                self.refresh(&client).await?;
            }
            return Ok(usable);
        }
        Ok(false)
    }

    fn process_status(remote: BrowserControlState, transport: PassiveConnectivity) -> Value {
        let PassiveConnectivity { reachable, usable } = transport;
        json!({
            "running":remote.running && reachable && usable,
            "process_running":remote.running,"manually_stopped":remote.manually_stopped,
            "cdp_reachable":reachable,"context_usable":usable,
            "developer_backend":"cdp","developer_backend_connected":reachable,
            "headless":false,"browser":"chromium",
            "capabilities":{"set_viewport":true,"set_theme":true,"remote_devtools":true}
        })
    }

    fn configured_status(&self, policy: &Policy) -> Value {
        json!({
            "agent_access_enabled":policy.agent_access_enabled,
            "developer_access_enabled":policy.developer_access_enabled,
            "developer_access_effective":policy.agent_access_enabled&&policy.developer_access_enabled,
            "color_scheme":policy.color_scheme,
            "locale":launch::LOCALE,"accept_language":launch::ACCEPT_LANGUAGE,
            "display":launch::DISPLAY,"xvfb_enabled":true,"timezone":self.0.settings.timezone,
            "posix_locale":launch::POSIX_LOCALE,
            "chromium_args":launch::chromium_args(std::path::Path::new("/dev/dri")),
            "executable_path":self.0.settings.executable_path,
            "profile_dir":self.0.settings.profile_dir,
            "tab_policy":policy.tab_policy
        })
    }

    async fn observed_status(&self, pages: Vec<Value>, usable: bool) -> Result<Value> {
        let observed = if usable {
            self.observed_runtime(&pages).await
        } else {
            json!({})
        };
        let (managed_count, sync_error) = {
            let state = self.0.developer.lock().await;
            (state.count, state.error.clone())
        };
        Ok(json!({
            "dev_extensions":self.0.extensions.items()?,
            "managed_user_scripts_extension_count":managed_count,
            "user_scripts_follow_developer_access":true,
            "user_scripts_sync_error":sync_error,"observed":observed,
            "page_count":pages.len(),"pages":pages
        }))
    }

    fn passive_pages(&self, usable: bool, policy: &Policy) -> Result<Vec<Value>> {
        if usable {
            return Ok(self.0.tabs.summaries(policy, false)?);
        }
        Ok(Vec::new())
    }

    /// Passive status: discovery reachability is checked, but no new CDP
    /// connection is opened and Chromium is never started.
    pub async fn status(&self) -> Result<Value> {
        let remote = self.0.lifecycle.process_state().await?;
        let reachable = remote.running
            && self
                .0
                .settings
                .endpoint
                .reachable(Duration::from_secs(2))
                .await;
        let usable = self.attached_browser_usable(reachable).await?;
        let policy = self.0.policy.snapshot()?;
        let pages = self.passive_pages(usable, &policy)?;
        let mut result = Self::process_status(remote, PassiveConnectivity { reachable, usable });
        Self::merge_status(&mut result, self.configured_status(&policy));
        Self::merge_status(&mut result, self.observed_status(pages, usable).await?);
        Ok(result)
    }
    async fn observed_connection(&self, pages: &[Value]) -> Option<Arc<PageConnection>> {
        let id = pages
            .iter()
            .find(|page| page["agent_access"] == true)
            .and_then(|page| page["page_id"].as_str())?;
        self.0
            .sessions
            .lock()
            .await
            .get(id)
            .and_then(|slot| slot.connection.get())
            .cloned()
    }

    async fn observed_runtime(&self, pages: &[Value]) -> Value {
        let Some(connection) = self.observed_connection(pages).await else {
            return json!({});
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            let page = connection.operation().await;
            page.evaluate(include_str!("scripts/observed.js")).await
        })
        .await
        .ok()
        .and_then(|result| result.ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
    }

    pub async fn pages(&self) -> Result<Value> {
        let remote = self.0.lifecycle.process_state().await?;
        if !remote.manually_stopped {
            self.ensure().await?;
        }
        let pages = if remote.manually_stopped {
            Vec::new()
        } else {
            self.0.tabs.summaries(&self.0.policy.snapshot()?, false)?
        };
        Ok(json!({"count":pages.len(),"pages":pages}))
    }

    fn compatible_page_slot(slot: &PageSlot, client: &Cdp) -> bool {
        slot.client.same_connection(client)
            && !slot.gone.load(Ordering::Acquire)
            && slot
                .connection
                .get()
                .is_none_or(|connection| connection.matches(client))
    }

    async fn page_slot(&self, client: &Cdp, id: &str) -> Result<Arc<PageSlot>> {
        let mut sessions = self.0.sessions.lock().await;
        if !client.alive() {
            return Err(CdpError::Disconnected.into());
        }
        if let Some(slot) = sessions
            .get(id)
            .filter(|slot| Self::compatible_page_slot(slot, client))
        {
            return Ok(slot.clone());
        }
        let slot = Arc::new(PageSlot::new(client.clone()));
        sessions.insert(id.into(), slot.clone());
        Ok(slot)
    }

    fn cached_page(slot: &PageSlot, client: &Cdp) -> Result<Option<Arc<PageConnection>>> {
        let Some(connection) = slot.connection.get() else {
            return Ok(None);
        };
        if slot.gone.load(Ordering::Acquire) {
            return Err(TabError::Missing.into());
        }
        if !connection.matches(client) {
            return Err(CdpError::Disconnected.into());
        }
        Ok(Some(connection.clone()))
    }

    async fn configure_page_media(&self, connection: &Arc<PageConnection>) -> Result<()> {
        let session = connection.operation().await;
        let scheme = self.0.policy.snapshot()?.color_scheme;
        session
            .call(
                "Emulation.setEmulatedMedia",
                json!({"features":media_features(scheme)}),
            )
            .await?;
        Ok(())
    }

    async fn initialize_page_slot(
        &self,
        slot: &Arc<PageSlot>,
        client: &Cdp,
        id: &str,
    ) -> Result<Arc<PageConnection>> {
        if slot.gone.load(Ordering::Acquire) {
            return Err(TabError::Missing.into());
        }
        let connection =
            PageConnection::attach(client.clone(), id.to_owned(), self.0.settings.timeout).await?;
        self.configure_page_media(&connection).await?;
        if slot.gone.load(Ordering::Acquire) {
            connection.target_closed();
            return Err(TabError::Missing.into());
        }
        Ok(connection)
    }

    async fn complete_page_slot(
        &self,
        slot: Arc<PageSlot>,
        client: Cdp,
        id: String,
    ) -> Result<Arc<PageConnection>> {
        let connection = slot
            .connection
            .get_or_try_init(|| async { self.initialize_page_slot(&slot, &client, &id).await })
            .await?
            .clone();
        if slot.gone.load(Ordering::Acquire) {
            connection.target_closed();
            return Err(TabError::Missing.into());
        }
        if !connection.matches(&client) {
            return Err(CdpError::Disconnected.into());
        }
        Ok(connection)
    }

    async fn attach_page(&self, client: &Cdp, id: &str) -> Result<Arc<PageConnection>> {
        let slot = self.page_slot(client, id).await?;
        if let Some(connection) = Self::cached_page(&slot, client)? {
            return Ok(connection);
        }
        // Spawn the initializer so a cancelled waiter cannot abandon its
        // OnceCell or cause a second attachment to the same physical tab.
        let owner = self.clone();
        let client = client.clone();
        let id = id.to_owned();
        tokio::spawn(async move { owner.complete_page_slot(slot, client, id).await })
            .await
            .map_err(|_| BrowserError::Worker)?
    }

    /// The operator has already selected and authorized this target. Avoid
    /// three browser-wide queries and a scan of all renderers per mouse move.
    /// A disconnected command fails normally; never retry a dispatched input.
    pub async fn operator_input_session(&self, page_id: &str) -> Result<(Activity, PageSession)> {
        if let Some(client) = self.0.lifecycle.attached()
            && self.0.tabs.contains(page_id)
        {
            let activity = self.0.tabs.acquire(page_id)?;
            let connection = self.attach_page(&client, page_id).await?;
            let page = connection.operation().await;
            return Ok((activity, page));
        }
        self.page_session(page_id, true).await
    }

    pub async fn page_session(
        &self,
        page_id: &str,
        operator: bool,
    ) -> Result<(Activity, PageSession)> {
        if !operator {
            self.0.policy.snapshot()?.require_agent(page_id)?;
        }
        let client = self.ensure().await?;
        let activity = self.0.tabs.acquire(page_id)?;
        if !operator {
            self.0.policy.snapshot()?.require_agent(page_id)?;
        }
        let connection = self.attach_page(&client, page_id).await?;
        let page = connection.operation().await;
        if !operator {
            self.0.policy.snapshot()?.require_agent(page_id)?;
        }
        Ok((activity, page))
    }

    pub async fn summary(&self, page_id: &str, operator: bool) -> Result<Value> {
        self.ensure().await?;
        Ok(self
            .0
            .tabs
            .summary(page_id, &self.0.policy.snapshot()?, operator)?)
    }

    /// Create a tab in the default persistent context. No incognito or extra
    /// browser instance is created. The reservation spans the CDP request.
    pub async fn new_target(&self, url: &str, operator: bool) -> Result<(String, bool)> {
        self.create_target(url, operator, None).await
    }
    fn reuse_created_target(
        &self,
        url: &str,
        policy: &Policy,
        operator: bool,
        restore_access: Option<bool>,
    ) -> Result<Option<(String, bool)>> {
        if restore_access.is_some() {
            return Ok(None);
        }
        let Some(id) = self.0.tabs.reusable(url)? else {
            return Ok(None);
        };
        if !operator {
            policy.require_agent(&id)?;
        }
        Ok(Some((id, true)))
    }

    async fn issue_target(&self, client: &Cdp, url: &str) -> Result<(String, bool)> {
        let native = matches!(url, "chrome://newtab" | "chrome://newtab/");
        let target_url = if native {
            "chrome://newtab/"
        } else {
            "about:blank"
        };
        let result = client
            .call(
                "Target.createTarget",
                json!({"url":target_url}),
                self.0.settings.timeout,
            )
            .await?;
        let id = result["targetId"]
            .as_str()
            .ok_or(BrowserError::Protocol)?
            .to_owned();
        Ok((id, native))
    }

    async fn preserve_restored_access(
        &self,
        client: &Cdp,
        id: &str,
        restore_access: Option<bool>,
    ) -> Result<()> {
        if restore_access != Some(false) {
            return Ok(());
        }
        if let Err(error) = self.0.policy.update(|policy| {
            policy.blocked_target_ids.insert(id.to_owned());
        }) {
            let _ = self
                .close_target_locked(client, id, self.0.settings.timeout, None)
                .await;
            return Err(error.into());
        }
        Ok(())
    }

    async fn confirm_new_target(
        &self,
        client: &Cdp,
        id: &str,
        policy: &Policy,
        operator: bool,
    ) -> Result<()> {
        if let Err(error) = self.refresh(client).await {
            let _ = self.close_target(client, id, self.0.settings.timeout).await;
            return Err(error);
        }
        if let Err(error) = self.0.tabs.summary(id, policy, operator) {
            let _ = self.close_target(client, id, self.0.settings.timeout).await;
            return Err(error.into());
        }
        // A confirmed new tab must not become a failed creation merely
        // because retiring the inert internal page could not complete.
        if let Err(error) = self.retire_idle_target(client, id).await {
            eprintln!("Chromium idle page retirement failed: {error}");
        }
        Ok(())
    }

    async fn creation_context(&self, operator: bool) -> Result<(Cdp, Policy)> {
        if !operator {
            self.0.policy.snapshot()?.require_agent("")?;
        }
        let client = self.ensure().await?;
        let policy = self.0.policy.snapshot()?;
        if !operator {
            policy.require_agent("")?;
        }
        Ok((client, policy))
    }

    async fn create_target(
        &self,
        url: &str,
        operator: bool,
        restore_access: Option<bool>,
    ) -> Result<(String, bool)> {
        let _lock = self.0.tab_changes.lock().await;
        let (client, policy) = self.creation_context(operator).await?;
        if let Some(reused) = self.reuse_created_target(url, &policy, operator, restore_access)? {
            return Ok(reused);
        }
        let _reserved = self.0.tabs.reserve(&policy.tab_policy)?;
        let inventory = self.0.inventory.lock().await;
        let (id, native) = self.issue_target(&client, url).await?;
        self.preserve_restored_access(&client, &id, restore_access)
            .await?;
        drop(inventory);
        self.confirm_new_target(&client, &id, &policy, operator)
            .await?;
        Ok((id, native))
    }

    async fn agent_open_result(&self, id: &str, url: &str, reused: bool) -> Result<Value> {
        let (_activity, mut page) = self.page_session(id, false).await?;
        if reused {
            page.call("Page.bringToFront", json!({})).await?;
            drop(page);
            return self.summary(id, false).await;
        }
        let status = page.navigate(url).await?;
        drop(page);
        let mut result = self.summary(id, false).await?;
        result["http_status"] = json!(status);
        Ok(result)
    }

    async fn open_owned(&self, raw_url: &str, requested_id: &str) -> Result<Value> {
        let url = navigation_url(raw_url)?;
        self.0.policy.snapshot()?.require_agent(requested_id)?;
        let _global = self.0.tabs.acquire("")?;
        let (id, reused) = if requested_id.is_empty() {
            self.new_target(&url, false).await?
        } else {
            (requested_id.to_owned(), false)
        };
        self.agent_open_result(&id, &url, reused).await
    }

    pub async fn open(&self, url: String, page_id: String) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move { owner.open_owned(&url, &page_id).await })
            .await
            .map_err(|_| BrowserError::Worker)?
    }
    fn bounded_snapshot_limits(
        &self,
        text: Option<usize>,
        elements: Option<usize>,
    ) -> (usize, usize) {
        let limits = &self.0.settings;
        (
            text.unwrap_or(limits.max_snapshot_text_chars)
                .min(limits.max_snapshot_text_chars),
            elements
                .unwrap_or(limits.max_snapshot_elements)
                .min(limits.max_snapshot_elements),
        )
    }

    async fn capture_snapshot(
        &self,
        id: &str,
        text_limit: Option<usize>,
        element_limit: Option<usize>,
    ) -> Result<Value> {
        let (_activity, operation) = self
            .page_session(id, false)
            .await
            .map_err(|error| error.at_snapshot_stage("acquire"))?;
        let cdp = Cdp::connect_page(&self.0.settings.endpoint, id, self.0.settings.timeout)
            .await
            .map_err(|error| BrowserError::from(error).at_snapshot_stage("connect"))?;
        let (text, elements) = self.bounded_snapshot_limits(text_limit, element_limit);
        let data = PageSession::snapshot(&cdp, self.0.settings.timeout, text, elements)
            .await
            .map_err(|error| BrowserError::from(error).at_snapshot_stage("evaluate"))?;
        drop(operation);
        Ok(data)
    }

    fn append_snapshot_fields(result: &mut Value, data: &Value) -> Result<()> {
        let fields = data
            .as_object()
            .ok_or_else(|| BrowserError::Protocol.at_snapshot_stage("normalize"))?;
        for key in ["text", "text_truncated", "elements", "element_count"] {
            result[key] = fields
                .get(key)
                .ok_or_else(|| BrowserError::Protocol.at_snapshot_stage("normalize"))?
                .clone();
        }
        Ok(())
    }

    async fn snapshot_owned(
        &self,
        id: &str,
        text_limit: Option<usize>,
        element_limit: Option<usize>,
    ) -> Result<Value> {
        let data = self.capture_snapshot(id, text_limit, element_limit).await?;
        let mut result = self
            .summary(id, false)
            .await
            .map_err(|error| error.at_snapshot_stage("summary"))?;
        // Never disclose a captured page after access was revoked.
        self.0
            .policy
            .snapshot()
            .and_then(|policy| policy.require_agent(id))
            .map_err(|error| BrowserError::from(error).at_snapshot_stage("policy"))?;
        Self::append_snapshot_fields(&mut result, &data)?;
        Ok(result)
    }

    pub async fn snapshot(
        &self,
        page_id: String,
        text_limit: Option<usize>,
        element_limit: Option<usize>,
    ) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            owner
                .snapshot_owned(&page_id, text_limit, element_limit)
                .await
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }
    async fn click_action(&self, page: &mut PageSession, reference: &str) -> Result<()> {
        page.click(reference, self.0.settings.click_timeout).await?;
        tokio::time::sleep(Duration::from_millis(150)).await;
        Ok(())
    }

    async fn fill_action(
        &self,
        page: &mut PageSession,
        reference: &str,
        value: &str,
        enter: bool,
    ) -> Result<()> {
        page.fill(reference, value, enter).await?;
        if enter {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Ok(())
    }

    async fn press_action(&self, page: &mut PageSession, reference: &str, key: &str) -> Result<()> {
        page.press(reference, key).await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(())
    }

    async fn wait_action(&self, page: &mut PageSession, state: &str, seconds: f64) -> Result<()> {
        if !seconds.is_finite() || !(0.0..=120.0).contains(&seconds) || seconds == 0.0 {
            return Err(PageError::Input.into());
        }
        page.wait(
            &state.trim().to_ascii_lowercase(),
            Duration::from_secs_f64(seconds),
        )
        .await?;
        Ok(())
    }

    async fn apply_pointer_action(
        &self,
        page: &mut PageSession,
        action: Interaction,
    ) -> Result<()> {
        match action {
            Interaction::Click { reference } => self.click_action(page, &reference).await,
            Interaction::Fill {
                reference,
                value,
                press_enter,
            } => {
                self.fill_action(page, &reference, &value, press_enter)
                    .await
            }
            Interaction::Press { reference, key } => {
                self.press_action(page, &reference, &key).await
            }
            _ => unreachable!("only pointer actions selected"),
        }
    }

    async fn apply_workspace_action(
        &self,
        page: &mut PageSession,
        action: Interaction,
    ) -> Result<Value> {
        match action {
            Interaction::Select { reference, value } => {
                Ok(json!({"selected":page.select_option(&reference, &value).await?}))
            }
            Interaction::Upload {
                reference,
                workspace_path,
            } => {
                let source = self.0.workspace.existing_file(&workspace_path)?;
                page.upload(&reference, &source).await?;
                Ok(json!({"workspace_path":self.0.workspace.relative(&source)?}))
            }
            _ => unreachable!("only workspace actions selected"),
        }
    }

    async fn apply_viewport(
        &self,
        id: &str,
        page: &mut PageSession,
        width: u32,
        height: u32,
    ) -> Result<Value> {
        let viewport = page.set_viewport(width, height).await?;
        let mut fields =
            json!({"viewport":viewport,"requested_viewport":{"width":width,"height":height}});
        if let (Some(w), Some(h)) = (
            fields["viewport"]["width"].as_f64(),
            fields["viewport"]["height"].as_f64(),
        ) {
            fields["viewport_revision"] = json!(self.0.tabs.confirm_viewport(id, w, h)?);
        }
        Ok(fields)
    }

    async fn apply_navigation_action(
        &self,
        page: &mut PageSession,
        action: Interaction,
    ) -> Result<Value> {
        match action {
            Interaction::Wait {
                state,
                timeout_seconds,
            } => {
                self.wait_action(page, &state, timeout_seconds).await?;
                Ok(json!({}))
            }
            Interaction::Back => {
                page.back().await?;
                Ok(json!({}))
            }
            Interaction::Reload => Ok(json!({"http_status":page.reload().await?})),
            _ => unreachable!("only navigation actions selected"),
        }
    }

    async fn apply_interaction(
        &self,
        id: &str,
        page: &mut PageSession,
        action: Interaction,
    ) -> Result<Value> {
        match action {
            action @ (Interaction::Click { .. }
            | Interaction::Fill { .. }
            | Interaction::Press { .. }) => {
                self.apply_pointer_action(page, action).await?;
                Ok(json!({}))
            }
            action @ (Interaction::Select { .. } | Interaction::Upload { .. }) => {
                self.apply_workspace_action(page, action).await
            }
            Interaction::Viewport { width, height } => {
                self.apply_viewport(id, page, width, height).await
            }
            other => self.apply_navigation_action(page, other).await,
        }
    }

    async fn run_interaction(&self, page_id: &str, action: Interaction) -> Result<Value> {
        let (_activity, mut page) = self.page_session(page_id, false).await?;
        let fields = self.apply_interaction(page_id, &mut page, action).await?;
        drop(page);
        let mut summary = self.summary(page_id, false).await?;
        self.0.policy.snapshot()?.require_agent(page_id)?;
        for (key, value) in fields.as_object().expect("interaction fields object") {
            summary[key] = value.clone();
        }
        Ok(summary)
    }

    pub async fn interact(&self, page_id: String, action: Interaction) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move { owner.run_interaction(&page_id, action).await })
            .await
            .map_err(|_| BrowserError::Worker)?
    }
    async fn capture_page_png(&self, id: &str, full_page: bool) -> Result<Vec<u8>> {
        let cdp = Cdp::connect_page(&self.0.settings.endpoint, id, self.0.settings.timeout).await?;
        Ok(PageSession::screenshot(&cdp, self.0.settings.timeout, full_page).await?)
    }

    async fn publish_png(&self, path: String, data: Vec<u8>, overwrite: bool) -> Result<Value> {
        let store = self.0.workspace.clone();
        Ok(tokio::task::spawn_blocking(move || {
            store.publish(&path, data.as_slice(), overwrite, 32 * 1024 * 1024)
        })
        .await
        .map_err(|_| BrowserError::Worker)??)
    }

    async fn screenshot_owned(
        &self,
        id: &str,
        path: String,
        options: ScreenshotOptions,
    ) -> Result<Value> {
        self.0.workspace.destination(&path, options.overwrite)?;
        // Keep the per-page guard through the completed workspace publication.
        let (_activity, _page_operation) = self.page_session(id, false).await?;
        let image = self.capture_page_png(id, options.full_page).await?;
        self.0.policy.snapshot()?.require_agent(id)?;
        self.publish_png(path, image, options.overwrite).await
    }

    pub async fn screenshot(
        &self,
        page_id: String,
        workspace_path: String,
        options: ScreenshotOptions,
    ) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            owner
                .screenshot_owned(&page_id, workspace_path, options)
                .await
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }
    async fn await_download(&self, page: &PageSession, reference: &str) -> Result<Completed> {
        let store = self
            .0
            .downloads
            .lock()
            .await
            .as_ref()
            .filter(|worker| !worker.task.is_finished())
            .map(|worker| worker.store.clone())
            .ok_or(DownloadError::Lost)?;
        let frames = page.frame_ids().await?;
        let mut events = page.download_events();
        let until = tokio::time::Instant::now() + self.0.settings.timeout;
        page.click(reference, self.0.settings.click_timeout).await?;
        let guid = store.wait_begin(&mut events, &frames, until).await?;
        Ok(store.completed(&guid, until).await?)
    }

    async fn relocate_download(
        &self,
        target: std::path::PathBuf,
        result: Value,
        overwrite: bool,
    ) -> Result<Value> {
        let path = result["path"]
            .as_str()
            .ok_or(BrowserError::Protocol)?
            .to_owned();
        let destination = self.0.workspace.relative(&target)?;
        if destination == path {
            return Ok(result);
        }
        let store = self.0.workspace.clone();
        Ok(tokio::task::spawn_blocking(move || {
            store.move_completed(&path, &destination, overwrite)
        })
        .await
        .map_err(|_| BrowserError::Worker)??)
    }

    async fn download_owned(
        &self,
        id: &str,
        reference: &str,
        path: &str,
        overwrite: bool,
    ) -> Result<Value> {
        let target = if path.trim().is_empty() {
            None
        } else {
            Some(self.0.workspace.destination(path, overwrite)?)
        };
        let (_activity, page) = self.page_session(id, false).await?;
        let saved = self.await_download(&page, reference).await?;
        self.0.policy.snapshot()?.require_agent(id)?;
        let mut result = saved.info;
        if let Some(target) = target {
            result = self.relocate_download(target, result, overwrite).await?;
        }
        result["suggested_filename"] = json!(saved.suggested_filename);
        Ok(result)
    }

    pub async fn download(
        &self,
        page_id: String,
        reference: String,
        workspace_path: String,
        overwrite: bool,
    ) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            owner
                .download_owned(&page_id, &reference, &workspace_path, overwrite)
                .await
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }

    pub async fn debug_target(&self, page_id: &str) -> Result<Value> {
        self.0.policy.snapshot()?.require_agent(page_id)?;
        let mut result = self.summary(page_id, false).await?;
        if result["url"]
            .as_str()
            .is_some_and(|s| s.starts_with("devtools://"))
        {
            return Err(PageError::Input.into());
        }
        Ok(
            json!({"page_id":page_id,"target_id":page_id,"title":result["title"].take(),"url":result["url"].take()}),
        )
    }

    fn admit_close_all(&self, items: &[Value], operator: bool) -> Result<()> {
        if operator {
            return Ok(());
        }
        for item in items {
            let id = item["page_id"].as_str().ok_or(BrowserError::Protocol)?;
            self.0.policy.snapshot()?.require_agent(id)?;
        }
        Ok(())
    }

    pub async fn close_all(&self, operator: bool) -> Result<Value> {
        if !operator {
            self.0.policy.snapshot()?.require_agent("")?;
        }
        self.ensure().await?;
        let items = self
            .0
            .tabs
            .summaries(&self.0.policy.snapshot()?, operator)?;
        // Validate every target before the first irreversible close.
        self.admit_close_all(&items, operator)?;
        let count = items.len();
        for item in items {
            let id = item["page_id"].as_str().ok_or(BrowserError::Protocol)?;
            self.close_page(id.into(), operator).await?;
        }
        Ok(json!({"closed_count":count,"selected_page_id":""}))
    }
    pub async fn set_label(&self, page_id: &str, label: &str, operator: bool) -> Result<Value> {
        if !operator {
            self.0.policy.snapshot()?.require_agent(page_id)?;
        }
        self.ensure().await?;
        self.0.tabs.label(page_id, label)?;
        self.summary(page_id, operator).await
    }
    pub async fn set_tab_policy(&self, policy: TabPolicy) -> Result<Value> {
        policy.validate()?;
        self.0.policy.update(|p| p.tab_policy = policy)?;
        self.status().await
    }
    fn close_target_admitted(
        targets: &[TargetInfo],
        other: &BTreeSet<String>,
        id: &str,
        retire_for: Option<&str>,
    ) -> Result<bool> {
        let selected = targets
            .iter()
            .any(|target| target.target_id == id && target.default_page(other));
        if let Some(replacement) = retire_for {
            let idle = targets.iter().any(|target| {
                target.target_id == id && target.default_page(other) && target.idle()
            });
            let replacement_ready = targets.iter().any(|target| {
                target.target_id == replacement && target.default_page(other) && !target.idle()
            });
            return Ok(idle && replacement_ready);
        }
        if !selected {
            return Err(TabError::Missing.into());
        }
        Ok(true)
    }

    async fn await_idle_marker(&self, client: &Cdp, id: &str, deadline: Duration) -> Result<()> {
        tokio::time::timeout(deadline.min(Duration::from_secs(5)), async {
            loop {
                let (targets, other) = self.read_targets(client).await?;
                if targets.iter().any(|target| {
                    target.target_id == id && target.default_page(&other) && target.idle()
                }) {
                    return Ok::<_, BrowserError>(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .map_err(|_| PageError::LoadTimeout)?
    }

    async fn create_idle_marker(&self, client: &Cdp, deadline: Duration) -> Result<String> {
        let reply = client
            .call(
                "Target.createTarget",
                json!({"url":IDLE_TARGET_URL,"background":true}),
                deadline,
            )
            .await?;
        Ok(reply["targetId"]
            .as_str()
            .ok_or(BrowserError::Protocol)?
            .to_owned())
    }

    fn has_other_page(targets: &[TargetInfo], other: &BTreeSet<String>, id: &str) -> bool {
        targets
            .iter()
            .any(|target| target.target_id != id && target.default_page(other))
    }

    async fn preserve_last_window(
        &self,
        client: &Cdp,
        id: &str,
        deadline: Duration,
        inventory: TargetInventory<'_>,
    ) -> Result<()> {
        if Self::has_other_page(inventory.targets, inventory.other_contexts, id) {
            return Ok(());
        }
        let idle_id = self.create_idle_marker(client, deadline).await?;
        if idle_id == id {
            return Err(BrowserError::Protocol);
        }
        // Never retire the last real window until the marker commits.
        self.await_idle_marker(client, &idle_id, deadline).await
    }

    async fn await_target_closed(&self, client: &Cdp, id: &str, deadline: Duration) -> Result<()> {
        tokio::time::timeout(deadline.min(Duration::from_secs(5)), async {
            loop {
                let (targets, other) = self.read_targets(client).await?;
                if !targets.iter().any(|target| target.target_id == id) {
                    self.apply_inventory(client, targets, &other).await?;
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .map_err(|_| PageError::LoadTimeout)?
    }

    async fn close_physical_target(
        &self,
        client: &Cdp,
        id: &str,
        deadline: Duration,
    ) -> Result<()> {
        let result = client
            .call("Target.closeTarget", json!({"targetId":id}), deadline)
            .await?;
        if result["success"] != true {
            return Err(BrowserError::Protocol);
        }
        self.await_target_closed(client, id, deadline).await
    }

    /// Keep a headful Chromium window alive while the managed inventory is
    /// empty. Serialize create/close with refresh and inventory ownership.
    async fn close_target_locked(
        &self,
        client: &Cdp,
        id: &str,
        deadline: Duration,
        retire_for: Option<&str>,
    ) -> Result<()> {
        let (targets, other) = self.read_targets(client).await?;
        if !Self::close_target_admitted(&targets, &other, id, retire_for)? {
            return Ok(());
        }
        let inventory = TargetInventory {
            targets: &targets,
            other_contexts: &other,
        };
        self.preserve_last_window(client, id, deadline, inventory)
            .await?;
        self.close_physical_target(client, id, deadline).await
    }

    async fn close_target(&self, client: &Cdp, id: &str, deadline: Duration) -> Result<()> {
        let _inventory = self.0.inventory.lock().await;
        self.close_target_locked(client, id, deadline, None).await
    }

    fn known_replacement(
        targets: &[TargetInfo],
        other: &BTreeSet<String>,
        replacement: &str,
    ) -> bool {
        targets.iter().any(|target| {
            target.target_id == replacement && target.default_page(other) && !target.idle()
        })
    }

    async fn retire_idle_pages(
        &self,
        client: &Cdp,
        replacement: &str,
        targets: &[TargetInfo],
        other: &BTreeSet<String>,
    ) -> Result<()> {
        for target in targets
            .iter()
            .filter(|target| target.default_page(other) && target.idle())
        {
            self.close_target_locked(
                client,
                &target.target_id,
                self.0.settings.timeout,
                Some(replacement),
            )
            .await?;
        }
        Ok(())
    }

    /// Retire the idle window only after a real replacement exists. Recheck
    /// the reserved marker against current inventory before physical closure.
    async fn retire_idle_target(&self, client: &Cdp, replacement: &str) -> Result<()> {
        let _inventory = self.0.inventory.lock().await;
        let (targets, other) = self.read_targets(client).await?;
        if !Self::known_replacement(&targets, &other, replacement) {
            return Ok(());
        }
        self.retire_idle_pages(client, replacement, &targets, &other)
            .await
    }
    async fn close_owned_page(&self, id: &str, operator: bool) -> Result<Value> {
        let _lock = self.0.tab_changes.lock().await;
        if !operator {
            self.0.policy.snapshot()?.require_agent(id)?;
        }
        let client = self.ensure().await?;
        let lease = self.0.tabs.close_lease(id)?;
        if !operator {
            self.0.policy.snapshot()?.require_agent(id)?;
        }
        self.close_target(&client, id, self.0.settings.timeout)
            .await?;
        lease.commit()?;
        if let Some(connection) = self.0.sessions.lock().await.remove(id) {
            connection.target_closed();
        }
        Ok(json!({"page_id":id,"closed":true}))
    }

    pub async fn close_page(&self, id: String, operator: bool) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move { owner.close_owned_page(&id, operator).await })
            .await
            .map_err(|_| BrowserError::Worker)?
    }
    async fn observe_idle_target(&self, client: &Cdp, item: Value) {
        let Some(id) = item["page_id"].as_str() else {
            return;
        };
        let attached =
            tokio::time::timeout(Duration::from_secs(3), self.attach_page(client, id)).await;
        if let Ok(Ok(connection)) = attached
            && !connection.activity_monitored()
        {
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                connection.monitor_activity(self.0.tabs.clone(), id.into()),
            )
            .await;
        }
    }

    async fn observe_idle_targets(&self, client: &Cdp, policy: &Policy) -> Result<()> {
        // Renderer probes run outside mutation/inventory locks.
        let items = self.0.tabs.summaries(policy, true)?;
        stream::iter(items)
            .for_each_concurrent(4, |item| {
                let client = client.clone();
                async move { self.observe_idle_target(&client, item).await }
            })
            .await;
        Ok(())
    }

    async fn idle_target_monitored(&self, id: &str) -> bool {
        self.0
            .sessions
            .lock()
            .await
            .get(id)
            .and_then(|slot| slot.connection.get())
            .is_some_and(|connection| connection.activity_monitored())
    }

    async fn retire_idle_lease(&self, client: &Cdp, lease: CloseLease) -> Result<()> {
        let id = lease.id().to_owned();
        self.close_target(client, &id, self.0.settings.timeout)
            .await?;
        lease.commit()?;
        if let Some(connection) = self.0.sessions.lock().await.remove(&id) {
            connection.target_closed();
        }
        Ok(())
    }

    async fn close_idle_targets(&self, client: &Cdp, policy: &Policy) -> Result<usize> {
        let candidates = self
            .0
            .tabs
            .idle_candidates(&policy.tab_policy, Instant::now())?;
        let mut removed = 0;
        for lease in candidates {
            if !self.idle_target_monitored(lease.id()).await {
                continue;
            }
            self.retire_idle_lease(client, lease).await?;
            removed += 1;
        }
        Ok(removed)
    }

    fn same_idle_transport(&self, client: &Cdp) -> bool {
        self.0
            .lifecycle
            .attached()
            .is_some_and(|attached| attached.same_connection(client))
    }

    // Foreground operations, not this reaper, own CDP attachment and recovery.
    pub async fn cleanup_idle(&self) -> Result<usize> {
        let policy = self.0.policy.snapshot()?;
        if !policy.tab_policy.idle_close_enabled {
            return Ok(0);
        }
        let Some(client) = self.0.lifecycle.attached() else {
            return Ok(0);
        };
        if self.0.lifecycle.process_state().await?.manually_stopped {
            return Ok(0);
        }
        self.observe_idle_targets(&client, &policy).await?;
        let _lock = self.0.tab_changes.lock().await;
        // A lifecycle restart may replace the observed transport.
        if self.same_idle_transport(&client) {
            self.close_idle_targets(&client, &policy).await
        } else {
            Ok(0)
        }
    }
    pub async fn set_theme(&self, scheme: ColorScheme) -> Result<Value> {
        self.0.policy.update(|p| p.color_scheme = scheme)?;
        self.ensure().await?;
        let policy = self.0.policy.snapshot()?;
        let items = self.0.tabs.summaries(&policy, true)?;
        let mut updated = 0;
        for item in items {
            let id = item["page_id"].as_str().ok_or(BrowserError::Protocol)?;
            let (_activity, page) = self.page_session(id, true).await?;
            let features = media_features(scheme);
            page.call("Emulation.setEmulatedMedia", json!({"features":features}))
                .await?;
            drop(page);
            updated += 1;
        }
        let mut result = self.status().await?;
        result["updated_pages"] = json!(updated);
        result["native_ui_restart_required"] = json!(true);
        Ok(result)
    }
    pub async fn restart(&self) -> Result<Value> {
        self.stop_downloads().await;
        let owner = self.clone();
        self.0
            .lifecycle
            .restart(move || {
                launch::write_manifest(
                    &owner.0.settings.profile_dir,
                    &owner.0.policy,
                    &owner.0.extensions,
                )
                .map_err(|_| ControlError::Prepare)?;
                Ok(())
            })
            .await?;
        self.ensure().await?;
        self.status().await
    }
    pub async fn hard_stop(&self) -> Result<Value> {
        self.stop_downloads().await;
        self.0.lifecycle.hard_stop().await?;
        Ok(json!({"stopped":true,"profile_preserved":true}))
    }
    fn developer_sync_result(state: &mut DeveloperState, result: Result<usize>) {
        match result {
            Ok(count) => {
                state.count = count;
                state.error.clear();
            }
            Err(_) => {
                state.error = "Chromium developer-mode synchronization failed".into();
            }
        }
    }

    async fn initialize_developer(&self, client: &Cdp) {
        let mut state = self.0.developer.lock().await;
        if state
            .connection
            .as_ref()
            .is_some_and(|attached| attached.same_connection(client))
        {
            return;
        }
        state.connection = Some(client.clone());
        let enabled = match self.0.policy.snapshot() {
            Ok(policy) => policy.developer_access_enabled,
            Err(_) => {
                state.error = "Chromium developer-mode policy unavailable".into();
                return;
            }
        };
        Self::developer_sync_result(&mut state, self.sync_developer(client, enabled).await);
    }

    async fn extension_sync_target(
        &self,
        client: &Cdp,
        deadline: Duration,
    ) -> Result<(String, bool)> {
        if let Some(id) = self.0.tabs.reusable("chrome://extensions/")? {
            return Ok((id, false));
        }
        let _reserved = self.0.tabs.reserve(&self.0.policy.snapshot()?.tab_policy)?;
        let result = client
            .call(
                "Target.createTarget",
                json!({"url":"about:blank"}),
                deadline,
            )
            .await?;
        let id = result["targetId"]
            .as_str()
            .ok_or(BrowserError::Protocol)?
            .to_owned();
        Ok((id, true))
    }

    fn eligible_extension_count(result: Value) -> Result<usize> {
        let extensions = result["extensions"]
            .as_array()
            .ok_or(BrowserError::DeveloperSync)?;
        if extensions.iter().any(|extension| extension["ok"] != true) {
            return Err(BrowserError::DeveloperSync);
        }
        let ids = result["eligibleExtensionIds"]
            .as_array()
            .ok_or(BrowserError::DeveloperSync)?;
        Ok(ids.len())
    }

    async fn developer_sync_page(connection: &Arc<PageConnection>, enabled: bool) -> Result<usize> {
        let mut page = connection.operation().await;
        page.navigate("chrome://extensions/").await?;
        let result = page
            .evaluate_with(
                include_str!("scripts/developer_sync.js"),
                &json!({"enabled":enabled,"extensionIds":null,"updateProfileMode":true}),
            )
            .await?;
        Self::eligible_extension_count(result)
    }

    async fn run_developer_sync(
        connection: &Result<Arc<PageConnection>>,
        enabled: bool,
        deadline: Duration,
    ) -> Result<usize> {
        match connection {
            Ok(connection) => {
                tokio::time::timeout(deadline, Self::developer_sync_page(connection, enabled))
                    .await
                    .unwrap_or(Err(BrowserError::DeveloperSync))
            }
            Err(_) => Err(BrowserError::DeveloperSync),
        }
    }

    async fn cleanup_developer_sync(
        &self,
        client: &Cdp,
        attempt: DeveloperSyncAttempt,
        deadline: Duration,
    ) -> Result<()> {
        if attempt.created {
            self.close_target(client, &attempt.id, deadline).await?;
            if let Ok(connection) = &attempt.connection {
                connection.target_closed();
            }
        }
        // Release the transient page attachment before re-reading inventory.
        drop(attempt);
        self.refresh(client).await
    }

    async fn sync_developer(&self, client: &Cdp, enabled: bool) -> Result<usize> {
        // Own one transient extension tab; never recurse through ensure().
        let deadline = self.0.settings.developer_sync_timeout;
        let (id, created) = self.extension_sync_target(client, deadline).await?;
        let connection = PageConnection::attach(client.clone(), id.clone(), deadline)
            .await
            .map_err(BrowserError::from);
        let outcome = Self::run_developer_sync(&connection, enabled, deadline).await;
        let attempt = DeveloperSyncAttempt {
            id,
            created,
            connection,
        };
        self.cleanup_developer_sync(client, attempt, deadline)
            .await?;
        outcome
    }

    pub async fn operator_acquire(&self) -> Result<String> {
        let _lock = self.0.operator_changes.lock().await;
        let remote = self.0.lifecycle.process_state().await?;
        if !remote.manually_stopped {
            self.ensure().await?;
            // Connecting an operator must not create a new tab in an
            // intentionally empty browser. The New Tab command does that.
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        self.0.tabs.operator_acquire(&token)?;
        Ok(token)
    }
    pub fn operator_release(&self, token: &str) {
        if let Ok(id) = self.0.tabs.selected(token) {
            self.0.tabs.touch(&id);
        }
        self.0.tabs.operator_release(token);
    }
    fn operator_view(
        &self,
        remote: BrowserControlState,
        items: Vec<Value>,
        selected: String,
        policy: Policy,
    ) -> Result<Value> {
        let (viewport, viewport_revision) = self.0.tabs.viewport_state(&selected);
        let (width, height) = viewport.unwrap_or((launch::VIEWPORT_WIDTH, launch::VIEWPORT_HEIGHT));
        Ok(json!({
            "control":"shared",
            "running":!remote.manually_stopped&&self.0.lifecycle.attached().is_some(),
            "manually_stopped":remote.manually_stopped,
            "selected_page_id":selected,"pages":items,"page_count":items.len(),
            "operator_count":self.0.tabs.operator_count()?,
            "agent_access_enabled":policy.agent_access_enabled,
            "developer_access_enabled":policy.developer_access_enabled,
            "developer_access_effective":policy.agent_access_enabled&&policy.developer_access_enabled,
            "developer_backend":"cdp",
            "can_reopen_closed_tab":self.0.tabs.last_closed()?.is_some(),
            "capabilities":{"set_viewport":true,"set_theme":true,"remote_devtools":true,"correlated_restore":true,"correlated_selection":true,"connection_info":true,"correlated_refresh":true,"session_controls":true},
            "color_scheme":policy.color_scheme,
            "viewport":{"width":width,"height":height},"viewport_revision":viewport_revision,
            "screen":{"width":launch::SCREEN_WIDTH,"height":launch::SCREEN_HEIGHT}
        }))
    }

    pub async fn operator_state(&self, token: &str) -> Result<Value> {
        self.0.tabs.selected(token)?;
        let remote = self.0.lifecycle.process_state().await?;
        let items = if remote.manually_stopped {
            Vec::new()
        } else {
            self.ensure().await?;
            self.0.tabs.summaries(&self.0.policy.snapshot()?, true)?
        };
        let selected = if remote.manually_stopped {
            String::new()
        } else {
            self.0.tabs.operator_reselect(token)?
        };
        self.operator_view(remote, items, selected, self.0.policy.snapshot()?)
    }
    pub async fn operator_select(&self, token: &str, id: &str) -> Result<()> {
        self.0.tabs.selected(token)?;
        if self.0.lifecycle.attached().is_none() || !self.0.tabs.contains(id) {
            self.ensure().await?;
        }
        self.0.tabs.touch(&self.0.tabs.selected(token)?);
        self.0.tabs.operator_select(token, id)?;
        self.0.tabs.touch(id);
        Ok(())
    }
    async fn operator_navigate(
        &self,
        token: &str,
        id: &str,
        url: &str,
        reused: bool,
    ) -> Result<Value> {
        let (_activity, mut page) = self.page_session(id, true).await?;
        let status = if reused {
            page.call("Page.bringToFront", json!({})).await?;
            None
        } else {
            page.navigate(url).await?
        };
        drop(page);
        self.0.tabs.operator_select(token, id)?;
        let mut result = self.summary(id, true).await?;
        result["http_status"] = json!(status);
        Ok(result)
    }

    pub async fn operator_open(
        &self,
        token: &str,
        url: &str,
        page_id: Option<&str>,
    ) -> Result<Value> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let url = navigation_url(if url.trim().is_empty() {
            "chrome://newtab/"
        } else {
            url
        })?;
        let (id, reused) = match page_id {
            Some(id) => (id.into(), false),
            None => self.new_target(&url, true).await?,
        };
        self.operator_navigate(token, &id, &url, reused).await
    }
    pub async fn operator_close(&self, token: &str, id: &str) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let page = self.summary(id, true).await?;
        let item = ClosedTab {
            url: page["url"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("about:blank")
                .into(),
            label: page["label"].as_str().unwrap_or("").into(),
            agent_access: page["page_agent_access"].as_bool().unwrap_or(false),
        };
        self.close_page(id.into(), true).await?;
        if !item.url.starts_with("devtools://") {
            self.0.tabs.record_closed(item)?;
        }
        Ok(())
    }
    async fn finalize_closed_tab(
        &self,
        token: &str,
        item: &ClosedTab,
        target: &RestoredTarget,
    ) -> Result<Value> {
        self.0.tabs.label(&target.id, &item.label)?;
        // Access was persisted before the replacement target was published.
        if !target.native && target.url != "about:blank" {
            let (_activity, mut page) = self.page_session(&target.id, true).await?;
            page.navigate(&target.url).await?;
        }
        let mut result = self.summary(&target.id, true).await?;
        self.0.tabs.operator_select(token, &target.id)?;
        if !self.0.tabs.consume_closed(item)? {
            return Err(BrowserError::Protocol);
        }
        result["reopened"] = json!(true);
        Ok(result)
    }

    async fn restore_target(&self, item: &ClosedTab) -> Result<RestoredTarget> {
        let (url, native) = restore_closed_url(item)?;
        let target_url = if native { "chrome://newtab/" } else { "" };
        let (id, ready) = self
            .create_target(target_url, true, Some(item.agent_access))
            .await?;
        if ready != native {
            return Err(BrowserError::Protocol);
        }
        Ok(RestoredTarget { id, url, native })
    }

    pub async fn operator_reopen(&self, token: &str) -> Result<Value> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let item = self
            .0
            .tabs
            .last_closed()?
            .ok_or(BrowserError::NoClosedTab)?;
        let target = self.restore_target(&item).await?;
        let result = self.finalize_closed_tab(token, &item, &target).await;
        if result.is_err() {
            let _ = self.close_page(target.id, true).await;
        }
        result
    }
    pub async fn operator_access(
        &self,
        token: &str,
        page: Option<&str>,
        allowed: bool,
    ) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        if let Some(id) = page {
            self.ensure().await?;
            if !self.0.tabs.contains(id) {
                return Err(TabError::Missing.into());
            }
            self.0.policy.update(|p| {
                if allowed {
                    p.blocked_target_ids.remove(id);
                } else {
                    p.blocked_target_ids.insert(id.into());
                }
            })?;
        } else {
            self.0.policy.update(|p| p.agent_access_enabled = allowed)?;
        }
        Ok(())
    }
    async fn save_developer_setting(
        &self,
        client: &Cdp,
        change: DeveloperAccessChange,
        count: usize,
    ) -> Result<()> {
        if let Err(error) = self
            .0
            .policy
            .update(|policy| policy.developer_access_enabled = change.allowed)
        {
            let _ = self.sync_developer(client, change.previous).await;
            return Err(error.into());
        }
        let mut state = self.0.developer.lock().await;
        state.count = count;
        state.error.clear();
        Ok(())
    }

    async fn failed_developer_setting(
        &self,
        client: &Cdp,
        previous: bool,
        error: BrowserError,
    ) -> Result<()> {
        let _ = self.sync_developer(client, previous).await;
        self.0.developer.lock().await.error =
            "Chromium developer-mode synchronization failed".into();
        Err(error)
    }

    async fn apply_developer_transition(
        &self,
        client: &Cdp,
        change: DeveloperAccessChange,
    ) -> Result<()> {
        match self.sync_developer(client, change.allowed).await {
            Ok(count) => self.save_developer_setting(client, change, count).await,
            Err(error) => {
                self.failed_developer_setting(client, change.previous, error)
                    .await
            }
        }
    }

    pub async fn operator_developer(&self, token: &str, allowed: bool) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let client = self.ensure().await?;
        let previous = self.0.policy.snapshot()?.developer_access_enabled;
        if previous == allowed {
            return Ok(());
        }
        self.apply_developer_transition(&client, DeveloperAccessChange { previous, allowed })
            .await
    }
    fn cookie_deletion_args(cookie: &Value) -> Result<Value> {
        let (Some(name), Some(domain), Some(path)) = (
            cookie["name"].as_str(),
            cookie["domain"].as_str(),
            cookie["path"].as_str(),
        ) else {
            return Err(BrowserError::Protocol);
        };
        Ok(json!({"name":name,"domain":domain,"path":path}))
    }

    async fn delete_app_cookies(page: &PageSession, raw_url: &str) -> Result<()> {
        let reply = page
            .call("Network.getCookies", json!({"urls":[raw_url]}))
            .await?;
        let cookies = reply["cookies"].as_array().ok_or(BrowserError::Protocol)?;
        for cookie in cookies {
            let args = Self::cookie_deletion_args(cookie)?;
            page.call("Network.deleteCookies", args).await?;
        }
        Ok(())
    }

    pub async fn operator_clean_app(&self, token: &str, id: &str) -> Result<()> {
        self.0.tabs.selected(token)?;
        let info = self.summary(id, true).await?;
        let raw = info["url"].as_str().ok_or(BrowserError::Protocol)?;
        let url = Url::parse(raw).map_err(|_| BrowserError::Url)?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(BrowserError::Url);
        }
        let (_activity, mut page) = self.page_session(id, true).await?;
        Self::delete_app_cookies(&page, raw).await?;
        page.call(
            "Storage.clearDataForOrigin",
            json!({
                "origin":url.origin().ascii_serialization(),"storageTypes":"all"
            }),
        )
        .await?;
        page.reload().await?;
        Ok(())
    }
    async fn stop_before_profile_reset(&self) -> Result<()> {
        self.0.policy.update(|policy| {
            policy.agent_access_enabled = false;
            policy.developer_access_enabled = false;
        })?;
        self.stop_downloads().await;
        self.0.lifecycle.hard_stop().await?;
        let state = self.0.lifecycle.process_state().await?;
        if state.running || !state.manually_stopped {
            return Err(BrowserError::ProfileReset);
        }
        self.0.sessions.lock().await.clear();
        self.0.tabs.clear_history()?;
        self.0.extensions.clear()?;
        Ok(())
    }

    async fn start_after_profile_reset(&self) -> Result<()> {
        let owner = self.clone();
        self.0
            .lifecycle
            .start(move || {
                launch::write_manifest(
                    &owner.0.settings.profile_dir,
                    &owner.0.policy,
                    &owner.0.extensions,
                )
                .map_err(|_| ControlError::Prepare)?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    async fn restart_after_profile_reset(&self, token: &str) -> Result<()> {
        self.0
            .policy
            .update(|policy| policy.blocked_target_ids.clear())?;
        self.start_after_profile_reset().await?;
        self.ensure().await?;
        let tabs = self.0.tabs.summaries(&self.0.policy.snapshot()?, true)?;
        if tabs.is_empty() {
            self.new_target("chrome://newtab/", true).await?;
        }
        self.0.tabs.operator_reselect(token)?;
        Ok(())
    }

    pub async fn operator_clean_browser(&self, token: &str) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        // Explicit human reset only: no automatic profile deletion on startup.
        let paths = ProfileResetPaths::from_settings(&self.0.settings, &self.0.workspace)?;
        paths.validate_targets()?;
        self.stop_before_profile_reset().await?;
        self.0.cookie_timers.lock().await.clear();
        paths.recreate().await?;
        self.restart_after_profile_reset(token).await
    }
    pub async fn shutdown(&self) {
        self.stop_downloads().await;
        self.0.lifecycle.shutdown().await;
        self.0.sessions.lock().await.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_supported_navigation_schemes_are_admitted() {
        for value in [
            "https://example.test",
            "http://localhost:8000",
            "chrome://extensions/",
            "chrome://settings",
            "chrome://version",
        ] {
            assert!(navigation_url(value).is_ok(), "{value}");
        }
    }

    #[test]
    fn unsupported_navigation_schemes_are_rejected() {
        for value in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,test",
            "chrome://flags",
            "about:blank",
            "relative/path",
        ] {
            assert!(navigation_url(value).is_err(), "{value}");
        }
    }
}
