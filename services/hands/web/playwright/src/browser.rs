//! Native browser owner. It shares the existing Chromium process and profile,
//! and does not create another container or browser context.
use crate::{
    cdp::{Cdp, CdpError},
    control::{Control, ControlError},
    download::{DownloadError, DownloadWorker, Downloads},
    files::{FileError, Workspace},
    launch,
    lifecycle::{Lifecycle, LifecycleError},
    page::{PageConnection, PageError, PageSession},
    policy::{ColorScheme, Extensions, PolicyError, PolicyStore, TabPolicy},
    settings::Settings,
    tabs::{Activity, ClosedTab, IDLE_TARGET_URL, TabError, Tabs, TargetInfo},
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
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

impl BrowserError {
    fn at_snapshot_stage(self, stage: &'static str) -> Self {
        // Caller-state denials retain their original expected/rejection mapping.
        if matches!(
            self,
            Self::Policy(
                PolicyError::AgentDisabled
                    | PolicyError::DeveloperDisabled
                    | PolicyError::PageLocked
                    | PolicyError::Invalid
            ) | Self::Tab(
                TabError::Missing
                    | TabError::Closing
                    | TabError::Limit(_)
                    | TabError::Label
                    | TabError::Operator
            ) | Self::Page(PageError::Input | PageError::StaleRef | PageError::Overlay)
        ) {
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
            Self::Cdp(CdpError::Deadline) | Self::Page(PageError::Cdp(CdpError::Deadline)) => {
                "cdp_deadline"
            }
            Self::Cdp(CdpError::Disconnected)
            | Self::Page(PageError::Cdp(CdpError::Disconnected)) => "cdp_disconnected",
            Self::Cdp(CdpError::Rejected(_))
            | Self::Page(PageError::Cdp(CdpError::Rejected(_))) => "cdp_rejected",
            Self::Cdp(_) | Self::Page(PageError::Cdp(_)) => "cdp_protocol",
            Self::Page(PageError::Evaluation) => "javascript_exception",
            Self::Page(PageError::Protocol) | Self::Protocol => "invalid_result",
            Self::Page(PageError::LoadTimeout) => "load_deadline",
            Self::Page(PageError::EventLoss) => "event_loss",
            Self::Page(PageError::Worker) | Self::Worker => "worker_stopped",
            Self::Lifecycle(_) => "browser_lifecycle",
            Self::Control(_) => "browser_control",
            Self::Policy(_) => "policy",
            Self::Tab(_) => "target_state",
            Self::File(_) | Self::Download(_) => "workspace",
            Self::Url => "invalid_url",
            Self::DeveloperSync => "developer_sync",
            Self::NoClosedTab => "missing_history",
            Self::ProfileReset => "profile_reset",
            Self::Page(PageError::Navigation(_)) => "navigation",
            Self::Page(PageError::StaleRef | PageError::Overlay | PageError::Input) => {
                "caller_state"
            }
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

pub fn navigation_url(value: &str) -> Result<String> {
    let value = value.trim();
    if matches!(
        value,
        "chrome://extensions"
            | "chrome://extensions/"
            | "chrome://settings"
            | "chrome://settings/"
            | "chrome://newtab"
            | "chrome://newtab/"
            | "chrome://version"
            | "chrome://version/"
    ) {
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

impl Browser {
    pub fn new(settings: Settings) -> Result<Self> {
        let control = Control::new(&settings.control_url, settings.control_token.clone())?;
        let lifecycle = Lifecycle::new(settings.endpoint.clone(), control, settings.deadlines);
        let policy = PolicyStore::open(&settings.profile_dir)?;
        let extensions = Extensions::open(&settings.profile_dir, &settings.workspace)?;
        let workspace = Workspace::new(&settings.workspace)?;
        Ok(Self(Arc::new(Inner {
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
            operator_changes: Mutex::new(()),
            developer: Mutex::new(DeveloperState::default()),
        })))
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
        let mut usable = false;
        if reachable && let Some(client) = self.0.lifecycle.attached() {
            usable = client
                .call("Browser.getVersion", json!({}), Duration::from_secs(2))
                .await
                .is_ok();
            if usable {
                self.refresh(&client).await?;
            }
        }
        let policy = self.0.policy.snapshot()?;
        let pages = if usable {
            self.0.tabs.summaries(&policy, false)?
        } else {
            Vec::new()
        };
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
            "running":remote.running&&reachable&&usable,
            "process_running":remote.running,"manually_stopped":remote.manually_stopped,
            "cdp_reachable":reachable,"context_usable":usable,
            "agent_access_enabled":policy.agent_access_enabled,
            "developer_access_enabled":policy.developer_access_enabled,
            "developer_access_effective":policy.agent_access_enabled&&policy.developer_access_enabled,
            "developer_backend":"cdp","developer_backend_connected":reachable,
            "headless":false,"browser":"chromium",
            "capabilities":{"set_viewport":true,"set_theme":true,"remote_devtools":true},
            "color_scheme":policy.color_scheme,
            "locale":launch::LOCALE,"accept_language":launch::ACCEPT_LANGUAGE,
            "display":launch::DISPLAY,"xvfb_enabled":true,"timezone":self.0.settings.timezone,
            "posix_locale":launch::POSIX_LOCALE,"chromium_args":launch::chromium_args(std::path::Path::new("/dev/dri")),
            "executable_path":self.0.settings.executable_path,"profile_dir":self.0.settings.profile_dir,
            "dev_extensions":self.0.extensions.items()?,
            "managed_user_scripts_extension_count":managed_count,"user_scripts_follow_developer_access":true,
            "user_scripts_sync_error":sync_error,"observed":observed,
            "tab_policy":policy.tab_policy,"page_count":pages.len(),"pages":pages
        }))
    }
    async fn observed_runtime(&self, pages: &[Value]) -> Value {
        let Some(id) = pages
            .iter()
            .find(|p| p["agent_access"] == true)
            .and_then(|p| p["page_id"].as_str())
        else {
            return json!({});
        };
        let connection = self
            .0
            .sessions
            .lock()
            .await
            .get(id)
            .and_then(|slot| slot.connection.get())
            .cloned();
        let Some(connection) = connection else {
            return json!({});
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            let page = connection.operation().await;
            page.evaluate(include_str!("scripts/observed.js")).await
        })
        .await
        .ok()
        .and_then(|r| r.ok())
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

    async fn attach_page(&self, client: &Cdp, id: &str) -> Result<Arc<PageConnection>> {
        let slot = {
            let mut sessions = self.0.sessions.lock().await;
            if !client.alive() {
                return Err(CdpError::Disconnected.into());
            }
            if let Some(slot) = sessions.get(id).filter(|s| {
                s.client.same_connection(client)
                    && !s.gone.load(Ordering::Acquire)
                    && s.connection
                        .get()
                        .is_none_or(|connection| connection.matches(client))
            }) {
                slot.clone()
            } else {
                let slot = Arc::new(PageSlot::new(client.clone()));
                sessions.insert(id.into(), slot.clone());
                slot
            }
        };
        if let Some(connection) = slot.connection.get() {
            if slot.gone.load(Ordering::Acquire) {
                return Err(TabError::Missing.into());
            }
            if !connection.matches(client) {
                return Err(CdpError::Disconnected.into());
            }
            return Ok(connection.clone());
        }
        // The OnceCell initializer must outlive a cancelled waiter. In
        // particular the idle monitor has a shorter deadline than attach.
        // Otherwise dropping its future abandons the in-flight attachment
        // and a foreground caller can start a second one for the same tab.
        let owner = self.clone();
        let client = client.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let connection = slot
                .connection
                .get_or_try_init(|| async {
                    if slot.gone.load(Ordering::Acquire) {
                        return Err(BrowserError::Tab(TabError::Missing));
                    }
                    let connection =
                        PageConnection::attach(client.clone(), id, owner.0.settings.timeout)
                            .await?;
                    let session = connection.operation().await;
                    let scheme = owner.0.policy.snapshot()?.color_scheme;
                    session
                        .call(
                            "Emulation.setEmulatedMedia",
                            json!({"features":media_features(scheme)}),
                        )
                        .await?;
                    drop(session);
                    if slot.gone.load(Ordering::Acquire) {
                        connection.target_closed();
                        return Err(BrowserError::Tab(TabError::Missing));
                    }
                    Ok::<_, BrowserError>(connection)
                })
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
        })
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
    async fn create_target(
        &self,
        url: &str,
        operator: bool,
        restore_access: Option<bool>,
    ) -> Result<(String, bool)> {
        let _lock = self.0.tab_changes.lock().await;
        if !operator {
            self.0.policy.snapshot()?.require_agent("")?;
        }
        let client = self.ensure().await?;
        let policy = self.0.policy.snapshot()?;
        if !operator {
            policy.require_agent("")?;
        }
        if restore_access.is_none()
            && let Some(id) = self.0.tabs.reusable(url)?
        {
            if !operator {
                policy.require_agent(&id)?;
            }
            return Ok((id, true));
        }
        let _reserved = self.0.tabs.reserve(&policy.tab_policy)?;
        // Chromium owns the New Tab document. Starting it directly avoids
        // aborting a provisional about:blank -> chrome://newtab navigation.
        let native_new_tab = matches!(url, "chrome://newtab" | "chrome://newtab/");
        let target_url = if native_new_tab {
            "chrome://newtab/"
        } else {
            "about:blank"
        };
        let inventory = self.0.inventory.lock().await;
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
        if restore_access == Some(false)
            && let Err(error) = self.0.policy.update(|p| {
                p.blocked_target_ids.insert(id.clone());
            })
        {
            let _ = self
                .close_target_locked(&client, &id, self.0.settings.timeout, None)
                .await;
            return Err(error.into());
        }
        drop(inventory);
        if let Err(error) = self.refresh(&client).await {
            let _ = self
                .close_target(&client, &id, self.0.settings.timeout)
                .await;
            return Err(error);
        }
        if let Err(error) = self.0.tabs.summary(&id, &policy, operator) {
            let _ = self
                .close_target(&client, &id, self.0.settings.timeout)
                .await;
            return Err(error.into());
        }
        // A real replacement has been confirmed. Failure to retire the
        // inert page must not turn a successfully created tab into a
        // failed creation (and invite duplicate user retries).
        if let Err(error) = self.retire_idle_target(&client, &id).await {
            eprintln!("Chromium idle page retirement failed: {error}");
        }
        // The target may be published before internal navigation commits.
        // Its frame stream displays it; do not dispatch a second goto.
        Ok((id, native_new_tab))
    }

    pub async fn open(&self, url: String, page_id: String) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            let url = navigation_url(&url)?;
            owner.0.policy.snapshot()?.require_agent(&page_id)?;
            let _global = owner.0.tabs.acquire("")?;
            let (id, reused) = if page_id.is_empty() {
                owner.new_target(&url, false).await?
            } else {
                (page_id, false)
            };
            let (_activity, mut page) = owner.page_session(&id, false).await?;
            if reused {
                page.call("Page.bringToFront", json!({})).await?;
                drop(page);
                return owner.summary(&id, false).await;
            }
            let status = page.navigate(&url).await?;
            drop(page);
            let mut result = owner.summary(&id, false).await?;
            result["http_status"] = json!(status);
            Ok(result)
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }
    pub async fn snapshot(
        &self,
        page_id: String,
        text_limit: Option<usize>,
        element_limit: Option<usize>,
    ) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            let (_activity, page_operation) = owner
                .page_session(&page_id, false)
                .await
                .map_err(|error| error.at_snapshot_stage("acquire"))?;
            let max_text = owner.0.settings.max_snapshot_text_chars;
            let max_elements = owner.0.settings.max_snapshot_elements;
            // Keep the existing page lock while using a short-lived target
            // socket for the DOM snapshot, never the global browser channel.
            let cdp = Cdp::connect_page(
                &owner.0.settings.endpoint,
                &page_id,
                owner.0.settings.timeout,
            )
            .await
            .map_err(|error| BrowserError::from(error).at_snapshot_stage("connect"))?;
            let data = PageSession::snapshot(
                &cdp,
                owner.0.settings.timeout,
                text_limit.unwrap_or(max_text).min(max_text),
                element_limit.unwrap_or(max_elements).min(max_elements),
            )
            .await
            .map_err(|error| BrowserError::from(error).at_snapshot_stage("evaluate"))?;
            drop(page_operation);
            let mut result = owner
                .summary(&page_id, false)
                .await
                .map_err(|error| error.at_snapshot_stage("summary"))?;
            // If the operator revoked access while the snapshot ran, do not
            // expose the collected page content.
            owner
                .0
                .policy
                .snapshot()
                .and_then(|policy| policy.require_agent(&page_id))
                .map_err(|error| BrowserError::from(error).at_snapshot_stage("policy"))?;
            let fields = data
                .as_object()
                .ok_or_else(|| BrowserError::Protocol.at_snapshot_stage("normalize"))?;
            for key in ["text", "text_truncated", "elements", "element_count"] {
                result[key] = fields
                    .get(key)
                    .ok_or_else(|| BrowserError::Protocol.at_snapshot_stage("normalize"))?
                    .clone();
            }
            Ok(result)
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }
    pub async fn interact(&self, page_id: String, action: Interaction) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            let (_activity, mut page) = owner.page_session(&page_id, false).await?;
            let mut fields = json!({});
            match action {
                Interaction::Click { reference } => {
                    page.click(&reference, owner.0.settings.click_timeout)
                        .await?;
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                Interaction::Fill {
                    reference,
                    value,
                    press_enter,
                } => {
                    page.fill(&reference, &value, press_enter).await?;
                    if press_enter {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                    }
                }
                Interaction::Press { reference, key } => {
                    page.press(&reference, &key).await?;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Interaction::Select { reference, value } => {
                    fields["selected"] = page.select_option(&reference, &value).await?;
                }
                Interaction::Upload {
                    reference,
                    workspace_path,
                } => {
                    let source = owner.0.workspace.existing_file(&workspace_path)?;
                    page.upload(&reference, &source).await?;
                    fields["workspace_path"] = json!(owner.0.workspace.relative(&source)?);
                }
                Interaction::Viewport { width, height } => {
                    fields["viewport"] = page.set_viewport(width, height).await?;
                    if let (Some(w), Some(h)) = (
                        fields["viewport"]["width"].as_f64(),
                        fields["viewport"]["height"].as_f64(),
                    ) {
                        fields["viewport_revision"] =
                            json!(owner.0.tabs.confirm_viewport(&page_id, w, h)?);
                    }
                    fields["requested_viewport"] = json!({"width":width,"height":height});
                }
                Interaction::Wait {
                    state,
                    timeout_seconds,
                } => {
                    if !timeout_seconds.is_finite()
                        || timeout_seconds <= 0.
                        || timeout_seconds > 120.
                    {
                        return Err(PageError::Input.into());
                    }
                    page.wait(
                        &state.trim().to_ascii_lowercase(),
                        Duration::from_secs_f64(timeout_seconds),
                    )
                    .await?;
                }
                Interaction::Back => page.back().await?,
                Interaction::Reload => {
                    fields["http_status"] = json!(page.reload().await?);
                }
            }
            drop(page);
            let mut summary = owner.summary(&page_id, false).await?;
            owner.0.policy.snapshot()?.require_agent(&page_id)?;
            for (key, value) in fields.as_object().expect("object fields") {
                summary[key] = value.clone();
            }
            Ok(summary)
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }
    pub async fn screenshot(
        &self,
        page_id: String,
        workspace_path: String,
        full_page: bool,
        overwrite: bool,
    ) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            owner.0.workspace.destination(&workspace_path, overwrite)?;
            // Retain the established policy checks, active-tab protection and
            // per-page operation guard while the image is captured. This also
            // serializes screenshots with navigation and other page actions.
            let (_activity, _page_operation) = owner.page_session(&page_id, false).await?;
            // Only the image RPC uses a dedicated page socket; large PNG replies
            // must not contend with the shared browser-wide CDP connection.
            // Never retry an uncertain capture or restart Chromium.
            let cdp = Cdp::connect_page(
                &owner.0.settings.endpoint,
                &page_id,
                owner.0.settings.timeout,
            )
            .await?;
            let bytes = PageSession::screenshot(&cdp, owner.0.settings.timeout, full_page).await?;
            owner.0.policy.snapshot()?.require_agent(&page_id)?;
            let store = owner.0.workspace.clone();
            Ok(tokio::task::spawn_blocking(move || {
                store.publish(
                    &workspace_path,
                    bytes.as_slice(),
                    overwrite,
                    32 * 1024 * 1024,
                )
            })
            .await
            .map_err(|_| BrowserError::Worker)??)
        })
        .await
        .map_err(|_| BrowserError::Worker)?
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
            let target = if workspace_path.trim().is_empty() {
                None
            } else {
                Some(owner.0.workspace.destination(&workspace_path, overwrite)?)
            };
            let (_activity, page) = owner.page_session(&page_id, false).await?;
            let store = owner
                .0
                .downloads
                .lock()
                .await
                .as_ref()
                .filter(|w| !w.task.is_finished())
                .map(|w| w.store.clone())
                .ok_or(DownloadError::Lost)?;
            let frames = page.frame_ids().await?;
            let mut events = page.download_events();
            let until = tokio::time::Instant::now() + owner.0.settings.timeout;
            page.click(&reference, owner.0.settings.click_timeout)
                .await?;
            let guid = store.wait_begin(&mut events, &frames, until).await?;
            let saved = store.completed(&guid, until).await?;
            owner.0.policy.snapshot()?.require_agent(&page_id)?;
            let mut result = saved.info;
            if let Some(target) = target {
                let path = result["path"]
                    .as_str()
                    .ok_or(BrowserError::Protocol)?
                    .to_owned();
                let destination = owner.0.workspace.relative(&target)?;
                if destination != path {
                    let store = owner.0.workspace.clone();
                    result = tokio::task::spawn_blocking(move || {
                        store.move_completed(&path, &destination, overwrite)
                    })
                    .await
                    .map_err(|_| BrowserError::Worker)??;
                }
            }
            result["suggested_filename"] = json!(saved.suggested_filename);
            Ok(result)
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

    pub async fn close_all(&self, operator: bool) -> Result<Value> {
        if !operator {
            self.0.policy.snapshot()?.require_agent("")?;
        }
        self.ensure().await?;
        let items = self
            .0
            .tabs
            .summaries(&self.0.policy.snapshot()?, operator)?;
        // Do not partially close the collection if a tab is already locked.
        if !operator {
            for item in &items {
                self.0
                    .policy
                    .snapshot()?
                    .require_agent(item["page_id"].as_str().ok_or(BrowserError::Protocol)?)?;
            }
        }
        let mut count = 0;
        for item in items {
            self.close_page(
                item["page_id"]
                    .as_str()
                    .ok_or(BrowserError::Protocol)?
                    .into(),
                operator,
            )
            .await?;
            count += 1;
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
    /// Keep a headful Chromium window alive while the managed inventory is
    /// empty. Serialize create/close with refresh, including temporary
    /// developer pages, so two final-page closures cannot race.
    async fn close_target_locked(
        &self,
        client: &Cdp,
        id: &str,
        deadline: Duration,
        retire_for: Option<&str>,
    ) -> Result<()> {
        let (targets, other) = self.read_targets(client).await?;
        if let Some(replacement) = retire_for {
            // The marker is an internal reserved URL, not permission to
            // close a page whose navigation changed since our last read.
            if !targets
                .iter()
                .any(|t| t.target_id == id && t.default_page(&other) && t.idle())
                || !targets
                    .iter()
                    .any(|t| t.target_id == replacement && t.default_page(&other) && !t.idle())
            {
                return Ok(());
            }
        }
        if !targets
            .iter()
            .any(|t| t.target_id == id && t.default_page(&other))
        {
            return Err(TabError::Missing.into());
        }
        if !targets
            .iter()
            .any(|t| t.target_id != id && t.default_page(&other))
        {
            let result = client
                .call(
                    "Target.createTarget",
                    json!({"url":IDLE_TARGET_URL,"background":true}),
                    deadline,
                )
                .await?;
            let idle_id = result["targetId"].as_str().ok_or(BrowserError::Protocol)?;
            if idle_id == id {
                return Err(BrowserError::Protocol);
            }
            // The target may initially report about:blank. Do not publish
            // it, or close the last real tab, before the marker commits.
            tokio::time::timeout(deadline.min(Duration::from_secs(5)), async {
                loop {
                    let (targets, other) = self.read_targets(client).await?;
                    if targets
                        .iter()
                        .any(|t| t.target_id == idle_id && t.default_page(&other) && t.idle())
                    {
                        return Ok::<_, BrowserError>(());
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .map_err(|_| PageError::LoadTimeout)??;
        }
        let result = client
            .call("Target.closeTarget", json!({"targetId":id}), deadline)
            .await?;
        if result["success"] != true {
            return Err(BrowserError::Protocol);
        }
        // The acknowledgment can precede actual destruction. Confirm against
        // physical targets, not the filtered logical tab list.
        tokio::time::timeout(deadline.min(Duration::from_secs(5)), async {
            loop {
                let (targets, other) = self.read_targets(client).await?;
                if !targets.iter().any(|t| t.target_id == id) {
                    self.apply_inventory(client, targets, &other).await?;
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .map_err(|_| PageError::LoadTimeout)?
    }

    async fn close_target(&self, client: &Cdp, id: &str, deadline: Duration) -> Result<()> {
        let _inventory = self.0.inventory.lock().await;
        self.close_target_locked(client, id, deadline, None).await
    }

    /// Retire the idle window only after a real replacement exists. Recheck
    /// its marker on the authoritative inventory, never close an arbitrary
    /// user page by ID remembered from an earlier connection.
    async fn retire_idle_target(&self, client: &Cdp, replacement: &str) -> Result<()> {
        let _inventory = self.0.inventory.lock().await;
        let (targets, other) = self.read_targets(client).await?;
        if !targets
            .iter()
            .any(|t| t.target_id == replacement && t.default_page(&other) && !t.idle())
        {
            return Ok(());
        }
        for target in targets
            .iter()
            .filter(|t| t.default_page(&other) && t.idle())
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
    pub async fn close_page(&self, id: String, operator: bool) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move {
            let _lock = owner.0.tab_changes.lock().await;
            if !operator {
                owner.0.policy.snapshot()?.require_agent(&id)?;
            }
            let client = owner.ensure().await?;
            let lease = owner.0.tabs.close_lease(&id)?;
            if !operator {
                owner.0.policy.snapshot()?.require_agent(&id)?;
            }
            owner
                .close_target(&client, &id, owner.0.settings.timeout)
                .await?;
            lease.commit()?;
            if let Some(connection) = owner.0.sessions.lock().await.remove(&id) {
                connection.target_closed();
            }
            Ok(json!({"page_id":id,"closed":true}))
        })
        .await
        .map_err(|_| BrowserError::Worker)?
    }
    pub async fn cleanup_idle(&self) -> Result<usize> {
        let policy = self.0.policy.snapshot()?;
        if !policy.tab_policy.idle_close_enabled
            || self.0.lifecycle.process_state().await?.manually_stopped
        {
            return Ok(0);
        }
        let client = self.ensure().await?;
        // Register observed targets outside the tab-mutation and inventory
        // locks. A hung background renderer must not stall foreground input.
        let items = self.0.tabs.summaries(&policy, true)?;
        stream::iter(items)
            .for_each_concurrent(4, |item| {
                let client = client.clone();
                async move {
                    let Some(id) = item["page_id"].as_str() else {
                        return;
                    };
                    if let Ok(Ok(connection)) =
                        tokio::time::timeout(Duration::from_secs(3), self.attach_page(&client, id))
                            .await
                        && !connection.activity_monitored()
                    {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(3),
                            connection.monitor_activity(self.0.tabs.clone(), id.into()),
                        )
                        .await;
                    }
                }
            })
            .await;
        let _lock = self.0.tab_changes.lock().await;
        // A lifecycle transition may have replaced the connection while
        // background registration ran. Never close targets on an old socket.
        if !self
            .0
            .lifecycle
            .attached()
            .is_some_and(|c| c.same_connection(&client))
        {
            return Ok(0);
        }
        let mut removed = 0;
        for lease in self
            .0
            .tabs
            .idle_candidates(&policy.tab_policy, Instant::now())?
        {
            if !self
                .0
                .sessions
                .lock()
                .await
                .get(lease.id())
                .and_then(|slot| slot.connection.get())
                .is_some_and(|c| c.activity_monitored())
            {
                continue;
            }
            let id = lease.id().to_owned();
            self.close_target(&client, &id, self.0.settings.timeout)
                .await?;
            lease.commit()?;
            if let Some(connection) = self.0.sessions.lock().await.remove(&id) {
                connection.target_closed();
            }
            removed += 1;
        }
        Ok(removed)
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
    async fn initialize_developer(&self, client: &Cdp) {
        let mut state = self.0.developer.lock().await;
        if state
            .connection
            .as_ref()
            .is_some_and(|c| c.same_connection(client))
        {
            return;
        }
        state.connection = Some(client.clone());
        let enabled = match self.0.policy.snapshot() {
            Ok(p) => p.developer_access_enabled,
            Err(_) => {
                state.error = "Chromium developer-mode policy unavailable".into();
                return;
            }
        };
        match self.sync_developer(client, enabled).await {
            Ok(count) => {
                state.count = count;
                state.error.clear();
            }
            Err(_) => {
                state.error = "Chromium developer-mode synchronization failed".into();
            }
        }
    }

    async fn sync_developer(&self, client: &Cdp, enabled: bool) -> Result<usize> {
        // Do not call ensure() recursively while the connection is being
        // initialized. A transient extension tab is owned by this operation.
        let deadline = self.0.settings.developer_sync_timeout;
        let existing = self.0.tabs.reusable("chrome://extensions/")?;
        let (id, created) = match existing {
            Some(id) => (id, false),
            None => {
                let _reserved = self.0.tabs.reserve(&self.0.policy.snapshot()?.tab_policy)?;
                let result = client
                    .call(
                        "Target.createTarget",
                        json!({"url":"about:blank"}),
                        deadline,
                    )
                    .await?;
                (
                    result["targetId"]
                        .as_str()
                        .ok_or(BrowserError::Protocol)?
                        .to_owned(),
                    true,
                )
            }
        };
        let connection = PageConnection::attach(client.clone(), id.clone(), deadline).await;
        let outcome = match &connection {
            Ok(connection) => tokio::time::timeout(deadline, async {
                let mut page = connection.operation().await;
                page.navigate("chrome://extensions/").await?;
                let result = page
                    .evaluate_with(
                        include_str!("scripts/developer_sync.js"),
                        &json!({"enabled":enabled,"extensionIds":null,"updateProfileMode":true}),
                    )
                    .await?;
                let extensions = result["extensions"]
                    .as_array()
                    .ok_or(BrowserError::DeveloperSync)?;
                if extensions.iter().any(|e| e["ok"] != true) {
                    return Err(BrowserError::DeveloperSync);
                }
                let ids = result["eligibleExtensionIds"]
                    .as_array()
                    .ok_or(BrowserError::DeveloperSync)?;
                Ok::<_, BrowserError>(ids.len())
            })
            .await
            .unwrap_or(Err(BrowserError::DeveloperSync)),
            Err(_) => Err(BrowserError::DeveloperSync),
        };
        if created {
            self.close_target(client, &id, deadline).await?;
            if let Ok(connection) = &connection {
                connection.target_closed();
            }
        }
        drop(connection);
        self.refresh(client).await?;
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
        let policy = self.0.policy.snapshot()?;
        let (viewport, viewport_revision) = self.0.tabs.viewport_state(&selected);
        let (width, height) = viewport.unwrap_or((launch::VIEWPORT_WIDTH, launch::VIEWPORT_HEIGHT));
        Ok(json!({
            "control":"shared","running":!remote.manually_stopped&&self.0.lifecycle.attached().is_some(),"manually_stopped":remote.manually_stopped,
            "selected_page_id":selected,"pages":items,"page_count":items.len(),"operator_count":self.0.tabs.operator_count()?,
            "agent_access_enabled":policy.agent_access_enabled,"developer_access_enabled":policy.developer_access_enabled,
            "developer_access_effective":policy.agent_access_enabled&&policy.developer_access_enabled,"developer_backend":"cdp",
            "can_reopen_closed_tab":self.0.tabs.last_closed()?.is_some(),
            "capabilities":{"set_viewport":true,"set_theme":true,"remote_devtools":true,"correlated_restore":true,"correlated_selection":true,"connection_info":true,"correlated_refresh":true},
            "color_scheme":policy.color_scheme,"viewport":{"width":width,"height":height},"viewport_revision":viewport_revision,
            "screen":{"width":launch::SCREEN_WIDTH,"height":launch::SCREEN_HEIGHT}
        }))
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
        let (_activity, mut page) = self.page_session(&id, true).await?;
        let status = if reused {
            page.call("Page.bringToFront", json!({})).await?;
            None
        } else {
            page.navigate(&url).await?
        };
        drop(page);
        self.0.tabs.operator_select(token, &id)?;
        let mut result = self.summary(&id, true).await?;
        result["http_status"] = json!(status);
        Ok(result)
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
    pub async fn operator_reopen(&self, token: &str) -> Result<Value> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let item = self
            .0
            .tabs
            .last_closed()?
            .ok_or(BrowserError::NoClosedTab)?;
        let url = if item.url == "about:blank" {
            item.url.clone()
        } else if matches!(
            item.url.as_str(),
            "chrome://new-tab-page/" | "chrome://new-tab-page-third-party/"
        ) {
            "chrome://newtab/".into()
        } else {
            navigation_url(&item.url)?
        };
        let native_new_tab = matches!(
            url.as_str(),
            "chrome://newtab" | "chrome://newtab/" | "chrome://new-tab-page/"
        );
        let target_url = if native_new_tab {
            "chrome://newtab/"
        } else {
            ""
        };
        let (id, ready) = self
            .create_target(target_url, true, Some(item.agent_access))
            .await?;
        if ready != native_new_tab {
            return Err(BrowserError::Protocol);
        }
        let result = async {
            self.0.tabs.label(&id, &item.label)?;
            // Access was persisted before the new target was registered.
            if !native_new_tab && url != "about:blank" {
                let (_activity, mut page) = self.page_session(&id, true).await?;
                page.navigate(&url).await?;
            }
            let mut result = self.summary(&id, true).await?;
            self.0.tabs.operator_select(token, &id)?;
            if !self.0.tabs.consume_closed(&item)? {
                return Err(BrowserError::Protocol);
            }
            result["reopened"] = json!(true);
            Ok::<_, BrowserError>(result)
        }
        .await;
        if result.is_err() {
            let _ = self.close_page(id, true).await;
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
    pub async fn operator_developer(&self, token: &str, allowed: bool) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let client = self.ensure().await?;
        let previous = self.0.policy.snapshot()?.developer_access_enabled;
        if previous == allowed {
            return Ok(());
        }
        let result = self.sync_developer(&client, allowed).await;
        match result {
            Ok(count) => {
                if let Err(error) = self
                    .0
                    .policy
                    .update(|p| p.developer_access_enabled = allowed)
                {
                    let _ = self.sync_developer(&client, previous).await;
                    return Err(error.into());
                }
                let mut state = self.0.developer.lock().await;
                state.count = count;
                state.error.clear();
                Ok(())
            }
            Err(error) => {
                let _ = self.sync_developer(&client, previous).await;
                self.0.developer.lock().await.error =
                    "Chromium developer-mode synchronization failed".into();
                Err(error)
            }
        }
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
        let cookies = page
            .call("Network.getCookies", json!({"urls":[raw]}))
            .await?;
        for cookie in cookies["cookies"]
            .as_array()
            .ok_or(BrowserError::Protocol)?
        {
            let (Some(name), Some(domain), Some(path)) = (
                cookie["name"].as_str(),
                cookie["domain"].as_str(),
                cookie["path"].as_str(),
            ) else {
                return Err(BrowserError::Protocol);
            };
            page.call(
                "Network.deleteCookies",
                json!({"name":name,"domain":domain,"path":path}),
            )
            .await?;
        }
        page.call(
            "Storage.clearDataForOrigin",
            json!({"origin":url.origin().ascii_serialization(),"storageTypes":"all"}),
        )
        .await?;
        page.reload().await?;
        Ok(())
    }
    pub async fn operator_clean_browser(&self, token: &str) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        // This is the existing explicit human-operator reset action, never
        // a migration/startup/idle cleanup action.
        let profile = self.0.settings.profile_dir.clone();
        let parent = profile
            .parent()
            .ok_or(BrowserError::ProfileReset)?
            .to_path_buf();
        if profile.file_name().is_none()
            || parent == std::path::Path::new("/")
            || parent.starts_with(self.0.workspace.root())
            || self.0.workspace.root().starts_with(&parent)
            || self.0.settings.transfer_dir.starts_with(&parent)
            || parent
                .canonicalize()
                .map_err(|_| BrowserError::ProfileReset)?
                != parent
            || profile
                .canonicalize()
                .map_err(|_| BrowserError::ProfileReset)?
                != profile
        {
            return Err(BrowserError::ProfileReset);
        }
        let targets = [
            profile.clone(),
            parent.join("cache"),
            parent.join("config"),
            parent.join("crash"),
        ];
        for path in &targets {
            match std::fs::symlink_metadata(path) {
                Ok(meta) if !meta.is_dir() || meta.file_type().is_symlink() => {
                    return Err(BrowserError::ProfileReset);
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(BrowserError::ProfileReset),
            }
        }
        self.0.policy.update(|p| {
            p.agent_access_enabled = false;
            p.developer_access_enabled = false;
        })?;
        self.stop_downloads().await;
        self.0.lifecycle.hard_stop().await?;
        if self.0.lifecycle.process_state().await?.running
            || !self.0.lifecycle.process_state().await?.manually_stopped
        {
            return Err(BrowserError::ProfileReset);
        }
        self.0.sessions.lock().await.clear();
        self.0.tabs.clear_history()?;
        self.0.extensions.clear()?;
        tokio::task::spawn_blocking(move || {
            for path in targets {
                match std::fs::remove_dir_all(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(BrowserError::ProfileReset),
                }
            }
            std::fs::create_dir_all(profile).map_err(|_| BrowserError::ProfileReset)
        })
        .await
        .map_err(|_| BrowserError::Worker)??;
        self.0.policy.update(|p| p.blocked_target_ids.clear())?;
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
        self.ensure().await?;
        let tabs = self.0.tabs.summaries(&self.0.policy.snapshot()?, true)?;
        if tabs.is_empty() {
            self.new_target("chrome://newtab/", true).await?;
        }
        self.0.tabs.operator_reselect(token)?;
        Ok(())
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
