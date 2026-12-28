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
            Self::Worker => "worker_stopped",
            Self::Lifecycle(_) => "browser_lifecycle",
            Self::Control(_) => "browser_control",
            Self::Policy(_)
            | Self::Tab(_)
            | Self::File(_)
            | Self::Download(_)
            | Self::Url
            | Self::DeveloperSync
            | Self::NoClosedTab
            | Self::ProfileReset
            | Self::Protocol => self.owner_failure_category(),
        }
    }

    fn owner_failure_category(&self) -> &'static str {
        match self {
            Self::Policy(_) => "policy",
            Self::Tab(_) => "target_state",
            Self::File(_) | Self::Download(_) => "workspace",
            Self::Url => "invalid_url",
            Self::DeveloperSync => "developer_sync",
            Self::NoClosedTab => "missing_history",
            Self::ProfileReset => "profile_reset",
            _ => "invalid_result",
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
    schedule: std::sync::OnceLock<briareus_scheduler::Queue>,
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

fn browser_resources(
    settings: &Settings,
) -> Result<(Lifecycle, PolicyStore, Extensions, Workspace)> {
    let lifecycle = owner_lifecycle(settings)?;
    let policy = PolicyStore::open(&settings.profile_dir)?;
    let extensions = Extensions::open(&settings.profile_dir, &settings.workspace)?;
    let workspace = Workspace::new(&settings.workspace)?;
    Ok((lifecycle, policy, extensions, workspace))
}

impl Inner {
    fn new(settings: Settings) -> Result<Self> {
        let (lifecycle, policy, extensions, workspace) = browser_resources(&settings)?;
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
            schedule: Default::default(),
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
    fn check_page_access(&self, id: &str, operator: bool) -> Result<()> {
        if !operator {
            self.0.policy.snapshot()?.require_agent(id)?;
        }
        Ok(())
    }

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

mod close;
mod developer;
mod downloads;
mod idle;
mod interactions;
mod inventory;
mod operator;
mod pages;
mod profile;
mod snapshot;
mod targets;
