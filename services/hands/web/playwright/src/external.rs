//! An explicitly connected external MCP session, separate from local CDP.
//! Catalog discovery and status never initialize an external browser.
use crate::mcp::adapter::{self, Adapter};
use crate::{session_policy::Store, valkey_state::ValkeyState};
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
    store: Store,
    mode: ManagedPolicyMode,
}

impl ManagedPolicyMode {
    fn owner_policy(self, config: crate::session_policy::Configuration) -> Result<ExternalPolicy> {
        // A legacy stored URL without transferred policy is not authority.
        let policy = match self {
            Self::NamedSession => ExternalPolicy::for_named_session(&config),
            Self::SharedExternal => ExternalPolicy::for_shared_external(config)?,
        };
        policy
            .validate()
            .map_err(|_| ExternalError::PolicyUnavailable)?;
        Ok(policy)
    }
}

impl ExternalPolicy {
    fn restrictive_default() -> Self {
        Self {
            external_enabled: false,
            external_mcp_url: String::new(),
            call_timeout_seconds: 300,
            auto_disconnect_enabled: false,
            idle_timeout_seconds: 300,
            profile_dir_name: "Default".into(),
            extension_token_configured: false,
        }
    }

    fn for_named_session(config: &crate::session_policy::Configuration) -> Self {
        Self {
            external_enabled: !config.external_mcp_url.is_empty(),
            external_mcp_url: config.external_mcp_url.clone(),
            idle_timeout_seconds: config.lease_policy.idle_timeout_seconds,
            ..Self::restrictive_default()
        }
    }

    fn for_shared_external(config: crate::session_policy::Configuration) -> Result<Self> {
        match config.external_runtime_policy {
            Some(policy) => Ok(policy),
            None if config.external_mcp_url.is_empty() => Ok(Self::restrictive_default()),
            None => Err(ExternalError::PolicyUnavailable),
        }
    }
}

impl PolicyClient {
    pub fn managed(store: Store) -> Self {
        Self {
            store,
            mode: ManagedPolicyMode::SharedExternal,
        }
    }

    /// Named sessions use an independently configured endpoint and never
    /// inherit the unnamed external connector's enabled/disabled state.
    pub fn named(store: Store) -> Self {
        Self {
            store,
            mode: ManagedPolicyMode::NamedSession,
        }
    }

    async fn policy(&self) -> Result<ExternalPolicy> {
        let config = self
            .store
            .read()
            .await
            .map_err(|_| ExternalError::PolicyUnavailable)?;
        self.mode.owner_policy(config)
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
type DiagnosticSpec = (&'static str, &'static str, &'static str, bool);

const DIAGNOSTIC_CONFIGURATION: DiagnosticSpec = (
    "CONFIGURATION_UNAVAILABLE",
    "External browser configuration is unavailable or disabled.",
    "Check External Browser settings before connecting.",
    false,
);
const DIAGNOSTIC_TIMEOUT: DiagnosticSpec = (
    "UPSTREAM_TIMEOUT",
    "The external Playwright MCP did not finish the requested stage in time.",
    "Check the MCP server, browser prompt and network; retry the same session rather than starting another.",
    true,
);
const DIAGNOSTIC_TRANSPORT: DiagnosticSpec = (
    "UPSTREAM_UNREACHABLE",
    "The configured Playwright MCP endpoint could not be reached or its session was lost.",
    "Check the endpoint and existing Chrome prompt; reconnect deliberately.",
    true,
);
const DIAGNOSTIC_PROTOCOL: DiagnosticSpec = (
    "UPSTREAM_PROTOCOL_ERROR",
    "The external Playwright MCP protocol stage failed.",
    "Inspect upstream MCP logs for this stage; verify protocol compatibility.",
    false,
);

fn diagnostic_spec(error: &ExternalError) -> DiagnosticSpec {
    match error {
        ExternalError::Configuration | ExternalError::PolicyUnavailable => DIAGNOSTIC_CONFIGURATION,
        ExternalError::Timeout => DIAGNOSTIC_TIMEOUT,
        ExternalError::Transport => DIAGNOSTIC_TRANSPORT,
        _ => DIAGNOSTIC_PROTOCOL,
    }
}

fn diagnostic(stage: &str, error: &ExternalError) -> Value {
    let (code, message, action, retryable) = diagnostic_spec(error);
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
struct ProbeSummary {
    tools: Vec<Tool>,
    tabs_responded: bool,
}

struct ProbeFailure {
    stage: &'static str,
    error: ExternalError,
}

impl ProbeFailure {
    fn at(stage: &'static str, error: ExternalError) -> Self {
        Self { stage, error }
    }
}

/// Read-only, policy-specific projection of an owned upstream session.
struct ConnectionView<'a> {
    state: &'a State,
    policy: &'a ExternalPolicy,
    same: bool,
    pending: bool,
    connected: bool,
    recovery_required: bool,
    probe: &'static str,
}

impl<'a> ConnectionView<'a> {
    fn new(state: &'a State, policy: &'a ExternalPolicy) -> Self {
        let same = state.matches_policy(policy);
        let pending = state.pending.is_some();
        let connected = same
            && state.connected
            && !pending
            && state.session.as_ref().is_some_and(|s| !s.is_closed());
        Self {
            state,
            policy,
            same,
            pending,
            connected,
            recovery_required: External::recovery_required(state, policy),
            probe: if same { state.probe } else { "not_checked" },
        }
    }

    fn connection_state(&self) -> &'static str {
        if !self.policy.external_enabled {
            return "disabled";
        }
        if self.recovery_required {
            return "manual_recovery_required";
        }
        if !self.connected {
            return "proxy_disconnected";
        }
        match self.probe {
            "responded" => "tab_list_responded",
            "failed" => "tab_check_failed",
            _ => "proxy_connected_unverified",
        }
    }

    fn phase(&self) -> &'static str {
        if !self.policy.external_enabled {
            return "disabled";
        }
        if self.policy.external_mcp_url.is_empty() {
            return "not_configured";
        }
        if self.pending {
            return self.state.phase;
        }
        self.connection_state()
    }

    fn error_action(&self) -> Option<&str> {
        self.state
            .error
            .as_ref()
            .filter(|_| self.same)
            .and_then(|value| value["next_action"].as_str())
    }

    fn next_action(&self) -> &str {
        if self.pending {
            return "External browser access is being checked. Approve or deny the existing Chrome prompt; do not reconnect.";
        }
        if self.recovery_required {
            return "The previous Chrome group may still exist. Do not start a second MCP session automatically; use the explicit Control Panel Reset only when ready to reattach the existing gray group.";
        }
        if let Some(action) = self.error_action() {
            return action;
        }
        if self.connected {
            "Web-owned session is connected. Tab and debugger permissions must be checked separately."
        } else {
            "Use Connect to check Web-owned tabs; other clients' approved sessions are not listed."
        }
    }

    fn endpoint_origin(&self) -> String {
        if self.policy.external_mcp_url.is_empty() {
            return String::new();
        }
        endpoint(&self.policy.external_mcp_url)
            .map(|url| url.origin().ascii_serialization())
            .unwrap_or_default()
    }

    fn session_details(&self) -> Value {
        let state = self.state;
        let connected = self.connected;
        let probe = self.probe;
        let same = self.same;
        json!({
            "phase":self.phase(),"connecting":self.pending,"tool_count":if same{state.tool_count}else{None},
            "provider":"playwright-mcp","namespace":"external",
            "connected":connected,"proxy_connected":connected,"connection_state":self.connection_state(),
            "session_scope":"playwright_external_proxy_only","other_client_sessions":"not_observable","grant_state":"unverified",
            "tab_access_state":if connected{probe}else if probe=="responded"{"stale"}else{"not_checked"},
            "browser_ready":if connected&&probe!="not_checked"{Some(probe=="responded")}else{None},
            "last_successful_tab_probe_at":if same{state.probe_at.as_str()}else{""},
            "last_error":if same{state.error.clone()}else{None},"next_action":self.next_action(),
            "session_connect_count":if same{state.connect_count}else{0},
            "last_activity_at":if same{state.activity_at.as_str()}else{""}
        })
    }

    fn policy_details(&self) -> Value {
        let policy = self.policy;
        json!({
            "configured":!policy.external_mcp_url.is_empty(),"enabled":policy.external_enabled,
            "endpoint_origin":self.endpoint_origin(),
            "call_timeout_seconds":policy.call_timeout_seconds,"auto_disconnect_enabled":policy.auto_disconnect_enabled,
            "idle_timeout_seconds":policy.idle_timeout_seconds,"profile_dir_name":policy.profile_dir_name,
            "extension_token_configured":policy.extension_token_configured
        })
    }

    fn response(&self, ok: Value) -> Value {
        let mut result = self.status();
        result["ok"] = ok;
        result
    }

    fn status(&self) -> Value {
        let mut result = self.session_details();
        let policy = self.policy_details();
        result
            .as_object_mut()
            .expect("fixed session JSON object")
            .extend(
                policy
                    .as_object()
                    .expect("fixed policy JSON object")
                    .clone(),
            );
        result
    }
}

fn supports_supplementary(session: &Session, capability: &str) -> bool {
    session
        .peer()
        .peer_info()
        .is_some_and(|info| match capability {
            "resources" => info.capabilities.resources.is_some(),
            "prompts" => info.capabilities.prompts.is_some(),
            _ => false,
        })
}

impl State {
    fn matches_policy(&self, policy: &ExternalPolicy) -> bool {
        self.policy
            .as_ref()
            .is_some_and(|stored| stored.same_connection(policy))
    }

    fn ready_for_calls(&self, policy: &ExternalPolicy) -> bool {
        self.matches_policy(policy)
            && self.connected
            && self.pending.is_none()
            && self.probe == "responded"
    }

    fn begin_connect(&mut self) -> CancellationToken {
        let token = CancellationToken::new();
        self.pending = Some(token.clone());
        self.connected = false;
        self.catalog.clear();
        self.phase = "mcp_initialize";
        self.probe = "not_checked";
        self.error = None;
        self.tool_count = None;
        token
    }

    fn probe_cancelled(&mut self) {
        crate::flow::step("upstream.probe", "cancelled", "approval_cancelled");
        *self = Self::default();
    }

    fn apply_probe_outcome(
        &mut self,
        outcome: Option<std::result::Result<ProbeSummary, ProbeFailure>>,
        session: &mut Option<Session>,
    ) {
        match outcome {
            Some(Ok(summary)) if summary.tabs_responded => {
                self.probe_succeeded(summary.tools, session)
            }
            Some(Ok(_)) => self.probe_tabs_rejected(session),
            Some(Err(failure)) => self.probe_failed(failure, session),
            None => self.probe_cancelled(),
        }
    }

    fn take_admitted_tool(
        &mut self,
        policy: &ExternalPolicy,
        request: &CallToolRequestParams,
    ) -> Result<(String, Session)> {
        if !policy.external_enabled || !self.ready_for_calls(policy) {
            return Err(ExternalError::Disconnected);
        }
        if !self.catalog.iter().any(|tool| tool.name == request.name) {
            return Err(ExternalError::Unknown);
        }
        let name = request
            .name
            .strip_prefix("external_")
            .ok_or(ExternalError::Unknown)?
            .to_owned();
        let session = self
            .session
            .take()
            .filter(|s| !s.is_closed())
            .ok_or(ExternalError::Disconnected)?;
        Ok((name, session))
    }

    fn observe_tool_activity(&mut self) {
        self.activity = Some(Instant::now());
        self.activity_at = now();
    }

    fn fence_unknown_tool(&mut self, session: &Session, error: &ExternalError) {
        self.connected = !session.is_closed();
        self.probe = "failed";
        self.catalog.clear();
        self.error = Some(diagnostic("tool_call", error));
    }

    fn supplementary_session<'a>(
        &'a self,
        policy: &ExternalPolicy,
        capability: &str,
    ) -> Result<&'a Session> {
        if !policy.external_enabled || !self.ready_for_calls(policy) {
            return Err(ExternalError::Disconnected);
        }
        let session = self
            .session
            .as_ref()
            .filter(|s| !s.is_closed())
            .ok_or(ExternalError::Disconnected)?;
        if !supports_supplementary(session, capability) {
            return Err(ExternalError::Unknown);
        }
        Ok(session)
    }

    fn is_idle(&self) -> bool {
        self.pending.is_none()
            && self.policy.as_ref().is_some_and(|policy| {
                policy.auto_disconnect_enabled
                    && self.activity.is_some_and(|at| {
                        at.elapsed() >= Duration::from_secs(policy.idle_timeout_seconds)
                    })
            })
    }

    fn for_probe(policy: &ExternalPolicy, token: &CancellationToken) -> Self {
        Self {
            policy: Some(policy.clone()),
            pending: Some(token.clone()),
            phase: "mcp_initialize",
            ..Self::default()
        }
    }

    fn has_live_session(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|session| !session.is_closed())
    }

    fn retain_live_session(&mut self, session: &mut Option<Session>) {
        self.connected = session.as_ref().is_some_and(|s| !s.is_closed());
        self.session = session.take().filter(|s| !s.is_closed());
    }

    fn probe_succeeded(&mut self, tools: Vec<Tool>, session: &mut Option<Session>) {
        crate::flow::step("upstream.probe", "success", "tabs_list_responded");
        self.catalog = tools;
        self.probe = "responded";
        self.probe_at = now();
        self.phase = "ready";
        self.error = None;
        self.connected = true;
        self.activity = Some(Instant::now());
        self.activity_at = now();
        self.session = session.take();
    }

    fn probe_tabs_rejected(&mut self, session: &mut Option<Session>) {
        crate::flow::step("upstream.probe", "error", "upstream_tabs_rejected");
        self.catalog.clear();
        self.probe = "failed";
        self.phase = "failed";
        self.error = Some(json!({
            "code":"BROWSER_TABS_FAILED",
            "stage":"tabs_list",
            "message":"Playwright MCP could not list permitted tabs.",
            "next_action":"Inspect the existing Chrome prompt and upstream MCP logs. Do not treat this as revocation or open another session.",
            "retryable":false
        }));
        self.retain_live_session(session);
    }

    fn probe_failed(&mut self, failure: ProbeFailure, session: &mut Option<Session>) {
        crate::flow::step("upstream.probe", "error", failure.stage);
        self.catalog.clear();
        self.phase = "failed";
        self.probe = if failure.stage == "tabs_list" {
            "failed"
        } else {
            "not_checked"
        };
        self.error = Some(diagnostic(failure.stage, &failure.error));
        self.retain_live_session(session);
    }
}

fn restricted_http_client() -> Result<reqwest_mcp::Client> {
    reqwest_mcp::Client::builder()
        .no_proxy()
        .redirect(reqwest_mcp::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| ExternalError::Transport)
}

fn trace_transport_reuse(reused: bool) {
    let detail = if reused {
        "reuse_existing_mcp_session"
    } else {
        "initialize_new_mcp_session"
    };
    crate::flow::step("upstream.transport", "decision", detail);
}

const LEGACY_PREVIOUS_GROUP: (&str, &str) = (
    "manual_recovery_required",
    "A previous Chrome group may remain. Do not initialize another legacy MCP transport; use the existing named session or request explicit administrative recovery.",
);
const LEGACY_NAMED_SESSION: (&str, &str) = (
    "managed_session_required",
    "A named session already exists. Use browser_sessions and its session_id; legacy Connect must not create another group.",
);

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
        ConnectionView::new(state, policy).status()
    }
    async fn legacy_status_hint(&self) -> Result<Option<(&'static str, &'static str)>> {
        let Some((journal, store)) = &self.0.legacy_guard else {
            return Ok(None);
        };
        let attempted = journal
            .attempted("legacy")
            .await
            .map_err(|_| ExternalError::StateUnavailable)?;
        if attempted {
            return Ok(Some(LEGACY_PREVIOUS_GROUP));
        }
        let config = store
            .read()
            .await
            .map_err(|_| ExternalError::PolicyUnavailable)?;
        Ok((!config.sessions.is_empty()).then_some(LEGACY_NAMED_SESSION))
    }

    pub async fn status(&self) -> Result<Value> {
        let policy = self.0.policies.policy().await?;
        let state = self.0.state.lock().await;
        let mut result = Self::describe(&state, &policy);
        let disconnected = result["connected"] != true && result["connecting"] != true;
        drop(state);
        if disconnected && let Some((connection, action)) = self.legacy_status_hint().await? {
            result["connection_state"] = json!(connection);
            result["next_action"] = json!(action);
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
    async fn disable_connection(&self, policy: &ExternalPolicy) -> Result<Value> {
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
        Self::close_session(old).await;
        let mut result = Self::describe(&*self.0.state.lock().await, policy);
        result["ok"] = json!(false);
        Ok(result)
    }

    async fn existing_connection_status(&self, policy: &ExternalPolicy) -> Option<Value> {
        let state = self.0.state.lock().await;
        let view = ConnectionView::new(&state, policy);
        if state.pending.is_some() {
            return Some(view.response(Value::Null));
        }
        if view.recovery_required {
            crate::flow::step("external.connect", "blocked", "prior_session_closed");
            return Some(view.response(json!(false)));
        }
        if state.ready_for_calls(policy) && state.has_live_session() {
            crate::flow::step("external.connect", "reuse", "approved_transport_ready");
            return Some(view.response(json!(true)));
        }
        None
    }

    fn spawn_probe(&self, policy: ExternalPolicy, token: CancellationToken) {
        let owner = self.clone();
        let inherited_flow = crate::flow::capture();
        crate::flow::step("external.connect", "started", "upstream_worker_spawned");
        tokio::spawn(async move {
            if let Some(context) = inherited_flow {
                crate::flow::scope(context, owner.probe(policy, token)).await;
            } else {
                owner.probe(policy, token).await;
            }
        });
    }

    fn initial_connection_status(state: &State, policy: &ExternalPolicy) -> Value {
        let mut result = Self::describe(state, policy);
        result["connecting"] = json!(state.pending.is_some());
        if state.pending.is_some() {
            result["phase"] = json!("mcp_initialize");
            result["ok"] = Value::Null;
        } else {
            result["ok"] = json!(result["browser_ready"] == true);
        }
        result
    }

    async fn schedule_probe(&self, policy: ExternalPolicy) -> Result<Value> {
        let token = {
            let mut state = self.0.state.lock().await;
            if state.pending.is_some() {
                let mut result = Self::describe(&state, &policy);
                result["ok"] = Value::Null;
                return Ok(result);
            }
            state.begin_connect()
        };
        self.spawn_probe(policy.clone(), token);
        let state = self.0.state.lock().await;
        Ok(Self::initial_connection_status(&state, &policy))
    }

    pub async fn connect(&self) -> Result<Value> {
        // The unnamed External connection was retired when named sessions
        // became authoritative. Guarded legacy callers cannot initialize it.
        if self.0.legacy_guard.is_some() {
            return Err(ExternalError::ManagedSessionRequired);
        }
        crate::flow::step("external.connect", "start", "check_current_transport");
        let _transition = self.0.transition.lock().await;
        let policy = self.0.policies.policy().await?;
        if !policy.external_enabled {
            return self.disable_connection(&policy).await;
        }
        if let Some(result) = self.existing_connection_status(&policy).await {
            return Ok(result);
        }
        self.schedule_probe(policy).await
    }
    async fn prepare_probe(
        &self,
        policy: &ExternalPolicy,
        token: &CancellationToken,
    ) -> Option<Option<Session>> {
        let mut state = self.0.state.lock().await;
        if token.is_cancelled() {
            state.pending = None;
            return None;
        }
        let reuse = state.matches_policy(policy);
        let previous = state.session.take();
        if reuse {
            state.policy = Some(policy.clone());
            return Some(previous.filter(|session| !session.is_closed()));
        }
        *state = State::for_probe(policy, token);
        drop(state);
        Self::close_session(previous).await;
        Some(None)
    }

    async fn close_session(session: Option<Session>) {
        if let Some(mut session) = session {
            let _ = session.close_with_timeout(Duration::from_secs(3)).await;
        }
    }

    async fn refresh_probe_adapter(&self, reused: bool) {
        let mut adapter = self.0.adapter.lock().await;
        if reused {
            adapter.invalidate_references();
        } else {
            *adapter = Adapter::default();
        }
    }

    async fn finish_probe(
        &self,
        outcome: Option<std::result::Result<ProbeSummary, ProbeFailure>>,
        session: &mut Option<Session>,
        reused: bool,
    ) {
        self.refresh_probe_adapter(reused).await;
        let mut state = self.0.state.lock().await;
        state.pending = None;
        state.apply_probe_outcome(outcome, session);
    }

    async fn initialize_upstream(&self, policy: &ExternalPolicy) -> Result<Session> {
        // A failed handshake can still create an upstream Chrome group.
        self.0.state.lock().await.attempted_connection = true;
        crate::flow::step("upstream.initialize", "start", "mcp_handshake");
        let config = StreamableHttpClientTransportConfig::with_uri(policy.external_mcp_url.clone())
            .max_concurrent_requests(1)
            .reinit_on_expired_session(false);
        let transport =
            StreamableHttpClientTransport::with_client(restricted_http_client()?, config);
        let session = timeout(policy.deadline(), ().serve(transport))
            .await
            .map_err(|_| ExternalError::Timeout)?
            .map_err(|_| ExternalError::Transport)?;
        self.0.state.lock().await.connect_count += 1;
        crate::flow::step("upstream.initialize", "success", "mcp_session_created");
        Ok(session)
    }

    fn validate_catalog(tools: &[Tool]) -> Result<()> {
        if tools.len() > MAX_TOOLS {
            return Err(ExternalError::Protocol);
        }
        let mut names = BTreeSet::new();
        for tool in tools {
            let name = tool.name.as_ref();
            if name.is_empty()
                || name.len() > 100
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                || !names.insert(name)
            {
                return Err(ExternalError::Protocol);
            }
        }
        Ok(())
    }

    async fn fetch_catalog(&self, session: &Session, policy: &ExternalPolicy) -> Result<Vec<Tool>> {
        crate::flow::step("upstream.tools_list", "start", "read_catalog");
        self.0.state.lock().await.phase = "tools_list";
        let mut tools = timeout(policy.deadline(), session.peer().list_all_tools())
            .await
            .map_err(|_| ExternalError::Timeout)?
            .map_err(|_| ExternalError::Protocol)?;
        Self::validate_catalog(&tools)?;
        self.0.state.lock().await.tool_count = Some(tools.len());
        crate::flow::step("upstream.tools_list", "success", "catalog_validated");
        for tool in &mut tools {
            tool.name = format!("external_{}", tool.name).into();
        }
        Ok(tools)
    }

    async fn fetch_tabs(&self, session: &Session, policy: &ExternalPolicy) -> Result<bool> {
        crate::flow::step("upstream.tabs_list", "start", "read_approved_tabs");
        self.0.state.lock().await.phase = "tabs_list";
        let args = json!({"action":"list"}).as_object().cloned().unwrap();
        let reply = timeout(
            policy.deadline(),
            session
                .peer()
                .call_tool(CallToolRequestParams::new("browser_tabs").with_arguments(args)),
        )
        .await
        .map_err(|_| ExternalError::Timeout)?
        .map_err(|_| ExternalError::Transport)?;
        Ok(reply.is_error != Some(true))
    }

    async fn ensure_probe_session(
        &self,
        policy: &ExternalPolicy,
        session: &mut Option<Session>,
    ) -> std::result::Result<(), ProbeFailure> {
        if session.is_none() {
            *session = Some(
                self.initialize_upstream(policy)
                    .await
                    .map_err(|error| ProbeFailure::at("mcp_initialize", error))?,
            );
        }
        Ok(())
    }

    async fn run_probe(
        &self,
        policy: &ExternalPolicy,
        session: &mut Option<Session>,
    ) -> std::result::Result<ProbeSummary, ProbeFailure> {
        self.ensure_probe_session(policy, session).await?;
        self.0.state.lock().await.connected = true;
        let client = session
            .as_ref()
            .ok_or_else(|| ProbeFailure::at("tools_list", ExternalError::Disconnected))?;
        let tools = self
            .fetch_catalog(client, policy)
            .await
            .map_err(|error| ProbeFailure::at("tools_list", error))?;
        let tabs_responded = self
            .fetch_tabs(client, policy)
            .await
            .map_err(|error| ProbeFailure::at("tabs_list", error))?;
        Ok(ProbeSummary {
            tools,
            tabs_responded,
        })
    }

    async fn probe(&self, policy: ExternalPolicy, token: CancellationToken) {
        crate::flow::step("upstream.probe", "start", "check_or_initialize_transport");
        let _operation = self.0.operation.lock().await;
        let Some(mut session) = self.prepare_probe(&policy, &token).await else {
            return;
        };
        let reused = session.is_some();
        trace_transport_reuse(reused);
        let outcome = tokio::select! {
            _ = token.cancelled() => None,
            result = self.run_probe(&policy, &mut session) => Some(result),
        };
        self.finish_probe(outcome, &mut session, reused).await;
        Self::close_session(session).await;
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

    async fn invoke_tool(
        session: &Session,
        policy: &ExternalPolicy,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult> {
        timeout(policy.deadline(), session.peer().call_tool(request))
            .await
            .map_err(|_| ExternalError::Timeout)?
            .map_err(|_| ExternalError::Transport)
    }

    async fn confirm_tool_reply(&self, session: Session, name: &str, reply: &CallToolResult) {
        let mut state = self.0.state.lock().await;
        state.observe_tool_activity();
        let stage = if reply.is_error == Some(true) {
            "upstream_rejected"
        } else {
            "success"
        };
        crate::flow::step("upstream.tool", stage, name);
        state.session = Some(session);
    }

    async fn fence_unknown_result(&self, session: Session, name: &str, error: &ExternalError) {
        let mut state = self.0.state.lock().await;
        state.observe_tool_activity();
        state.fence_unknown_tool(&session, error);
        crate::flow::step("upstream.tool", "transport_failed", name);
        if state.connected {
            state.session = Some(session);
        } else {
            drop(state);
            Self::close_session(Some(session)).await;
        }
    }

    async fn finish_tool_call(
        &self,
        session: Session,
        name: &str,
        outcome: Result<CallToolResult>,
    ) -> Result<CallToolResult> {
        match outcome {
            Ok(reply) => {
                self.confirm_tool_reply(session, name, &reply).await;
                Ok(reply)
            }
            Err(error) => {
                self.fence_unknown_result(session, name, &error).await;
                Err(error)
            }
        }
    }

    // Only call under operation lock; adapter transactions may issue multiple
    // upstream RPCs but must never interleave selection with another call.
    pub(crate) async fn call_locked(
        &self,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult> {
        let policy = self.0.policies.policy().await?;
        let (name, session) = self
            .0
            .state
            .lock()
            .await
            .take_admitted_tool(&policy, &request)?;
        crate::flow::step("upstream.tool", "start", &name);
        let outgoing = CallToolRequestParams::new(name.clone())
            .with_arguments(request.arguments.unwrap_or_default());
        let outcome = Self::invoke_tool(&session, &policy, outgoing).await;
        self.finish_tool_call(session, &name, outcome).await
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
        let session = state.supplementary_session(&policy, capability)?;
        let result = timeout(policy.deadline(), call(session)).await;
        state.observe_tool_activity();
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
    async fn release_supported(&self) -> bool {
        self.0
            .state
            .lock()
            .await
            .catalog
            .iter()
            .any(|tool| tool.name == "external_browser_release_group")
    }

    fn confirmed_release(reply: &CallToolResult) -> bool {
        reply.is_error != Some(true)
            && reply
                .structured_content
                .as_ref()
                .is_some_and(|value| value["released"] == true && value["preserved_tabs"] == true)
    }

    /// Optional upstream capability: release only this MCP client's Chrome
    /// tab group without closing any tab. Current official Playwright MCP does
    /// not expose it; do not treat ordinary MCP disconnect as group release.
    pub async fn release_owned_group(&self) -> Result<bool> {
        let _operation = self.0.operation.lock().await;
        if !self.release_supported().await {
            return Ok(false);
        }
        let reply = self
            .call_locked(CallToolRequestParams::new("external_browser_release_group"))
            .await?;
        if !Self::confirmed_release(&reply) {
            return Err(ExternalError::InvalidReply);
        }
        Ok(true)
    }

    pub async fn disconnect(&self) -> Result<Value> {
        let _transition = self.0.transition.lock().await;
        if let Some(token) = self.0.state.lock().await.pending.as_ref() {
            token.cancel();
        }
        let _operation = self.0.operation.lock().await;
        let session = {
            let mut state = self.0.state.lock().await;
            let session = state.session.take();
            *state = State::default();
            session
        };
        Self::close_session(session).await;
        // Explicit disconnect discards ownership and every target/reference.
        *self.0.adapter.lock().await = Adapter::default();
        let mut result = self.status().await?;
        result["ok"] = json!(true);
        Ok(result)
    }
    pub async fn reset(&self) -> Result<Value> {
        // Retired unnamed transport cannot be rearmed through Reset.
        if self.0.legacy_guard.is_some() {
            return Err(ExternalError::ManagedSessionRequired);
        }
        self.disconnect().await?;
        self.connect().await
    }
    pub async fn reap(&self) {
        let Ok(_operation) = self.0.operation.try_lock() else {
            return;
        };
        let mut state = self.0.state.lock().await;
        if !state.is_idle() {
            return;
        }
        let session = state.session.take();
        state.connected = false;
        state.catalog.clear();
        drop(state);
        *self.0.adapter.lock().await = Adapter::default();
        Self::close_session(session).await;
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

    fn recovery_policy() -> ExternalPolicy {
        ExternalPolicy {
            external_enabled: true,
            external_mcp_url: "http://127.0.0.1:8931/mcp".into(),
            call_timeout_seconds: 300,
            auto_disconnect_enabled: false,
            idle_timeout_seconds: 300,
            profile_dir_name: "Default".into(),
            extension_token_configured: false,
        }
    }

    #[test]
    fn lost_upstream_session_requires_deliberate_recovery() {
        let policy = recovery_policy();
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

    fn expected_policy() -> ExternalPolicy {
        ExternalPolicy {
            external_enabled: true,
            external_mcp_url: "http://127.0.0.1:7777/mcp".into(),
            call_timeout_seconds: 91,
            auto_disconnect_enabled: true,
            idle_timeout_seconds: 371,
            profile_dir_name: "Custom profile".into(),
            extension_token_configured: false,
        }
    }

    fn stored_configuration(expected: &ExternalPolicy) -> Configuration {
        Configuration {
            revision: 2,
            external_mcp_url: "http://127.0.0.1:8888/named-sessions".into(),
            external_runtime_policy: Some(expected.clone()),
            ..Configuration::default()
        }
    }

    async fn seeded_policy_store(expected: &ExternalPolicy) -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE playwright_configuration (id INTEGER PRIMARY KEY,revision INTEGER NOT NULL,payload TEXT NOT NULL)")
            .execute(&pool).await.unwrap();
        let data = serde_json::to_string(&stored_configuration(expected)).unwrap();
        sqlx::query("INSERT INTO playwright_configuration(id,revision,payload) VALUES(1,2,?1)")
            .bind(data)
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    #[tokio::test]
    async fn durable_owner_policy_overrides_defaults_and_fails_closed() {
        let expected = expected_policy();
        let pool = seeded_policy_store(&expected).await;
        let client = PolicyClient::managed(Store::Sqlite(pool.clone()));
        assert_eq!(client.policy().await.unwrap(), expected);
        let named = PolicyClient::named(Store::Sqlite(pool));
        let named_policy = named.policy().await.unwrap();
        assert!(named_policy.external_enabled);
        assert_eq!(
            named_policy.external_mcp_url,
            "http://127.0.0.1:8888/named-sessions"
        );
    }

    #[tokio::test]
    async fn corrupted_owner_policy_fails_closed() {
        let pool = seeded_policy_store(&expected_policy()).await;
        sqlx::query("UPDATE playwright_configuration SET payload='invalid json' WHERE id=1")
            .execute(&pool)
            .await
            .unwrap();
        let client = PolicyClient::managed(Store::Sqlite(pool));
        assert!(matches!(
            client.policy().await,
            Err(ExternalError::PolicyUnavailable)
        ));
    }
}
