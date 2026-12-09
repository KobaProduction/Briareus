//! An explicitly connected external MCP session, separate from local CDP.
//! Catalog discovery and status never initialize an external browser.
use crate::mcp::adapter::{self, Adapter};
use crate::{session_policy::Store, valkey_state::ValkeyState};
use futures_util::StreamExt;
use rmcp::{
    ServiceExt,
    model::{
        CallToolRequestParams, CallToolResult, GetPromptRequestParams, GetPromptResult, Prompt,
        ReadResourceRequestParams, ReadResourceResult, Resource, ResourceContents,
        ResourceTemplate, Tool,
    },
    service::{RoleClient, RunningService},
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, future::Future, pin::Pin, sync::Arc, time::Duration};
use thiserror::Error;
use tokio::{
    sync::Mutex,
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;
use url::Url;

type Session = RunningService<RoleClient, ()>;
const POLICY_LIMIT: usize = 64 * 1024;
const MAX_TOOLS: usize = 256;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ExternalPolicy {
    pub external_enabled: bool,
    pub external_mcp_url: String,
    pub call_timeout_seconds: u64,
    pub auto_disconnect_enabled: bool,
    pub idle_timeout_seconds: u64,
    pub profile_dir_name: String,
    pub extension_token_configured: bool,
}
impl ExternalPolicy {
    pub(crate) fn validate(&self) -> Result<()> {
        if !(1..=1800).contains(&self.call_timeout_seconds)
            || !(30..=86400).contains(&self.idle_timeout_seconds)
            || self.profile_dir_name.is_empty()
            || self.profile_dir_name.len() > 512
        {
            return Err(ExternalError::Configuration);
        }
        if self.external_mcp_url.is_empty() {
            if self.external_enabled {
                return Err(ExternalError::Configuration);
            }
        } else {
            endpoint(&self.external_mcp_url)?;
        }
        Ok(())
    }
    fn deadline(&self) -> Duration {
        Duration::from_secs(self.call_timeout_seconds)
    }
    // Changes to timeouts, idle policy, profile labels, or the informational
    // extension-token flag must not discard an already approved upstream group.
    fn same_connection(&self, other: &Self) -> bool {
        self.external_enabled == other.external_enabled
            && self.external_mcp_url == other.external_mcp_url
    }
}
fn endpoint(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| ExternalError::Configuration)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(ExternalError::Configuration);
    }
    Ok(url)
}
#[derive(Debug, Error)]
pub enum ExternalError {
    #[error("external browser configuration is unavailable or disabled")]
    Configuration,
    #[error("external browser configuration is unavailable or disabled")]
    PolicyUnavailable,
    #[error(
        "Valkey Chrome connection history is unavailable; refusing to create an untracked group"
    )]
    StateUnavailable,
    #[error(
        "an earlier Chrome group may exist; automatic reconnection is denied after a restart; administrator must recover or explicitly approve a new session"
    )]
    ManualRecoveryRequired,
    #[error(
        "a named Chrome session is configured; use browser_sessions and its session_id instead of creating a separate legacy group"
    )]
    ManagedSessionRequired,
    #[error(
        "External Playwright MCP is not connected. Check browser_sessions and use an existing session_id when a named session exists; browser_connect(mode=external) is only for the legacy connector when no named session exists"
    )]
    Disconnected,
    #[error("unknown external Playwright tool")]
    Unknown,
    #[error("invalid browser arguments for the selected backend")]
    Invalid,
    #[error(
        "An external Chrome tab is already available. Call browser_pages and pass its page_id to navigate, or set new_tab=true to explicitly create another tab."
    )]
    NewTabConfirmationRequired,
    #[error(
        "operation is not supported by the selected backend; inspect browser_status capabilities"
    )]
    Unsupported,
    #[error(
        "external page or element reference is stale or ambiguous; obtain a fresh browser_pages/snapshot"
    )]
    StaleTarget,
    #[error("external provider returned an unsupported browser response")]
    InvalidReply,
    #[error(
        "external operation returned but its target outcome could not be verified; inspect browser_pages before retrying"
    )]
    OutcomeUnverified,
    #[error(
        "external screenshot did not include inline PNG bytes; use the remote_screenshot capability"
    )]
    RemoteScreenshot,
    #[error("external screenshot could not be published to the Server workspace")]
    Workspace,
    #[error("external Playwright MCP operation timed out; outcome may be unknown")]
    Timeout,
    #[error("external Playwright MCP transport failed; outcome may be unknown")]
    Transport,
    #[error("external Playwright MCP returned an invalid catalog")]
    Protocol,
}
type Result<T> = std::result::Result<T, ExternalError>;

#[derive(Clone, Copy)]
enum ManagedPolicyMode {
    SharedExternal,
    NamedSession,
}

#[derive(Clone)]
pub struct PolicyClient {
    managed: Option<(crate::session_policy::Store, ManagedPolicyMode)>,
    http: reqwest::Client,
    url: Url,
    token: Arc<str>,
}
impl PolicyClient {
    pub fn new(panel: &str, token: String) -> Result<Self> {
        let mut url = endpoint(panel)?;
        if url.query().is_some() || token.is_empty() {
            return Err(ExternalError::Configuration);
        }
        url.set_path("/internal/runtime-settings/browser");
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| ExternalError::Configuration)?;
        Ok(Self {
            managed: None,
            http,
            url,
            token: token.into(),
        })
    }
    pub fn managed(store: crate::session_policy::Store) -> Self {
        Self {
            managed: Some((store, ManagedPolicyMode::SharedExternal)),
            http: reqwest::Client::new(),
            url: Url::parse("http://localhost/").expect("valid fixed placeholder"),
            token: Arc::from(""),
        }
    }
    /// Named sessions use an independently configured endpoint and never
    /// inherit the unnamed external connector's enabled/disabled state.
    pub fn named(store: crate::session_policy::Store) -> Self {
        Self {
            managed: Some((store, ManagedPolicyMode::NamedSession)),
            http: reqwest::Client::new(),
            url: Url::parse("http://localhost/").expect("valid fixed placeholder"),
            token: Arc::from(""),
        }
    }
    async fn policy(&self) -> Result<ExternalPolicy> {
        if let Some((store, mode)) = &self.managed {
            let config = store
                .read()
                .await
                .map_err(|_| ExternalError::PolicyUnavailable)?;
            // The owner configuration, not Control Panel, is authoritative.
            // An untransferred configured external endpoint must never be
            // implicitly activated. Fresh internal-only installs can use the
            // restrictive default until their owner policy is provisioned.
            let policy = match mode {
                ManagedPolicyMode::NamedSession => ExternalPolicy {
                    external_enabled: !config.external_mcp_url.is_empty(),
                    external_mcp_url: config.external_mcp_url,
                    call_timeout_seconds: 300,
                    // The named-session idle deadline is enforced by Sessions,
                    // not the old low-level External::reap disconnect logic.
                    auto_disconnect_enabled: false,
                    idle_timeout_seconds: config.lease_policy.idle_timeout_seconds,
                    profile_dir_name: "Default".into(),
                    extension_token_configured: false,
                },
                ManagedPolicyMode::SharedExternal => match config.external_runtime_policy {
                    Some(policy) => policy,
                    None if config.external_mcp_url.is_empty() => ExternalPolicy {
                        external_enabled: false,
                        external_mcp_url: String::new(),
                        call_timeout_seconds: 300,
                        auto_disconnect_enabled: false,
                        idle_timeout_seconds: 300,
                        profile_dir_name: "Default".into(),
                        extension_token_configured: false,
                    },
                    None => return Err(ExternalError::PolicyUnavailable),
                },
            };
            policy
                .validate()
                .map_err(|_| ExternalError::PolicyUnavailable)?;
            return Ok(policy);
        }
        let response = self
            .http
            .get(self.url.clone())
            .bearer_auth(self.token.as_ref())
            .send()
            .await
            .map_err(|_| ExternalError::PolicyUnavailable)?;
        if !response.status().is_success() {
            return Err(ExternalError::PolicyUnavailable);
        }
        let mut stream = response.bytes_stream();
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| ExternalError::PolicyUnavailable)?;
            if chunk.len() > POLICY_LIMIT.saturating_sub(data.len()) {
                return Err(ExternalError::PolicyUnavailable);
            }
            data.extend_from_slice(&chunk);
        }
        let policy: ExternalPolicy =
            serde_json::from_slice(&data).map_err(|_| ExternalError::PolicyUnavailable)?;
        policy
            .validate()
            .map_err(|_| ExternalError::PolicyUnavailable)?;
        Ok(policy)
    }
}
struct State {
    policy: Option<ExternalPolicy>,
    session: Option<Session>,
    catalog: Vec<Tool>,
    pending: Option<CancellationToken>,
    phase: &'static str,
    probe: &'static str,
    probe_at: String,
    error: Option<Value>,
    connect_count: u64,
    attempted_connection: bool,
    activity_at: String,
    activity: Option<Instant>,
    connected: bool,
    tool_count: Option<usize>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            policy: None,
            session: None,
            catalog: Vec::new(),
            pending: None,
            phase: "idle",
            probe: "not_checked",
            probe_at: String::new(),
            error: None,
            connect_count: 0,
            attempted_connection: false,
            activity_at: String::new(),
            activity: None,
            connected: false,
            tool_count: None,
        }
    }
}
struct Inner {
    policies: PolicyClient,
    state: Mutex<State>,
    operation: Mutex<()>,
    transition: Mutex<()>,
    adapter: Mutex<Adapter>,
    legacy_guard: Option<(ValkeyState, Store)>,
}
#[derive(Clone)]
pub struct External(Arc<Inner>);
fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}
fn diagnostic(stage: &str, error: &ExternalError) -> Value {
    let (code, message, action, retryable) = match error {
        ExternalError::Configuration | ExternalError::PolicyUnavailable => (
            "CONFIGURATION_UNAVAILABLE",
            "External browser configuration is unavailable or disabled.",
            "Check External Browser settings before connecting.",
            false,
        ),
        ExternalError::Timeout => (
            "UPSTREAM_TIMEOUT",
            "The external Playwright MCP did not finish the requested stage in time.",
            "Check the MCP server, browser prompt and network; retry the same session rather than starting another.",
            true,
        ),
        ExternalError::Transport => (
            "UPSTREAM_UNREACHABLE",
            "The configured Playwright MCP endpoint could not be reached or its session was lost.",
            "Check the endpoint and existing Chrome prompt; reconnect deliberately.",
            true,
        ),
        _ => (
            "UPSTREAM_PROTOCOL_ERROR",
            "The external Playwright MCP protocol stage failed.",
            "Inspect upstream MCP logs for this stage; verify protocol compatibility.",
            false,
        ),
    };
    json!({"code":code,"stage":stage,"message":message,"next_action":action,"retryable":retryable})
}
fn namespace_uri(uri: &str) -> String {
    match uri.split_once("://") {
        Some((scheme, path)) => format!("{scheme}://external/{path}"),
        None => uri.into(),
    }
}
fn reverse_uri(uri: &str) -> Option<String> {
    let (scheme, path) = uri.split_once("://")?;
    Some(format!("{scheme}://{}", path.strip_prefix("external/")?))
}
impl External {
    pub fn new(policies: PolicyClient) -> Self {
        Self(Arc::new(Inner {
            policies,
            state: Mutex::new(State::default()),
            operation: Mutex::new(()),
            transition: Mutex::new(()),
            adapter: Mutex::new(Adapter::default()),
            legacy_guard: None,
        }))
    }
    pub fn guarded_legacy(mut self, state: ValkeyState, store: Store) -> Self {
        Arc::get_mut(&mut self.0)
            .expect("new External has one owner before it is cloned")
            .legacy_guard = Some((state, store));
        self
    }
    fn recovery_required(state: &State, policy: &ExternalPolicy) -> bool {
        state.attempted_connection
            && state
                .policy
                .as_ref()
                .is_some_and(|previous| previous.same_connection(policy))
            && state.pending.is_none()
            && state
                .session
                .as_ref()
                .is_none_or(|session| session.is_closed())
    }
    fn describe(state: &State, policy: &ExternalPolicy) -> Value {
        let recovery_required = Self::recovery_required(state, policy);
        let same = state
            .policy
            .as_ref()
            .is_some_and(|previous| previous.same_connection(policy));
        let pending = state.pending.is_some();
        let connected = same
            && state.connected
            && !pending
            && state.session.as_ref().is_some_and(|s| !s.is_closed());
        let probe = if same { state.probe } else { "not_checked" };
        let connection_state = if !policy.external_enabled {
            "disabled"
        } else if recovery_required {
            "manual_recovery_required"
        } else if !connected {
            "proxy_disconnected"
        } else {
            match probe {
                "responded" => "tab_list_responded",
                "failed" => "tab_check_failed",
                _ => "proxy_connected_unverified",
            }
        };
        let phase = if !policy.external_enabled {
            "disabled"
        } else if policy.external_mcp_url.is_empty() {
            "not_configured"
        } else if pending {
            state.phase
        } else {
            connection_state
        };
        let error = if same { state.error.clone() } else { None };
        let next = if pending {
            "External browser access is being checked. Approve or deny the existing Chrome prompt; do not reconnect."
        } else if recovery_required {
            "The previous Chrome group may still exist. Do not start a second MCP session automatically; use the explicit Control Panel Reset only when ready to reattach the existing gray group."
        } else if let Some(action) = error.as_ref().and_then(|v| v["next_action"].as_str()) {
            action
        } else if connected {
            "Web-owned session is connected. Tab and debugger permissions must be checked separately."
        } else {
            "Use Connect to check Web-owned tabs; other clients' approved sessions are not listed."
        };
        json!({
            "phase":phase,"connecting":pending,"tool_count":if same{state.tool_count}else{None},
            "configured":!policy.external_mcp_url.is_empty(),"enabled":policy.external_enabled,
            "provider":"playwright-mcp","namespace":"external",
            "endpoint_origin":if policy.external_mcp_url.is_empty(){String::new()}else{endpoint(&policy.external_mcp_url).map(|u|u.origin().ascii_serialization()).unwrap_or_default()},
            "connected":connected,"proxy_connected":connected,"connection_state":connection_state,
            "session_scope":"playwright_external_proxy_only","other_client_sessions":"not_observable","grant_state":"unverified",
            "tab_access_state":if connected{probe}else if probe=="responded"{"stale"}else{"not_checked"},
            "browser_ready":if connected&&probe!="not_checked"{Some(probe=="responded")}else{None},
            "last_successful_tab_probe_at":if same{state.probe_at.as_str()}else{""},"last_error":error,"next_action":next,
            "session_connect_count":if same{state.connect_count}else{0},
            "last_activity_at":if same{state.activity_at.as_str()}else{""},
            "call_timeout_seconds":policy.call_timeout_seconds,"auto_disconnect_enabled":policy.auto_disconnect_enabled,
            "idle_timeout_seconds":policy.idle_timeout_seconds,"profile_dir_name":policy.profile_dir_name,
            "extension_token_configured":policy.extension_token_configured
        })
    }
    pub async fn status(&self) -> Result<Value> {
        let policy = self.0.policies.policy().await?;
        let state = self.0.state.lock().await;
        let mut result = Self::describe(&state, &policy);
        let disconnected = result["connected"] != true && result["connecting"] != true;
        drop(state);
        if disconnected && let Some((journal, store)) = &self.0.legacy_guard {
            let attempted = journal
                .attempted("legacy")
                .await
                .map_err(|_| ExternalError::StateUnavailable)?;
            if attempted {
                result["connection_state"] = json!("manual_recovery_required");
                result["next_action"] = json!(
                    "A previous Chrome group may remain. Do not initialize another legacy MCP transport; use the existing named session or request explicit administrative recovery."
                );
            } else {
                let config = store
                    .read()
                    .await
                    .map_err(|_| ExternalError::PolicyUnavailable)?;
                if !config.sessions.is_empty() {
                    result["connection_state"] = json!("managed_session_required");
                    result["next_action"] = json!(
                        "A named session already exists. Use browser_sessions and its session_id; legacy Connect must not create another group."
                    );
                }
            }
        }
        Ok(result)
    }
    pub async fn tools(&self) -> Vec<Tool> {
        let state = self.0.state.lock().await;
        if state.connected
            && state.pending.is_none()
            && state.probe == "responded"
            && state.session.as_ref().is_some_and(|s| !s.is_closed())
        {
            state.catalog.clone()
        } else {
            Vec::new()
        }
    }
    pub async fn connect(&self) -> Result<Value> {
        // The unnamed External connection was retired when named sessions
        // became authoritative. Never consult a legacy URL or start Chrome
        // approval through that compatibility path, even if its old policy
        // still says enabled or the managed store is temporarily unavailable.
        if self.0.legacy_guard.is_some() {
            return Err(ExternalError::ManagedSessionRequired);
        }
        crate::flow::step("external.connect", "start", "check_current_transport");
        let _transition = self.0.transition.lock().await;
        let policy = self.0.policies.policy().await?;
        if !policy.external_enabled {
            if let Some(token) = self.0.state.lock().await.pending.as_ref() {
                token.cancel();
            }
            let _operation = self.0.operation.lock().await;
            let old = {
                let mut state = self.0.state.lock().await;
                let old = state.session.take();
                *state = State {
                    policy: Some(policy.clone()),
                    error: Some(diagnostic("configuration", &ExternalError::Configuration)),
                    ..State::default()
                };
                old
            };
            if let Some(mut old) = old {
                let _ = old.close_with_timeout(Duration::from_secs(3)).await;
            }
            let mut result = Self::describe(&*self.0.state.lock().await, &policy);
            result["ok"] = json!(false);
            return Ok(result);
        }
        {
            let state = self.0.state.lock().await;
            if state.pending.is_some() {
                let mut result = Self::describe(&state, &policy);
                result["ok"] = Value::Null;
                return Ok(result);
            }
            // A lost upstream session can leave an approved Chrome group behind.
            // Never silently initialize another session (and another group).
            if Self::recovery_required(&state, &policy) {
                crate::flow::step("external.connect", "blocked", "prior_session_closed");
                let mut result = Self::describe(&state, &policy);
                result["ok"] = json!(false);
                return Ok(result);
            }
            if state
                .policy
                .as_ref()
                .is_some_and(|previous| previous.same_connection(&policy))
                && state.connected
                && state.pending.is_none()
                && state.probe == "responded"
                && state.session.as_ref().is_some_and(|s| !s.is_closed())
            {
                crate::flow::step("external.connect", "reuse", "approved_transport_ready");
                let mut result = Self::describe(&state, &policy);
                result["ok"] = json!(true);
                return Ok(result);
            }
        }
        // Legacy and managed callers must never initialize two independent
        // upstream Chrome clients merely because one transport was restarted.
        // Persist the attempt in existing Valkey BEFORE the extension is asked
        // for approval. Even a failed handshake may have produced a group.
        if let Some((journal, store)) = &self.0.legacy_guard {
            if journal
                .attempted("legacy")
                .await
                .map_err(|_| ExternalError::StateUnavailable)?
            {
                crate::flow::step("legacy.connect", "blocked", "previous_approval_in_valkey");
                return Err(ExternalError::ManualRecoveryRequired);
            }
            let config = store
                .read()
                .await
                .map_err(|_| ExternalError::PolicyUnavailable)?;
            if !config.sessions.is_empty() {
                crate::flow::step(
                    "legacy.connect",
                    "blocked",
                    "managed_session_already_defined",
                );
                return Err(ExternalError::ManagedSessionRequired);
            }
            if !journal
                .reserve_initial_attempt("legacy")
                .await
                .map_err(|_| ExternalError::StateUnavailable)?
            {
                crate::flow::step("legacy.connect", "blocked", "concurrent_approval_reserved");
                return Err(ExternalError::ManualRecoveryRequired);
            }
            crate::flow::step(
                "legacy.connect",
                "success",
                "valkey_attempt_reserved_atomically",
            );
        }
        // State creation is independent of the upstream initialization.
        // Repeated Connect calls observe one pending approval task.
        let token = {
            let mut state = self.0.state.lock().await;
            if state.pending.is_some() {
                let mut result = Self::describe(&state, &policy);
                result["ok"] = Value::Null;
                return Ok(result);
            }
            let token = CancellationToken::new();
            state.pending = Some(token.clone());
            state.connected = false;
            state.catalog.clear();
            state.phase = "mcp_initialize";
            state.probe = "not_checked";
            state.error = None;
            state.tool_count = None;
            token
        };
        let owner = self.clone();
        let selected = policy.clone();
        let inherited_flow = crate::flow::capture();
        crate::flow::step("external.connect", "started", "upstream_worker_spawned");
        tokio::spawn(async move {
            if let Some(context) = inherited_flow {
                crate::flow::scope(context, owner.probe(selected, token)).await;
            } else {
                owner.probe(selected, token).await;
            }
        });
        let state = self.0.state.lock().await;
        let mut result = Self::describe(&state, &policy);
        // Initial status can precede the worker acquiring the operation lock.
        result["connecting"] = json!(state.pending.is_some());
        if state.pending.is_some() {
            result["phase"] = json!("mcp_initialize");
            result["ok"] = Value::Null;
        } else {
            result["ok"] = json!(result["browser_ready"] == true);
        }
        Ok(result)
    }
    async fn probe(&self, policy: ExternalPolicy, token: CancellationToken) {
        crate::flow::step("upstream.probe", "start", "check_or_initialize_transport");
        let _operation = self.0.operation.lock().await;
        let mut session = {
            let mut state = self.0.state.lock().await;
            if token.is_cancelled() {
                state.pending = None;
                return;
            }
            let reuse = state
                .policy
                .as_ref()
                .is_some_and(|previous| previous.same_connection(&policy));
            let session = state.session.take();
            if !reuse {
                let old = session;
                *state = State {
                    policy: Some(policy.clone()),
                    pending: Some(token.clone()),
                    phase: "mcp_initialize",
                    ..State::default()
                };
                drop(state);
                if let Some(mut old) = old {
                    let _ = old.close_with_timeout(Duration::from_secs(3)).await;
                }
                None
            } else {
                state.policy = Some(policy.clone());
                session.filter(|s| !s.is_closed())
            }
        };
        // Rechecking a retained upstream session must not erase the handles
        // of tabs that still belong to that same approved Chrome group.
        let reused_session = session.is_some();
        crate::flow::step(
            "upstream.transport",
            "decision",
            if reused_session {
                "reuse_existing_mcp_session"
            } else {
                "initialize_new_mcp_session"
            },
        );
        let deadline = policy.deadline();
        let mut stage = "mcp_initialize";
        let result = async {
            if session.is_none() {
                // Initialization can prompt Chrome before the MCP handshake
                // completes. Treat even a failed first attempt as potentially
                // owning a group, so another Connect cannot silently duplicate it.
                self.0.state.lock().await.attempted_connection = true;
                crate::flow::step("upstream.initialize", "start", "mcp_handshake");
                let http = reqwest_mcp::Client::builder()
                    .no_proxy()
                    .redirect(reqwest_mcp::redirect::Policy::none())
                    .connect_timeout(Duration::from_secs(10))
                    .build()
                    .map_err(|_| ExternalError::Transport)?;
                let config =
                    StreamableHttpClientTransportConfig::with_uri(policy.external_mcp_url.clone())
                        .max_concurrent_requests(1)
                        .reinit_on_expired_session(false);
                let transport = StreamableHttpClientTransport::with_client(http, config);
                session = Some(
                    timeout(deadline, ().serve(transport))
                        .await
                        .map_err(|_| ExternalError::Timeout)?
                        .map_err(|_| ExternalError::Transport)?,
                );
                self.0.state.lock().await.connect_count += 1;
                crate::flow::step("upstream.initialize", "success", "mcp_session_created");
            }
            self.0.state.lock().await.connected = true;
            stage = "tools_list";
            crate::flow::step("upstream.tools_list", "start", "read_catalog");
            self.0.state.lock().await.phase = stage;
            let client = session.as_ref().ok_or(ExternalError::Disconnected)?;
            let tools = timeout(deadline, client.peer().list_all_tools())
                .await
                .map_err(|_| ExternalError::Timeout)?
                .map_err(|_| ExternalError::Protocol)?;
            if tools.len() > MAX_TOOLS {
                return Err(ExternalError::Protocol);
            }
            let mut names = BTreeSet::new();
            if tools.iter().any(|t| {
                t.name.is_empty()
                    || t.name.len() > 100
                    || !t
                        .name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                    || !names.insert(t.name.to_string())
            }) {
                return Err(ExternalError::Protocol);
            }
            self.0.state.lock().await.tool_count = Some(tools.len());
            crate::flow::step("upstream.tools_list", "success", "catalog_validated");
            stage = "tabs_list";
            crate::flow::step("upstream.tabs_list", "start", "read_approved_tabs");
            self.0.state.lock().await.phase = stage;
            let args = json!({"action":"list"}).as_object().cloned().unwrap();
            let tabs = timeout(
                deadline,
                client
                    .peer()
                    .call_tool(CallToolRequestParams::new("browser_tabs").with_arguments(args)),
            )
            .await
            .map_err(|_| ExternalError::Timeout)?
            .map_err(|_| ExternalError::Transport)?;
            let mut renamed = tools;
            for tool in &mut renamed {
                tool.name = format!("external_{}", tool.name).into();
            }
            Ok::<_, ExternalError>((renamed, tabs.is_error != Some(true)))
        };
        let outcome = tokio::select! {
            _=token.cancelled()=>None,
            result=result=>Some(result),
        };
        // A genuinely new MCP transport invalidates old physical tab handles.
        // Revalidation on the same transport invalidates only snapshot refs;
        // every later operation must still refresh and verify tab identity.
        let mut adapter = self.0.adapter.lock().await;
        if reused_session {
            adapter.invalidate_references();
        } else {
            *adapter = Adapter::default();
        }
        drop(adapter);
        let mut state = self.0.state.lock().await;
        state.pending = None;
        match outcome {
            Some(Ok((tools, true))) => {
                crate::flow::step("upstream.probe", "success", "tabs_list_responded");
                state.catalog = tools;
                state.probe = "responded";
                state.probe_at = now();
                state.phase = "ready";
                state.error = None;
                state.connected = true;
                state.activity = Some(Instant::now());
                state.activity_at = now();
                state.session = session.take();
            }
            Some(Ok((_, false))) => {
                crate::flow::step("upstream.probe", "error", "upstream_tabs_rejected");
                state.catalog.clear();
                state.probe = "failed";
                state.phase = "failed";
                state.error = Some(
                    json!({"code":"BROWSER_TABS_FAILED","stage":"tabs_list","message":"Playwright MCP could not list permitted tabs.","next_action":"Inspect the existing Chrome prompt and upstream MCP logs. Do not treat this as revocation or open another session.","retryable":false}),
                );
                state.connected = session.as_ref().is_some_and(|s| !s.is_closed());
                state.session = session.take().filter(|s| !s.is_closed());
            }
            Some(Err(error)) => {
                crate::flow::step("upstream.probe", "error", stage);
                state.catalog.clear();
                state.phase = "failed";
                state.probe = if stage == "tabs_list" {
                    "failed"
                } else {
                    "not_checked"
                };
                state.error = Some(diagnostic(stage, &error));
                // A failed tab/catalog probe does not imply the existing MCP
                // transport has died. Keep that session for an explicit
                // revalidation so Chrome does not request another grant.
                state.connected = session.as_ref().is_some_and(|s| !s.is_closed());
                state.session = session.take().filter(|s| !s.is_closed());
            }
            None => {
                crate::flow::step("upstream.probe", "cancelled", "approval_cancelled");
                *state = State::default();
            }
        }
        drop(state);
        if let Some(mut session) = session {
            let _ = session.close_with_timeout(Duration::from_secs(3)).await;
        }
    }
    // Keep select/inventory verification/action under the same operation lock.
    // The old namespaced upstream catalog is private to the adapter; it is
    // never appended to the public Hand catalog.
    pub(crate) async fn unified_call(
        &self,
        name: &str,
        args: Value,
        settings: &crate::settings::Settings,
    ) -> Result<CallToolResult> {
        let _operation = self.0.operation.lock().await;
        let status = self.status().await?;
        if status["connected"] != true || status["browser_ready"] != true {
            return Err(ExternalError::Disconnected);
        }
        if !adapter::supports(&self.tools().await, name, &args) {
            return Err(ExternalError::Unsupported);
        }
        let mut adapter = self.0.adapter.lock().await;
        adapter.dispatch(self, name, args, settings).await
    }

    pub async fn call(&self, request: CallToolRequestParams) -> Result<CallToolResult> {
        let _operation = self.0.operation.lock().await;
        self.call_locked(request).await
    }

    // Only call under operation lock; adapter transactions may issue multiple
    // upstream RPCs but must never interleave selection with another call.
    pub(crate) async fn call_locked(
        &self,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult> {
        let policy = self.0.policies.policy().await?;
        let mut state = self.0.state.lock().await;
        if !policy.external_enabled
            || !state
                .policy
                .as_ref()
                .is_some_and(|previous| previous.same_connection(&policy))
            || state.probe != "responded"
            || !state.connected
            || state.pending.is_some()
        {
            return Err(ExternalError::Disconnected);
        }
        if !state.catalog.iter().any(|t| t.name == request.name) {
            return Err(ExternalError::Unknown);
        }
        let name = request
            .name
            .strip_prefix("external_")
            .ok_or(ExternalError::Unknown)?
            .to_owned();
        crate::flow::step("upstream.tool", "start", &name);
        let session = state
            .session
            .take()
            .filter(|s| !s.is_closed())
            .ok_or(ExternalError::Disconnected)?;
        drop(state);
        let result = timeout(
            policy.deadline(),
            session.peer().call_tool(
                CallToolRequestParams::new(name.clone())
                    .with_arguments(request.arguments.unwrap_or_default()),
            ),
        )
        .await;
        let mut state = self.0.state.lock().await;
        state.activity = Some(Instant::now());
        state.activity_at = now();
        match result {
            Ok(Ok(reply)) => {
                crate::flow::step(
                    "upstream.tool",
                    if reply.is_error == Some(true) {
                        "upstream_rejected"
                    } else {
                        "success"
                    },
                    &name,
                );
                state.session = Some(session);
                Ok(reply)
            }
            other => {
                // The tool may have timed out while Chrome and the MCP session
                // remain alive. The action's outcome is unknown: never replay
                // it, and reject further actions until the same session has
                // passed an explicit read-only browser_tabs revalidation.
                state.connected = !session.is_closed();
                state.probe = "failed";
                state.catalog.clear();
                let error = if other.is_err() {
                    ExternalError::Timeout
                } else {
                    ExternalError::Transport
                };
                crate::flow::step("upstream.tool", "transport_failed", &name);
                state.error = Some(diagnostic("tool_call", &error));
                if state.connected {
                    state.session = Some(session);
                } else {
                    drop(state);
                    let mut session = session;
                    let _ = session.close_with_timeout(Duration::from_secs(3)).await;
                }
                Err(error)
            }
        }
    }
    // FastMCP's previous mount also forwarded resources and prompts when
    // advertised by the already-connected upstream. No discovery connects.
    async fn supplementary<T>(
        &self,
        capability: &str,
        call: impl for<'a> FnOnce(
            &'a Session,
        ) -> Pin<
            Box<dyn Future<Output = std::result::Result<T, rmcp::ServiceError>> + Send + 'a>,
        >,
    ) -> Result<T> {
        let _operation = self.0.operation.lock().await;
        let policy = self.0.policies.policy().await?;
        let mut state = self.0.state.lock().await;
        if !policy.external_enabled
            || !state
                .policy
                .as_ref()
                .is_some_and(|previous| previous.same_connection(&policy))
            || !state.connected
            || state.pending.is_some()
            || state.probe != "responded"
        {
            return Err(ExternalError::Disconnected);
        }
        let session = state
            .session
            .as_ref()
            .filter(|s| !s.is_closed())
            .ok_or(ExternalError::Disconnected)?;
        let supported = session
            .peer()
            .peer_info()
            .is_some_and(|info| match capability {
                "resources" => info.capabilities.resources.is_some(),
                "prompts" => info.capabilities.prompts.is_some(),
                _ => false,
            });
        if !supported {
            return Err(ExternalError::Unknown);
        }
        let result = timeout(policy.deadline(), call(session)).await;
        state.activity = Some(Instant::now());
        state.activity_at = now();
        match result {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => Err(ExternalError::Protocol),
            Err(_) => Err(ExternalError::Timeout),
        }
    }
    pub async fn resources(&self) -> Result<Vec<Resource>> {
        match self
            .supplementary("resources", |s| {
                Box::pin(async move { s.peer().list_all_resources().await })
            })
            .await
        {
            Ok(mut items) => {
                if items.len() > MAX_TOOLS {
                    return Err(ExternalError::Protocol);
                }
                for item in &mut items {
                    item.uri = namespace_uri(&item.uri);
                }
                Ok(items)
            }
            Err(ExternalError::Disconnected | ExternalError::Unknown) => Ok(vec![]),
            Err(error) => Err(error),
        }
    }
    pub async fn resource_templates(&self) -> Result<Vec<ResourceTemplate>> {
        match self
            .supplementary("resources", |s| {
                Box::pin(async move { s.peer().list_all_resource_templates().await })
            })
            .await
        {
            Ok(mut items) => {
                if items.len() > MAX_TOOLS {
                    return Err(ExternalError::Protocol);
                }
                for item in &mut items {
                    item.uri_template = namespace_uri(&item.uri_template);
                }
                Ok(items)
            }
            Err(ExternalError::Disconnected | ExternalError::Unknown) => Ok(vec![]),
            Err(error) => Err(error),
        }
    }
    pub async fn prompts(&self) -> Result<Vec<Prompt>> {
        match self
            .supplementary("prompts", |s| {
                Box::pin(async move { s.peer().list_all_prompts().await })
            })
            .await
        {
            Ok(mut items) => {
                if items.len() > MAX_TOOLS {
                    return Err(ExternalError::Protocol);
                }
                for item in &mut items {
                    item.name = format!("external_{}", item.name);
                }
                Ok(items)
            }
            Err(ExternalError::Disconnected | ExternalError::Unknown) => Ok(vec![]),
            Err(error) => Err(error),
        }
    }
    pub async fn read_resource(
        &self,
        mut request: ReadResourceRequestParams,
    ) -> Result<ReadResourceResult> {
        if request.input_responses.is_some() || request.request_state.is_some() {
            return Err(ExternalError::Protocol);
        }
        request.uri = reverse_uri(&request.uri).ok_or(ExternalError::Unknown)?;
        let mut result = self
            .supplementary("resources", move |s| {
                Box::pin(async move { s.read_resource(request).await })
            })
            .await?;
        for content in &mut result.contents {
            match content {
                ResourceContents::TextResourceContents { uri, .. }
                | ResourceContents::BlobResourceContents { uri, .. } => *uri = namespace_uri(uri),
                _ => {}
            }
        }
        Ok(result)
    }
    pub async fn get_prompt(&self, mut request: GetPromptRequestParams) -> Result<GetPromptResult> {
        if request.input_responses.is_some() || request.request_state.is_some() {
            return Err(ExternalError::Protocol);
        }
        request.name = request
            .name
            .strip_prefix("external_")
            .ok_or(ExternalError::Unknown)?
            .into();
        self.supplementary("prompts", move |s| {
            Box::pin(async move { s.get_prompt(request).await })
        })
        .await
    }
    /// Optional upstream capability: release only this MCP client's Chrome
    /// tab group without closing any tab. Current official Playwright MCP does
    /// not expose it; do not treat ordinary MCP disconnect as group release.
    pub async fn release_owned_group(&self) -> Result<bool> {
        let _operation = self.0.operation.lock().await;
        let supported = self
            .0
            .state
            .lock()
            .await
            .catalog
            .iter()
            .any(|tool| tool.name == "external_browser_release_group");
        if !supported {
            return Ok(false);
        }
        let reply = self
            .call_locked(CallToolRequestParams::new("external_browser_release_group"))
            .await?;
        if reply.is_error == Some(true)
            || reply
                .structured_content
                .as_ref()
                .is_none_or(|value| value["released"] != true || value["preserved_tabs"] != true)
        {
            return Err(ExternalError::InvalidReply);
        }
        Ok(true)
    }

    pub async fn disconnect(&self) -> Result<Value> {
        let _transition = self.0.transition.lock().await;
        {
            let state = self.0.state.lock().await;
            if let Some(token) = &state.pending {
                token.cancel();
            }
        }
        let _operation = self.0.operation.lock().await;
        let session = {
            let mut state = self.0.state.lock().await;
            let session = state.session.take();
            *state = State::default();
            session
        };
        if let Some(mut session) = session {
            let _ = session.close_with_timeout(Duration::from_secs(3)).await;
        }
        // Explicit disconnect discards ownership and every target/reference.
        *self.0.adapter.lock().await = Adapter::default();
        let mut result = self.status().await?;
        result["ok"] = json!(true);
        Ok(result)
    }
    pub async fn reset(&self) -> Result<Value> {
        // Retired unnamed transport cannot be rearmed through Reset.
        // In particular, do not disconnect or replace a managed Chrome group.
        if self.0.legacy_guard.is_some() {
            return Err(ExternalError::ManagedSessionRequired);
        }
        // Do not tear down an approved group before discovering that the
        // replacement would be denied. A legacy reset is not an implicit
        // operator grant for a second group.
        if let Some((journal, store)) = &self.0.legacy_guard {
            if journal
                .attempted("legacy")
                .await
                .map_err(|_| ExternalError::StateUnavailable)?
            {
                return Err(ExternalError::ManualRecoveryRequired);
            }
            if !store
                .read()
                .await
                .map_err(|_| ExternalError::PolicyUnavailable)?
                .sessions
                .is_empty()
            {
                return Err(ExternalError::ManagedSessionRequired);
            }
        }
        self.disconnect().await?;
        self.connect().await
    }
    pub async fn reap(&self) {
        let Ok(_operation) = self.0.operation.try_lock() else {
            return;
        };
        let mut state = self.0.state.lock().await;
        let idle = state.pending.is_none()
            && state.policy.as_ref().is_some_and(|p| {
                p.auto_disconnect_enabled
                    && state
                        .activity
                        .is_some_and(|t| t.elapsed() >= Duration::from_secs(p.idle_timeout_seconds))
            });
        if !idle {
            return;
        }
        let session = state.session.take();
        state.connected = false;
        state.catalog.clear();
        drop(state);
        *self.0.adapter.lock().await = Adapter::default();
        if let Some(mut session) = session {
            let _ = session.close_with_timeout(Duration::from_secs(3)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_status_matches_control_panel_contract() {
        let policy = ExternalPolicy {
            external_enabled: false,
            external_mcp_url: String::new(),
            call_timeout_seconds: 300,
            auto_disconnect_enabled: false,
            idle_timeout_seconds: 300,
            profile_dir_name: "Default".into(),
            extension_token_configured: false,
        };
        let expected: Value =
            serde_json::from_str(include_str!("../tests/fixtures/external-disabled.json")).unwrap();
        assert_eq!(External::describe(&State::default(), &policy), expected);
    }

    #[test]
    fn disconnected_legacy_error_points_to_named_session_without_reconnect_loop() {
        let error = ExternalError::Disconnected.to_string();
        assert!(error.contains("browser_sessions"));
        assert!(error.contains("session_id"));
        assert!(error.contains("no named session exists"));
    }

    #[test]
    fn lost_upstream_session_requires_deliberate_recovery() {
        let policy = ExternalPolicy {
            external_enabled: true,
            external_mcp_url: "http://127.0.0.1:8931/mcp".into(),
            call_timeout_seconds: 300,
            auto_disconnect_enabled: false,
            idle_timeout_seconds: 300,
            profile_dir_name: "Default".into(),
            extension_token_configured: false,
        };
        let mut state = State {
            policy: Some(policy.clone()),
            connect_count: 1,
            attempted_connection: true,
            ..State::default()
        };
        assert!(External::recovery_required(&state, &policy));
        let status = External::describe(&state, &policy);
        assert_eq!(status["connection_state"], "manual_recovery_required");
        assert_eq!(status["browser_ready"], Value::Null);
        state.connect_count = 0;
        assert!(External::recovery_required(&state, &policy));
        state.attempted_connection = false;
        assert!(!External::recovery_required(&state, &policy));
    }
}

#[cfg(test)]
mod owner_policy_tests {
    use super::*;
    use crate::session_policy::{Configuration, Store};
    use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};

    #[tokio::test]
    async fn durable_owner_policy_overrides_defaults_and_fails_closed() {
        let pool: SqlitePool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY,revision INTEGER NOT NULL,payload TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        let expected = ExternalPolicy {
            external_enabled: true,
            external_mcp_url: "http://127.0.0.1:7777/mcp".into(),
            call_timeout_seconds: 91,
            auto_disconnect_enabled: true,
            idle_timeout_seconds: 371,
            profile_dir_name: "Custom profile".into(),
            extension_token_configured: false,
        };
        let config = Configuration {
            revision: 2,
            external_mcp_url: "http://127.0.0.1:8888/named-sessions".into(),
            external_runtime_policy: Some(expected.clone()),
            ..Configuration::default()
        };
        let json = serde_json::to_string(&config).unwrap();
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,2,?1)")
            .bind(json)
            .execute(&pool)
            .await
            .unwrap();
        let client = PolicyClient::managed(Store::Sqlite(pool.clone()));
        assert_eq!(client.policy().await.unwrap(), expected);
        let named = PolicyClient::named(Store::Sqlite(pool.clone()));
        let named_policy = named.policy().await.unwrap();
        assert!(named_policy.external_enabled);
        assert_eq!(
            named_policy.external_mcp_url,
            "http://127.0.0.1:8888/named-sessions"
        );
        sqlx::query("UPDATE playwright_configuration SET payload='invalid json' WHERE id=1")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            client.policy().await,
            Err(ExternalError::PolicyUnavailable)
        ));
    }
}
