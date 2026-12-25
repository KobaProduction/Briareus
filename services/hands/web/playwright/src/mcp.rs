//! One stable browser catalog. Routing is explicit and stateless; no global selected backend.
pub(crate) mod adapter;
use crate::{
    browser::{Browser, BrowserError, Interaction, ScreenshotOptions},
    external::ExternalError,
    files::FileError,
    page::PageError,
    policy::{ColorScheme, PolicyError, TabPolicy},
    session_policy::{GUIDANCE, StoreError},
    sessions::{SessionError, Sessions},
    tabs::TabError,
};
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
use briareus_hand_core::{HandError, PlaywrightFlowRecord, Telemetry, ToolOutcome};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde::Deserialize;
use serde_json::Value;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct Hand {
    pub browser: Browser,
    pub sessions: Option<Sessions>,
    pub telemetry: Telemetry,
    pub user_guidance: Option<(GuidanceRepository, Authority)>,
}
pub fn catalog() -> Vec<Tool> {
    serde_json::from_str(include_str!("tools.json")).expect("captured Playwright tool catalog")
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Internal,
    External,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InternalOperation {
    Lifecycle,
    Configuration,
    Navigation,
    Interaction,
    Files,
}

const INTERNAL_GROUPS: &[(InternalOperation, &[&str])] = &[
    (
        InternalOperation::Lifecycle,
        &[
            "browser_diagnostics",
            "browser_status",
            "browser_restart",
            "browser_hard_stop",
            "browser_pages",
            "browser_close_all",
        ],
    ),
    (
        InternalOperation::Configuration,
        &[
            "browser_set_tab_policy",
            "browser_set_theme",
            "browser_set_viewport",
            "browser_set_page_label",
        ],
    ),
    (
        InternalOperation::Navigation,
        &[
            "browser_open",
            "browser_debug_target",
            "browser_snapshot",
            "browser_back",
            "browser_reload",
            "browser_close_page",
        ],
    ),
    (
        InternalOperation::Interaction,
        &[
            "browser_click",
            "browser_fill",
            "browser_press",
            "browser_select_option",
            "browser_wait",
        ],
    ),
    (
        InternalOperation::Files,
        &["browser_upload", "browser_download", "browser_screenshot"],
    ),
];

impl InternalOperation {
    fn classify(name: &str) -> Result<Self> {
        INTERNAL_GROUPS
            .iter()
            .find_map(|(group, names)| names.contains(&name).then_some(*group))
            .ok_or(Failure::Unknown)
    }
}

// The shared private MCP transport is stateless. A caller selects a backend
// with an explicit mode, or by supplying an opaque External page handle.
// Never store a process-global selection or assume a transport session ID.
// No unnamed External MCP connector: an explicit named session_id is required.
fn structured(value: Value) -> CallToolResult {
    let mut reply = CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
    reply.structured_content = Some(value);
    reply
}
fn mode_for(explicit: Option<Mode>, args: &Value) -> Result<Mode> {
    let target = args
        .get("page_id")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty());
    let inferred = target.map(|id| {
        if adapter::external_page(id) {
            Mode::External
        } else {
            Mode::Internal
        }
    });
    let mode = explicit.or(inferred).unwrap_or_default();
    if inferred.is_some_and(|target_mode| target_mode != mode) {
        return Err(ExternalError::StaleTarget.into());
    }
    Ok(mode)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Connect {
    mode: Mode,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Disconnect {
    mode: Mode,
}

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("invalid browser tool arguments")]
    Invalid,
    #[error("unknown browser tool")]
    Unknown,
    #[error(
        "External browser requires session_id. Call browser_sessions, then pass the chosen session_id on every browser call."
    )]
    SessionRequired,
    #[error(transparent)]
    Browser(#[from] BrowserError),
    #[error(transparent)]
    External(#[from] ExternalError),
    #[error(transparent)]
    Session(#[from] SessionError),
}
fn external_failure_detail(error: &ExternalError) -> &'static str {
    match error {
        ExternalError::ManualRecoveryRequired => "prior_group_exists",
        ExternalError::ManagedSessionRequired => "use_named_session",
        ExternalError::StateUnavailable => "valkey_unavailable",
        _ => "upstream",
    }
}

fn session_failure_detail(error: &SessionError) -> (&'static str, &'static str) {
    match error {
        SessionError::Policy(StoreError::Unavailable) => ("session_policy", "database_unavailable"),
        SessionError::Policy(StoreError::StoredPayloadInvalid) => {
            ("session_policy", "stored_payload_invalid")
        }
        SessionError::Policy(StoreError::StoredPolicyInvalid) => {
            ("session_policy", "stored_policy_invalid")
        }
        SessionError::Policy(StoreError::StoredRevisionMismatch) => {
            ("session_policy", "stored_revision_mismatch")
        }
        SessionError::State(_) => ("managed", "valkey_unavailable"),
        SessionError::Policy(StoreError::ConnectionNotArmed) => ("managed", "approval_not_armed"),
        SessionError::Browser(error) => ("external", external_failure_detail(error)),
        _ => ("session", "policy"),
    }
}

fn expected_external(error: &ExternalError) -> bool {
    matches!(
        error,
        ExternalError::ManualRecoveryRequired
            | ExternalError::ManagedSessionRequired
            | ExternalError::Configuration
            | ExternalError::Disconnected
            | ExternalError::Unknown
            | ExternalError::Invalid
            | ExternalError::NewTabConfirmationRequired
            | ExternalError::Unsupported
            | ExternalError::StaleTarget
            | ExternalError::RemoteScreenshot
    )
}

fn expected_session(error: &SessionError) -> bool {
    match error {
        SessionError::Denied
        | SessionError::TabIdentityChanged
        | SessionError::Policy(
            StoreError::ConnectionNotArmed | StoreError::NotFound | StoreError::Invalid,
        ) => true,
        SessionError::Browser(error) => expected_external(error),
        _ => false,
    }
}

fn expected_tab(error: &TabError) -> bool {
    matches!(
        error,
        TabError::Missing
            | TabError::Closing
            | TabError::Limit(_)
            | TabError::Label
            | TabError::Operator
    )
}

fn expected_policy(error: &PolicyError) -> bool {
    matches!(
        error,
        PolicyError::AgentDisabled
            | PolicyError::DeveloperDisabled
            | PolicyError::PageLocked
            | PolicyError::Invalid
    )
}

fn expected_file(error: &FileError) -> bool {
    matches!(
        error,
        FileError::Path
            | FileError::Missing
            | FileError::Exists
            | FileError::NotFile
            | FileError::Limit
    )
}

fn expected_browser(error: &BrowserError) -> bool {
    match error {
        BrowserError::Url => true,
        BrowserError::Page(error) => {
            matches!(
                error,
                PageError::Input
                    | PageError::StaleRef
                    | PageError::Overlay
                    | PageError::Navigation(_)
                    | PageError::LoadTimeout
            )
        }
        BrowserError::Tab(error) => expected_tab(error),
        BrowserError::Policy(error) => expected_policy(error),
        BrowserError::File(error) => expected_file(error),
        _ => false,
    }
}

impl Failure {
    fn safe_diagnostics(&self) -> (&'static str, &'static str) {
        match self {
            Self::Browser(BrowserError::Snapshot { stage, source }) => {
                (stage, source.failure_category())
            }
            Self::Browser(error) => ("operation", error.failure_category()),
            Self::External(error) => ("external", external_failure_detail(error)),
            Self::Session(error) => session_failure_detail(error),
            Self::SessionRequired => ("managed", "session_id_required"),
            Self::Invalid => ("arguments", "invalid"),
            Self::Unknown => ("dispatch", "unknown"),
        }
    }

    fn expected(&self) -> bool {
        match self {
            Self::Invalid | Self::SessionRequired | Self::Unknown => true,
            Self::Session(error) => expected_session(error),
            Self::External(error) => expected_external(error),
            Self::Browser(error) => expected_browser(error),
        }
    }
}
type Result<T> = std::result::Result<T, Failure>;

fn tool_result_kind(result: &Result<CallToolResult>) -> (&'static str, &'static str) {
    match result {
        Ok(reply) if reply.is_error == Some(true) => ("upstream_error", "provider_reply"),
        Ok(_) => ("success", "tool_completed"),
        Err(Failure::External(_)) => ("error", "external_backend"),
        Err(Failure::Session(_)) => ("error", "managed_policy_or_transport"),
        Err(Failure::Browser(_)) => ("error", "internal_browser"),
        Err(_) => ("rejected", "invalid_or_unknown"),
    }
}

fn tool_outcome(result: &Result<CallToolResult>) -> std::result::Result<(), HandError> {
    match result {
        Ok(reply) if reply.is_error == Some(true) => Err(HandError::Transport),
        Ok(_) => Ok(()),
        Err(error) if error.expected() => Err(HandError::Invalid("browser caller rejected".into())),
        Err(_) => Err(HandError::Transport),
    }
}

fn complete_tool_result(result: Result<CallToolResult>) -> CallToolResponse {
    let mut reply = result
        .unwrap_or_else(|error| CallToolResult::error(vec![ContentBlock::text(error.to_string())]));
    reply.result_type = Some(ResultType::COMPLETE);
    CallToolResponse::Complete(reply)
}

fn arguments<T: serde::de::DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| Failure::Invalid)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    page_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Open {
    url: String,
    #[serde(default)]
    page_id: String,
    #[serde(default)]
    new_tab: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Label {
    page_id: String,
    label: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    page_id: String,
    #[serde(default)]
    max_text_chars: Option<usize>,
    #[serde(default)]
    max_elements: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ref {
    page_id: String,
    #[serde(rename = "ref")]
    reference: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fill {
    page_id: String,
    #[serde(rename = "ref")]
    reference: String,
    value: String,
    #[serde(default)]
    press_enter: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Press {
    page_id: String,
    #[serde(rename = "ref")]
    reference: String,
    key: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Select {
    page_id: String,
    #[serde(rename = "ref")]
    reference: String,
    value: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    page_id: String,
    #[serde(rename = "ref")]
    reference: String,
    workspace_path: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Download {
    page_id: String,
    #[serde(rename = "ref")]
    reference: String,
    #[serde(default)]
    workspace_path: String,
    #[serde(default)]
    overwrite: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Screenshot {
    page_id: String,
    workspace_path: String,
    #[serde(default = "yes")]
    full_page: bool,
    #[serde(default)]
    overwrite: bool,
}
fn yes() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Viewport {
    page_id: String,
    width: u32,
    height: u32,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    page_id: String,
    #[serde(default = "network_idle")]
    state: String,
    #[serde(default = "default_wait")]
    timeout_seconds: f64,
}
fn network_idle() -> String {
    "networkidle".into()
}
fn default_wait() -> f64 {
    30.
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Theme {
    color_scheme: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    max_tabs: usize,
    idle_close_enabled: bool,
    idle_timeout_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreationArgs {
    #[serde(default)]
    label: String,
    #[serde(default)]
    rights: Option<crate::session_policy::Rights>,
}

enum ConsentProtocol {
    InputRequired,
    Elicitation,
}

trait IntoInteraction {
    fn into_action(self) -> (String, Interaction);
}

impl IntoInteraction for Ref {
    fn into_action(self) -> (String, Interaction) {
        (
            self.page_id,
            Interaction::Click {
                reference: self.reference,
            },
        )
    }
}

impl IntoInteraction for Fill {
    fn into_action(self) -> (String, Interaction) {
        (
            self.page_id,
            Interaction::Fill {
                reference: self.reference,
                value: self.value,
                press_enter: self.press_enter,
            },
        )
    }
}

impl IntoInteraction for Press {
    fn into_action(self) -> (String, Interaction) {
        (
            self.page_id,
            Interaction::Press {
                reference: self.reference,
                key: self.key,
            },
        )
    }
}

impl IntoInteraction for Select {
    fn into_action(self) -> (String, Interaction) {
        (
            self.page_id,
            Interaction::Select {
                reference: self.reference,
                value: self.value,
            },
        )
    }
}

impl IntoInteraction for Wait {
    fn into_action(self) -> (String, Interaction) {
        (
            self.page_id,
            Interaction::Wait {
                state: self.state,
                timeout_seconds: self.timeout_seconds,
            },
        )
    }
}

impl IntoInteraction for Upload {
    fn into_action(self) -> (String, Interaction) {
        (
            self.page_id,
            Interaction::Upload {
                reference: self.reference,
                workspace_path: self.workspace_path,
            },
        )
    }
}

impl IntoInteraction for Viewport {
    fn into_action(self) -> (String, Interaction) {
        (
            self.page_id,
            Interaction::Viewport {
                width: self.width,
                height: self.height,
            },
        )
    }
}

impl From<Policy> for TabPolicy {
    fn from(value: Policy) -> Self {
        Self {
            max_tabs: value.max_tabs,
            idle_close_enabled: value.idle_close_enabled,
            idle_timeout_seconds: value.idle_timeout_seconds,
        }
    }
}

fn theme_scheme(value: Value) -> Result<ColorScheme> {
    let args: Theme = arguments(value)?;
    match args.color_scheme.trim().to_ascii_lowercase().as_str() {
        "system" => Ok(ColorScheme::System),
        "light" => Ok(ColorScheme::Light),
        "dark" => Ok(ColorScheme::Dark),
        _ => Err(Failure::Invalid),
    }
}

fn require_empty(value: Value) -> Result<()> {
    let _: Empty = arguments(value)?;
    Ok(())
}

impl Hand {
    async fn guidance(&self) -> String {
        // Browser discovery and Internal Chromium must remain available when
        // the managed-session policy store is unreachable. Guidance is not a
        // grant: managed External operations still fail closed at policy read.
        match &self.sessions {
            Some(sessions) => {
                match tokio::time::timeout(Duration::from_secs(2), sessions.configuration()).await {
                    Ok(Ok(config)) => config.prompt_english,
                    _ => GUIDANCE.to_owned(),
                }
            }
            None => GUIDANCE.to_owned(),
        }
    }
    async fn perform_action<T>(&self, value: Value) -> Result<Value>
    where
        T: serde::de::DeserializeOwned + IntoInteraction,
    {
        let (page_id, action) = arguments::<T>(value)?.into_action();
        Ok(self.browser.interact(page_id, action).await?)
    }

    async fn page_action(&self, value: Value, action: Interaction) -> Result<Value> {
        let args: Page = arguments(value)?;
        Ok(self.browser.interact(args.page_id, action).await?)
    }

    async fn download_file(&self, value: Value) -> Result<Value> {
        let args: Download = arguments(value)?;
        Ok(self
            .browser
            .download(
                args.page_id,
                args.reference,
                args.workspace_path,
                args.overwrite,
            )
            .await?)
    }

    async fn capture_screenshot(&self, value: Value) -> Result<Value> {
        let args: Screenshot = arguments(value)?;
        let options = ScreenshotOptions {
            full_page: args.full_page,
            overwrite: args.overwrite,
        };
        Ok(self
            .browser
            .screenshot(args.page_id, args.workspace_path, options)
            .await?)
    }

    async fn dispatch_lifecycle(&self, name: &str, value: Value) -> Result<Value> {
        require_empty(value)?;
        Ok(match name {
            "browser_diagnostics" => self.browser.diagnostics().await?,
            "browser_status" => self.browser.status().await?,
            "browser_restart" => self.browser.restart().await?,
            "browser_hard_stop" => self.browser.hard_stop().await?,
            "browser_pages" => self.browser.pages().await?,
            "browser_close_all" => self.browser.close_all(false).await?,
            _ => return Err(Failure::Unknown),
        })
    }

    async fn dispatch_configuration(&self, name: &str, value: Value) -> Result<Value> {
        Ok(match name {
            "browser_set_tab_policy" => {
                let args: Policy = arguments(value)?;
                self.browser.set_tab_policy(args.into()).await?
            }
            "browser_set_theme" => self.browser.set_theme(theme_scheme(value)?).await?,
            "browser_set_viewport" => return self.perform_action::<Viewport>(value).await,
            "browser_set_page_label" => {
                let args: Label = arguments(value)?;
                self.browser
                    .set_label(&args.page_id, &args.label, false)
                    .await?
            }
            _ => return Err(Failure::Unknown),
        })
    }

    async fn snapshot_page(&self, value: Value) -> Result<Value> {
        let args: Snapshot = arguments(value)?;
        Ok(self
            .browser
            .snapshot(args.page_id, args.max_text_chars, args.max_elements)
            .await?)
    }

    async fn dispatch_navigation(&self, name: &str, value: Value) -> Result<Value> {
        Ok(match name {
            "browser_open" => {
                let args: Open = arguments(value)?;
                self.browser.open(args.url, args.page_id).await?
            }
            "browser_debug_target" => {
                let args: Page = arguments(value)?;
                self.browser.debug_target(&args.page_id).await?
            }
            "browser_snapshot" => return self.snapshot_page(value).await,
            "browser_back" => return self.page_action(value, Interaction::Back).await,
            "browser_reload" => return self.page_action(value, Interaction::Reload).await,
            "browser_close_page" => {
                let args: Page = arguments(value)?;
                self.browser.close_page(args.page_id, false).await?
            }
            _ => return Err(Failure::Unknown),
        })
    }

    async fn dispatch_interaction(&self, name: &str, value: Value) -> Result<Value> {
        match name {
            "browser_click" => self.perform_action::<Ref>(value).await,
            "browser_fill" => self.perform_action::<Fill>(value).await,
            "browser_press" => self.perform_action::<Press>(value).await,
            "browser_select_option" => self.perform_action::<Select>(value).await,
            "browser_wait" => self.perform_action::<Wait>(value).await,
            _ => Err(Failure::Unknown),
        }
    }

    async fn dispatch_files(&self, name: &str, value: Value) -> Result<Value> {
        match name {
            "browser_upload" => self.perform_action::<Upload>(value).await,
            "browser_download" => self.download_file(value).await,
            "browser_screenshot" => self.capture_screenshot(value).await,
            _ => Err(Failure::Unknown),
        }
    }

    async fn dispatch(&self, name: &str, value: Value) -> Result<Value> {
        match InternalOperation::classify(name)? {
            InternalOperation::Lifecycle => self.dispatch_lifecycle(name, value).await,
            InternalOperation::Configuration => self.dispatch_configuration(name, value).await,
            InternalOperation::Navigation => self.dispatch_navigation(name, value).await,
            InternalOperation::Interaction => self.dispatch_interaction(name, value).await,
            InternalOperation::Files => self.dispatch_files(name, value).await,
        }
    }

    async fn selected_status(&self, mode: Mode) -> Result<Value> {
        if mode == Mode::External {
            return Err(Failure::SessionRequired);
        }
        let mut status = self.browser.status().await?;
        status["mode"] = serde_json::json!("internal");
        status["capabilities"] = serde_json::json!({"common":catalog().iter()
            .filter(|t| !matches!(t.name.as_ref(), "browser_connect" | "browser_disconnect" | "browser_capability"))
            .map(|t| t.name.as_ref()).collect::<Vec<_>>(), "advanced":[]});
        status["connected"] =
            serde_json::json!(status["context_usable"].as_bool().unwrap_or(false));
        Ok(status)
    }

    async fn route_creation(
        sessions: &Sessions,
        request: &CallToolRequestParams,
        context: RequestContext<RoleServer>,
        incoming: &Value,
        args: CreationArgs,
    ) -> CallToolResponse {
        let configuration = match sessions.configuration().await {
            Ok(value) => value,
            Err(error) => return Self::creation_error(error.to_string()),
        };
        let roundtrip = request.request_state.is_some() || request.input_responses.is_some();
        if roundtrip {
            return Self::complete_creation(sessions, request, incoming, args).await;
        }
        if configuration.can_create_session(chrono::Utc::now().timestamp()) {
            return Self::create_session(sessions, args).await;
        }
        Self::request_creation(sessions, context, incoming, args).await
    }

    /// Consent is bound to the exact arguments and used once.
    async fn create_via_mcp(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> CallToolResponse {
        let incoming = Value::Object(request.arguments.clone().unwrap_or_default());
        let Ok(args) = arguments::<CreationArgs>(incoming.clone()) else {
            return Self::creation_error(Failure::Invalid.to_string());
        };
        let Some(sessions) = &self.sessions else {
            return Self::creation_error("Playwright session storage is unavailable".into());
        };
        Self::route_creation(sessions, &request, context, &incoming, args).await
    }

    async fn create_session(sessions: &Sessions, args: CreationArgs) -> CallToolResponse {
        match sessions.create(args.label, args.rights).await {
            Ok(created) => Self::creation_success(created),
            Err(error) => Self::creation_error(error.to_string()),
        }
    }

    fn creation_confirmed(result: &ElicitResult) -> bool {
        result.action == ElicitationAction::Accept
            && result
                .content
                .as_ref()
                .and_then(|v| v.get("approved"))
                .and_then(Value::as_bool)
                == Some(true)
    }

    fn approval_answer(request: &CallToolRequestParams) -> bool {
        request.input_responses.as_ref().is_some_and(|responses| {
            responses.len() == 1
                && responses
                    .get("approval")
                    .and_then(|value| serde_json::from_value::<ElicitResult>(value.clone()).ok())
                    .as_ref()
                    .is_some_and(Self::creation_confirmed)
        })
    }

    async fn consume_creation_proof(
        sessions: &Sessions,
        request: &CallToolRequestParams,
        incoming: &Value,
    ) -> std::result::Result<(), &'static str> {
        let (Some(nonce), Some(_), Some(runtime)) = (
            request.request_state.as_deref(),
            request.input_responses.as_ref(),
            sessions.runtime(),
        ) else {
            return Err("MCP creation approval state is incomplete");
        };
        if !runtime
            .consume_creation_challenge(nonce, incoming)
            .await
            .is_ok_and(|approved| approved)
        {
            return Err(
                "MCP session creation approval expired, was already used, or did not match the request",
            );
        }
        Ok(())
    }

    async fn complete_creation(
        sessions: &Sessions,
        request: &CallToolRequestParams,
        incoming: &Value,
        args: CreationArgs,
    ) -> CallToolResponse {
        if let Err(message) = Self::consume_creation_proof(sessions, request, incoming).await {
            return Self::creation_error(message.into());
        }
        if !Self::approval_answer(request) {
            return Self::creation_error(
                "The user did not approve creation of this browser session".into(),
            );
        }
        Self::create_approved_session(sessions, args).await
    }

    async fn create_approved_session(sessions: &Sessions, args: CreationArgs) -> CallToolResponse {
        match sessions
            .create_approved(args.label, args.rights, true)
            .await
        {
            Ok(created) => Self::creation_success(created),
            Err(error) => Self::creation_error(error.to_string()),
        }
    }

    fn creation_consent_form(protocol: ConsentProtocol) -> ElicitRequestParams {
        let message = "Allow this agent to create a named External Playwright browser session with the requested rights? This does not grant access to any unrelated Chrome tabs.";
        let title = match protocol {
            ConsentProtocol::InputRequired => {
                serde_json::json!({"type":"boolean","title":"Approve browser session creation"})
            }
            ConsentProtocol::Elicitation => serde_json::json!({"type":"boolean"}),
        };
        serde_json::from_value(serde_json::json!({
            "mode":"form", "message":message,
            "requestedSchema":{"type":"object","properties":{"approved":title},"required":["approved"]}
        })).expect("fixed elicitation schema")
    }

    async fn request_creation(
        sessions: &Sessions,
        context: RequestContext<RoleServer>,
        incoming: &Value,
        args: CreationArgs,
    ) -> CallToolResponse {
        if context
            .protocol_version()
            .is_some_and(|v| v >= ProtocolVersion::V_2026_07_28)
        {
            return Self::request_modern_creation(sessions, incoming).await;
        }
        if context
            .client_capabilities()
            .is_some_and(|c| c.elicitation.is_some())
        {
            return Self::request_legacy_creation(sessions, context, args).await;
        }
        Self::creation_error("Agent session creation is disabled and this MCP client cannot request user approval. Enable the five-minute creation window in Control Panel.".into())
    }

    async fn request_modern_creation(sessions: &Sessions, incoming: &Value) -> CallToolResponse {
        let Some(runtime) = sessions.runtime() else {
            return Self::creation_error("Temporary MCP creation approval is unavailable. Use the five-minute operator window.".into());
        };
        let nonce = match runtime.issue_creation_challenge(incoming).await {
            Ok(value) => value,
            Err(_) => return Self::creation_error("Temporary MCP creation approval is unavailable. Use the five-minute operator window.".into()),
        };
        let elicitation =
            ElicitRequest::new(Self::creation_consent_form(ConsentProtocol::InputRequired));
        let mut requests = InputRequests::new();
        requests.insert("approval".into(), InputRequest::Elicitation(elicitation));
        CallToolResponse::InputRequired(InputRequiredResult::new(Some(requests), Some(nonce)))
    }

    async fn request_legacy_creation(
        sessions: &Sessions,
        context: RequestContext<RoleServer>,
        args: CreationArgs,
    ) -> CallToolResponse {
        let approved = context
            .peer
            .create_elicitation_with_timeout(
                Self::creation_consent_form(ConsentProtocol::Elicitation),
                Some(Duration::from_secs(90)),
            )
            .await
            .ok()
            .is_some_and(|result| Self::creation_confirmed(&result));
        if approved {
            return Self::create_approved_session(sessions, args).await;
        }
        Self::creation_error("MCP client did not approve session creation".into())
    }

    fn creation_success(session: crate::session_policy::Session) -> CallToolResponse {
        CallToolResponse::Complete(structured(
            serde_json::to_value(session).expect("session serializable"),
        ))
    }
    fn creation_error(message: String) -> CallToolResponse {
        CallToolResponse::Complete(CallToolResult::error(vec![ContentBlock::text(message)]))
    }

    fn take_session_id(value: &mut Value) -> Result<Option<String>> {
        let options = value.as_object_mut().ok_or(Failure::Invalid)?;
        let Some(raw) = options.remove("session_id") else {
            return Ok(None);
        };
        let id = raw
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or(Failure::Invalid)?;
        if options
            .remove("mode")
            .is_some_and(|mode| mode != "external")
        {
            return Err(Failure::Invalid);
        }
        Ok(Some(id.to_owned()))
    }

    async fn route_named(&self, id: &str, name: &str, value: Value) -> Result<CallToolResult> {
        let sessions = self.sessions.as_ref().ok_or(Failure::Invalid)?;
        match name {
            "browser_status" | "browser_diagnostics" => {
                let _: Empty = arguments(value)?;
                Ok(structured(sessions.status(id).await?))
            }
            "browser_connect" => {
                let _: Empty = arguments(value)?;
                Ok(structured(sessions.connect(id).await?))
            }
            "browser_disconnect" => {
                let _: Empty = arguments(value)?;
                Ok(structured(sessions.disconnect(id).await?))
            }
            _ => Ok(sessions
                .call(id, name, value, self.browser.settings())
                .await?),
        }
    }

    async fn connect_internal(&self, value: Value) -> Result<CallToolResult> {
        let args: Connect = arguments(value)?;
        if args.mode == Mode::External {
            return Err(Failure::SessionRequired);
        }
        let mut status = self.selected_status(Mode::Internal).await?;
        status["ok"] = serde_json::json!(true);
        status["routing"] = serde_json::json!({"mode":"internal","scope":"per_call"});
        Ok(structured(status))
    }

    fn disconnect_internal(value: Value) -> Result<CallToolResult> {
        let args: Disconnect = arguments(value)?;
        Err(if args.mode == Mode::External {
            Failure::SessionRequired
        } else {
            Failure::External(ExternalError::Unsupported)
        })
    }

    async fn status_internal(
        &self,
        value: Value,
        explicit: Option<Mode>,
    ) -> Result<CallToolResult> {
        let _: Empty = arguments(value)?;
        if explicit.is_none() {
            return Ok(structured(
                self.dispatch("browser_status", serde_json::json!({}))
                    .await?,
            ));
        }
        Ok(structured(self.selected_status(Mode::Internal).await?))
    }

    async fn route_internal(&self, name: &str, mut value: Value) -> Result<CallToolResult> {
        let explicit = value
            .as_object_mut()
            .ok_or(Failure::Invalid)?
            .remove("mode")
            .map(arguments::<Mode>)
            .transpose()?;
        if mode_for(explicit, &value)? == Mode::External {
            return Err(Failure::SessionRequired);
        }
        match name {
            "browser_status" => self.status_internal(value, explicit).await,
            "browser_capability" => Err(Failure::External(ExternalError::Unsupported)),
            _ => Ok(structured(self.dispatch(name, value).await?)),
        }
    }

    async fn route(&self, name: &str, mut value: Value) -> Result<CallToolResult> {
        if name == "browser_sessions" {
            let _: Empty = arguments(value)?;
            let sessions = self.sessions.as_ref().ok_or(Failure::Invalid)?;
            return Ok(structured(sessions.list().await?));
        }
        if let Some(id) = Self::take_session_id(&mut value)? {
            return self.route_named(&id, name, value).await;
        }
        match name {
            "browser_connect" => self.connect_internal(value).await,
            "browser_disconnect" => Self::disconnect_internal(value),
            _ => self.route_internal(name, value).await,
        }
    }

    async fn run_tool(
        &self,
        name: &str,
        admitted: bool,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult> {
        if request.input_responses.is_some() || request.request_state.is_some() {
            return Err(Failure::Invalid);
        }
        if !admitted {
            return Err(Failure::Unknown);
        }
        self.route(name, Value::Object(request.arguments.unwrap_or_default()))
            .await
    }

    fn observe_tool_result(&self, name: &str, started: Instant, result: &Result<CallToolResult>) {
        let (stage, detail) = tool_result_kind(result);
        crate::flow::step("request.completed", stage, detail);
        let outcome = tool_outcome(result);
        self.telemetry.record_outcome_with_safe_details_typed(
            ToolOutcome::new("playwright", name, started, outcome.as_ref().map(|_| ())),
            result.as_ref().err().map(Failure::safe_diagnostics),
        );
    }

    fn record_catalog_discovery(&self) {
        self.telemetry.record_playwright_flow(PlaywrightFlowRecord {
            call_id: &uuid::Uuid::new_v4().simple().to_string(),
            route: "catalog",
            session_id: "",
            page_target: "omitted",
            new_tab: "unspecified",
            tool: "tools/list",
            stage: "catalog.discover",
            outcome: "success",
            detail: "catalog_published",
        });
    }

    async fn execute(&self, request: CallToolRequestParams) -> CallToolResponse {
        let started = Instant::now();
        let name = request.name.to_string();
        let admitted = catalog().iter().any(|tool| tool.name.as_ref() == name);
        // Unknown or untrusted names never become an OTLP dimension.
        let safe = if admitted {
            name.as_str()
        } else {
            "unknown_tool"
        };
        let context = crate::flow::Flow::from_request(self.telemetry.clone(), &request, safe);
        crate::flow::scope(context, async {
            crate::flow::step("request.received", "start", "mcp_tool_call");
            let result = self.run_tool(&name, admitted, request).await;
            self.observe_tool_result(safe, started, &result);
            complete_tool_result(result)
        })
        .await
    }
}

fn apply_catalog_guidance(tools: &mut [Tool], guidance: &str) {
    for tool in tools {
        if matches!(
            tool.name.as_ref(),
            "browser_pages" | "browser_open" | "browser_sessions"
        ) {
            let base = tool.description.as_deref().unwrap_or("");
            tool.description = Some(format!("{base} Agent guidance (English): {guidance}").into());
        }
    }
}

async fn playwright_help(
    hand: &Hand,
    args: serde_json::Map<String, Value>,
    context: &RequestContext<RoleServer>,
) -> std::result::Result<Value, ErrorData> {
    let mut tools = catalog();
    let guidance = hand.guidance().await;
    apply_catalog_guidance(&mut tools, &guidance);
    unified_help::resolve_with_user(
        unified_help::Guide {
            uri: "skill://playwright/SKILL.md",
            markdown: include_str!("../README.md"),
        },
        args,
        context,
        hand.user_guidance
            .as_ref()
            .map(|(repo, authority)| (repo, authority)),
        &tools,
    )
    .await
}

impl Hand {
    async fn run_tool_worker(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let owner = self.clone();
        let worker_context = context.clone();
        tokio::spawn(async move {
            if request.name.as_ref() == "browser_session_create" {
                owner.create_via_mcp(request, worker_context).await
            } else {
                owner.execute(request).await
            }
        })
        .await
        .map_err(|_| ErrorData::internal_error("browser operation worker stopped", None))
    }
}

impl ServerHandler for Hand {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new("playwright", env!("CARGO_PKG_VERSION")))
            .with_instructions("Call get_help without arguments for the bundled Hand guide; use get_help with a published tool name for its schema. Developer guidance is read-only. User guidance is available only to verified callers when supported.")
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        let mut tools = catalog();
        let guidance = self.guidance().await;
        apply_catalog_guidance(&mut tools, &guidance);
        self.record_catalog_discovery();
        tools.push(unified_help::tool());
        Ok(ListToolsResult::with_all_items(tools))
    }
    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(vec![]))
    }
    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::with_all_items(vec![]))
    }
    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListPromptsResult, ErrorData> {
        // Briareus guidance is the only prompt published without a named session.
        let mut prompts = Vec::new();
        prompts.push(serde_json::from_value(serde_json::json!({"name":"browser_workflow","title":"Briareus browser workflow","description":"English instructions for choosing Internal and named External sessions","arguments":[]}))
            .expect("fixed browser prompt declaration"));
        Ok(ListPromptsResult::with_all_items(prompts))
    }
    async fn read_resource(
        &self,
        _: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceResponse, ErrorData> {
        Err(ErrorData::invalid_params(
            "External resources are not available without an explicit named session",
            None,
        ))
    }
    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<GetPromptResponse, ErrorData> {
        if request.name == "browser_workflow" {
            if request.arguments.as_ref().is_some_and(|a| !a.is_empty()) {
                return Err(ErrorData::invalid_params(
                    "unexpected browser prompt arguments",
                    None,
                ));
            }
            let guidance = self.guidance().await;
            return Ok(
                GetPromptResult::new(vec![PromptMessage::new_text(Role::User, guidance)])
                    .with_description("Briareus Internal-first browser instructions")
                    .into(),
            );
        }
        Err(ErrorData::invalid_params("unknown Playwright prompt", None))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        if request.name.as_ref() == unified_help::TOOL {
            let response =
                playwright_help(self, request.arguments.unwrap_or_default(), &context).await?;
            return Ok(CallToolResponse::Complete(CallToolResult::structured(
                response,
            )));
        }

        let tool = request.name.to_string();
        let arguments = request.arguments.clone().unwrap_or_default();
        let mut response = self.run_tool_worker(request, context.clone()).await?;
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut response);
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn safe_diagnostics_are_static_and_keep_real_failures_as_errors() {
        let evaluation = Failure::Browser(BrowserError::Snapshot {
            stage: "evaluate",
            source: Box::new(BrowserError::Page(PageError::Evaluation)),
        });
        assert!(!evaluation.expected());
        assert_eq!(
            evaluation.safe_diagnostics(),
            ("evaluate", "javascript_exception")
        );
        let open_transport =
            Failure::Browser(BrowserError::Cdp(crate::cdp::CdpError::Disconnected));
        assert_eq!(
            open_transport.safe_diagnostics(),
            ("operation", "cdp_disconnected")
        );
        assert!(!open_transport.expected());
    }

    #[test]
    fn safe_diagnostics_redact_private_browser_errors_and_classify_caller_denials() {
        let private = Failure::Browser(BrowserError::Page(PageError::Navigation(
            "private destination and customer data".into(),
        )));
        assert_eq!(private.safe_diagnostics().1, "navigation");
        assert!(private.expected());
        assert!(!format!("{:?}", private.safe_diagnostics()).contains("customer"));
        let load_deadline = Failure::Browser(BrowserError::Page(PageError::LoadTimeout));
        assert_eq!(load_deadline.safe_diagnostics().1, "load_deadline");
        assert!(load_deadline.expected());
        let cdp_deadline = Failure::Browser(BrowserError::Cdp(crate::cdp::CdpError::Deadline));
        assert_eq!(cdp_deadline.safe_diagnostics().1, "cdp_deadline");
        assert!(!cdp_deadline.expected());
        let caller = Failure::Browser(BrowserError::Tab(TabError::Missing));
        assert!(caller.expected());
        assert_eq!(caller.safe_diagnostics().1, "target_state");
    }

    #[test]
    fn stored_policy_failures_have_precise_safe_telemetry_categories() {
        let cases = [
            (StoreError::Unavailable, "database_unavailable"),
            (StoreError::StoredPayloadInvalid, "stored_payload_invalid"),
            (StoreError::StoredPolicyInvalid, "stored_policy_invalid"),
            (
                StoreError::StoredRevisionMismatch,
                "stored_revision_mismatch",
            ),
        ];
        for (error, category) in cases {
            let failure = Failure::Session(SessionError::Policy(error));
            assert_eq!(failure.safe_diagnostics(), ("session_policy", category));
            assert!(
                !failure.expected(),
                "an infrastructure or durable-policy failure is not caller misuse"
            );
        }
    }

    #[test]
    fn managed_browser_rejections_keep_external_classification() {
        for error in [
            ExternalError::ManualRecoveryRequired,
            ExternalError::ManagedSessionRequired,
            ExternalError::Unsupported,
            ExternalError::StaleTarget,
        ] {
            assert_known_external_rejection_remains_invalid(error);
        }
        assert_external_state_unavailable_remains_transport_error();
    }

    fn assert_known_external_rejection_remains_invalid(error: ExternalError) {
        let category = external_failure_detail(&error);
        let failure = Failure::Session(SessionError::Browser(error));
        assert_eq!(failure.safe_diagnostics(), ("external", category));
        assert!(
            failure.expected(),
            "known external session state is caller rejection"
        );
        let result: Result<CallToolResult> = Err(failure);
        assert!(matches!(tool_outcome(&result), Err(HandError::Invalid(_))));
    }

    fn assert_external_state_unavailable_remains_transport_error() {
        let failure = Failure::Session(SessionError::Browser(ExternalError::StateUnavailable));
        assert_eq!(
            failure.safe_diagnostics(),
            ("external", "valkey_unavailable")
        );
        assert!(
            !failure.expected(),
            "unavailable owner state remains an error"
        );
        let result: Result<CallToolResult> = Err(failure);
        assert!(matches!(tool_outcome(&result), Err(HandError::Transport)));
    }

    #[test]
    fn tool_outcome_distinguishes_success_from_provider_error() {
        let success = Ok(CallToolResult::success(vec![]));
        let provider = Ok(CallToolResult::error(vec![]));
        assert_eq!(tool_result_kind(&success), ("success", "tool_completed"));
        assert!(tool_outcome(&success).is_ok());
        assert_eq!(
            tool_result_kind(&provider),
            ("upstream_error", "provider_reply")
        );
        assert!(matches!(tool_outcome(&provider), Err(HandError::Transport)));
    }

    #[test]
    fn tool_outcome_distinguishes_caller_from_browser_transport() {
        let caller: Result<CallToolResult> = Err(Failure::Invalid);
        let runtime: Result<CallToolResult> = Err(Failure::Browser(BrowserError::Cdp(
            crate::cdp::CdpError::Disconnected,
        )));
        assert_eq!(
            tool_result_kind(&caller),
            ("rejected", "invalid_or_unknown")
        );
        assert!(matches!(tool_outcome(&caller), Err(HandError::Invalid(_))));
        assert_eq!(tool_result_kind(&runtime), ("error", "internal_browser"));
        assert!(matches!(tool_outcome(&runtime), Err(HandError::Transport)));
    }

    #[test]
    fn internal_operation_routes_cover_all_non_session_tools() {
        let special = [
            "browser_sessions",
            "browser_session_create",
            "browser_connect",
            "browser_disconnect",
            "browser_capability",
        ];
        let tools = catalog();
        assert_eq!(tools.len() - special.len(), 24);
        for tool in &tools {
            let name = tool.name.as_ref();
            assert_eq!(
                InternalOperation::classify(name).is_ok(),
                !special.contains(&name),
                "{name}"
            );
        }
    }

    #[test]
    fn typed_interaction_input_preserves_fill_arguments() {
        let args: Fill = arguments(json!({
            "page_id": "tab-1", "ref": "field", "value": "payload", "press_enter": true
        }))
        .unwrap();
        let (page, operation) = args.into_action();
        assert_eq!(page, "tab-1");
        assert!(
            matches!(operation, Interaction::Fill { reference, value, press_enter: true }
            if reference == "field" && value == "payload")
        );
    }

    #[test]
    fn typed_interaction_input_preserves_wait_defaults_and_viewport() {
        let args: Wait = arguments(json!({"page_id": "tab-2"})).unwrap();
        let (page, operation) = args.into_action();
        assert_eq!(page, "tab-2");
        assert!(
            matches!(operation, Interaction::Wait { state, timeout_seconds }
            if state == "networkidle" && timeout_seconds == 30.0)
        );
        let viewport: Viewport =
            arguments(json!({"page_id":"tab-3","width":900,"height":600})).unwrap();
        assert!(matches!(
            viewport.into_action().1,
            Interaction::Viewport {
                width: 900,
                height: 600
            }
        ));
    }

    #[test]
    fn captured_catalog_is_exact_and_unique() {
        let tools = catalog();
        assert_eq!(tools.len(), 29);
        let names: std::collections::BTreeSet<_> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(names.len(), 29);
        for name in [
            "browser_open",
            "browser_snapshot",
            "browser_download",
            "browser_status",
            "browser_connect",
            "browser_disconnect",
            "browser_capability",
        ] {
            assert!(names.contains(name));
        }
        assert!(!names.iter().any(|n| n.starts_with("devtools_")
            || n.starts_with("external_")
            || n.starts_with("browser_external_")));
    }

    #[test]
    fn browser_open_arguments_reject_unknown_fields() {
        let _: Open = arguments(json!({"url":"https://example.test"})).unwrap();
        assert!(arguments::<Open>(json!({"url":"https://example.test","extra":true})).is_err());
    }
}
