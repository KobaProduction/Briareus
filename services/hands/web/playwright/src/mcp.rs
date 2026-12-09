//! One stable browser catalog. Routing is explicit and stateless; no global selected backend.
pub(crate) mod adapter;
use crate::{
    browser::{Browser, BrowserError, Interaction},
    external::ExternalError,
    files::FileError,
    page::PageError,
    policy::{ColorScheme, PolicyError, TabPolicy},
    session_policy::{GUIDANCE, StoreError},
    sessions::{SessionError, Sessions},
    tabs::TabError,
};
use briareus_hand_core::{HandError, PlaywrightFlowRecord, Telemetry};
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
impl Failure {
    fn safe_diagnostics(&self) -> (&'static str, &'static str) {
        match self {
            Self::Browser(BrowserError::Snapshot { stage, source }) => {
                (stage, source.failure_category())
            }
            Self::Browser(error) => ("operation", error.failure_category()),
            Self::External(crate::external::ExternalError::ManualRecoveryRequired) => {
                ("external", "prior_group_exists")
            }
            Self::External(crate::external::ExternalError::ManagedSessionRequired) => {
                ("external", "use_named_session")
            }
            Self::External(crate::external::ExternalError::StateUnavailable) => {
                ("external", "valkey_unavailable")
            }
            Self::External(_) => ("external", "upstream"),
            Self::Session(SessionError::Policy(StoreError::Unavailable)) => {
                ("session_policy", "database_unavailable")
            }
            Self::Session(SessionError::Policy(StoreError::StoredPayloadInvalid)) => {
                ("session_policy", "stored_payload_invalid")
            }
            Self::Session(SessionError::Policy(StoreError::StoredPolicyInvalid)) => {
                ("session_policy", "stored_policy_invalid")
            }
            Self::Session(SessionError::Policy(StoreError::StoredRevisionMismatch)) => {
                ("session_policy", "stored_revision_mismatch")
            }
            Self::Session(SessionError::State(_)) => ("managed", "valkey_unavailable"),
            Self::Session(SessionError::Policy(StoreError::ConnectionNotArmed)) => {
                ("managed", "approval_not_armed")
            }
            Self::Session(_) => ("session", "policy"),
            Self::SessionRequired => ("managed", "session_id_required"),
            Self::Invalid => ("arguments", "invalid"),
            Self::Unknown => ("dispatch", "unknown"),
        }
    }

    fn expected(&self) -> bool {
        matches!(
            self,
            Self::Invalid
                | Self::SessionRequired
                | Self::Unknown
                | Self::Session(
                    SessionError::Denied
                        | SessionError::TabIdentityChanged
                        | SessionError::Policy(
                            crate::session_policy::StoreError::ConnectionNotArmed
                                | crate::session_policy::StoreError::NotFound
                                | crate::session_policy::StoreError::Invalid
                        )
                )
                | Self::External(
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
                | Self::Browser(
                    BrowserError::Url
                        | BrowserError::Page(
                            PageError::Input | PageError::StaleRef | PageError::Overlay
                        )
                        | BrowserError::Tab(
                            TabError::Missing
                                | TabError::Closing
                                | TabError::Limit(_)
                                | TabError::Label
                                | TabError::Operator
                        )
                        | BrowserError::Policy(
                            PolicyError::AgentDisabled
                                | PolicyError::DeveloperDisabled
                                | PolicyError::PageLocked
                                | PolicyError::Invalid
                        )
                        | BrowserError::File(
                            FileError::Path
                                | FileError::Missing
                                | FileError::Exists
                                | FileError::NotFile
                                | FileError::Limit
                        )
                )
        )
    }
}
type Result<T> = std::result::Result<T, Failure>;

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
    async fn dispatch(&self, name: &str, value: Value) -> Result<Value> {
        let b = &self.browser;
        Ok(match name {
            "browser_diagnostics" => {
                let _: Empty = arguments(value)?;
                b.diagnostics().await?
            }
            "browser_status" => {
                let _: Empty = arguments(value)?;
                b.status().await?
            }
            "browser_restart" => {
                let _: Empty = arguments(value)?;
                b.restart().await?
            }
            "browser_hard_stop" => {
                let _: Empty = arguments(value)?;
                b.hard_stop().await?
            }
            "browser_pages" => {
                let _: Empty = arguments(value)?;
                b.pages().await?
            }
            "browser_open" => {
                let a: Open = arguments(value)?;
                b.open(a.url, a.page_id).await?
            }
            "browser_set_tab_policy" => {
                let a: Policy = arguments(value)?;
                b.set_tab_policy(TabPolicy {
                    max_tabs: a.max_tabs,
                    idle_close_enabled: a.idle_close_enabled,
                    idle_timeout_seconds: a.idle_timeout_seconds,
                })
                .await?
            }
            "browser_close_all" => {
                let _: Empty = arguments(value)?;
                b.close_all(false).await?
            }
            "browser_set_theme" => {
                let a: Theme = arguments(value)?;
                let scheme = match a.color_scheme.trim().to_ascii_lowercase().as_str() {
                    "system" => ColorScheme::System,
                    "light" => ColorScheme::Light,
                    "dark" => ColorScheme::Dark,
                    _ => return Err(Failure::Invalid),
                };
                b.set_theme(scheme).await?
            }
            "browser_debug_target" => {
                let a: Page = arguments(value)?;
                b.debug_target(&a.page_id).await?
            }
            "browser_set_viewport" => {
                let a: Viewport = arguments(value)?;
                b.interact(
                    a.page_id,
                    Interaction::Viewport {
                        width: a.width,
                        height: a.height,
                    },
                )
                .await?
            }
            "browser_set_page_label" => {
                let a: Label = arguments(value)?;
                b.set_label(&a.page_id, &a.label, false).await?
            }
            "browser_snapshot" => {
                let a: Snapshot = arguments(value)?;
                b.snapshot(a.page_id, a.max_text_chars, a.max_elements)
                    .await?
            }
            "browser_click" => {
                let a: Ref = arguments(value)?;
                b.interact(
                    a.page_id,
                    Interaction::Click {
                        reference: a.reference,
                    },
                )
                .await?
            }
            "browser_fill" => {
                let a: Fill = arguments(value)?;
                b.interact(
                    a.page_id,
                    Interaction::Fill {
                        reference: a.reference,
                        value: a.value,
                        press_enter: a.press_enter,
                    },
                )
                .await?
            }
            "browser_press" => {
                let a: Press = arguments(value)?;
                b.interact(
                    a.page_id,
                    Interaction::Press {
                        reference: a.reference,
                        key: a.key,
                    },
                )
                .await?
            }
            "browser_select_option" => {
                let a: Select = arguments(value)?;
                b.interact(
                    a.page_id,
                    Interaction::Select {
                        reference: a.reference,
                        value: a.value,
                    },
                )
                .await?
            }
            "browser_upload" => {
                let a: Upload = arguments(value)?;
                b.interact(
                    a.page_id,
                    Interaction::Upload {
                        reference: a.reference,
                        workspace_path: a.workspace_path,
                    },
                )
                .await?
            }
            "browser_download" => {
                let a: Download = arguments(value)?;
                b.download(a.page_id, a.reference, a.workspace_path, a.overwrite)
                    .await?
            }
            "browser_screenshot" => {
                let a: Screenshot = arguments(value)?;
                b.screenshot(a.page_id, a.workspace_path, a.full_page, a.overwrite)
                    .await?
            }
            "browser_wait" => {
                let a: Wait = arguments(value)?;
                b.interact(
                    a.page_id,
                    Interaction::Wait {
                        state: a.state,
                        timeout_seconds: a.timeout_seconds,
                    },
                )
                .await?
            }
            "browser_back" => {
                let a: Page = arguments(value)?;
                b.interact(a.page_id, Interaction::Back).await?
            }
            "browser_reload" => {
                let a: Page = arguments(value)?;
                b.interact(a.page_id, Interaction::Reload).await?
            }
            "browser_close_page" => {
                let a: Page = arguments(value)?;
                b.close_page(a.page_id, false).await?
            }
            _ => return Err(Failure::Unknown),
        })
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

    /// Consent is bound to the exact agent-supplied creation arguments and used once.
    /// A client without a supported MCP confirmation protocol cannot create when
    /// global admission is disabled; it must use the operator's five-minute window.
    async fn create_via_mcp(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> CallToolResponse {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Create {
            #[serde(default)]
            label: String,
            #[serde(default)]
            rights: Option<crate::session_policy::Rights>,
        }
        let incoming = Value::Object(request.arguments.unwrap_or_default());
        let args: Create = match arguments(incoming.clone()) {
            Ok(v) => v,
            Err(e) => return Self::creation_error(e.to_string()),
        };
        let Some(sessions) = &self.sessions else {
            return Self::creation_error("Playwright session storage is unavailable".into());
        };
        let configuration = match sessions.configuration().await {
            Ok(c) => c,
            Err(e) => return Self::creation_error(e.to_string()),
        };
        let has_roundtrip = request.request_state.is_some() || request.input_responses.is_some();
        if configuration.can_create_session(chrono::Utc::now().timestamp()) && !has_roundtrip {
            return match sessions.create(args.label, args.rights).await {
                Ok(created) => Self::creation_success(created),
                Err(e) => Self::creation_error(e.to_string()),
            };
        }
        if has_roundtrip {
            let (Some(nonce), Some(responses), Some(runtime)) = (
                request.request_state.as_deref(),
                request.input_responses.as_ref(),
                sessions.runtime(),
            ) else {
                return Self::creation_error("MCP creation approval state is incomplete".into());
            };
            let verified = runtime.consume_creation_challenge(nonce, &incoming).await;
            if !matches!(verified, Ok(true)) {
                return Self::creation_error("MCP session creation approval expired, was already used, or did not match the request".into());
            }
            let approved = responses.len() == 1
                && responses
                    .get("approval")
                    .and_then(|v| serde_json::from_value::<ElicitResult>(v.clone()).ok())
                    .is_some_and(|result| {
                        result.action == ElicitationAction::Accept
                            && result
                                .content
                                .as_ref()
                                .and_then(|c| c.get("approved"))
                                .and_then(Value::as_bool)
                                == Some(true)
                    });
            if !approved {
                return Self::creation_error(
                    "The user did not approve creation of this browser session".into(),
                );
            }
            return match sessions
                .create_approved(args.label, args.rights, true)
                .await
            {
                Ok(created) => Self::creation_success(created),
                Err(e) => Self::creation_error(e.to_string()),
            };
        }
        let consent_message = "Allow this agent to create a named External Playwright browser session with the requested rights? This does not grant access to any unrelated Chrome tabs.";
        // New MCP protocol uses a round-trip InputRequired result; the nonce is
        // stored on the server and consumed at most once on an exact retry.
        if context
            .protocol_version()
            .is_some_and(|v| v >= ProtocolVersion::V_2026_07_28)
        {
            let Some(runtime) = sessions.runtime() else {
                return Self::creation_error("Temporary MCP creation approval is unavailable. Use the five-minute operator window.".into());
            };
            let nonce = match runtime.issue_creation_challenge(&incoming).await {
                Ok(nonce) => nonce,
                Err(_) => return Self::creation_error("Temporary MCP creation approval is unavailable. Use the five-minute operator window.".into()),
            };
            let form: ElicitRequestParams = serde_json::from_value(serde_json::json!({
                "mode":"form", "message":consent_message,
                "requestedSchema":{"type":"object","properties":{"approved":{"type":"boolean","title":"Approve browser session creation"}},"required":["approved"]}
            })).expect("fixed elicitation schema");
            let elicitation = ElicitRequest::new(form);
            let mut requests = InputRequests::new();
            requests.insert("approval".into(), InputRequest::Elicitation(elicitation));
            return CallToolResponse::InputRequired(InputRequiredResult::new(
                Some(requests),
                Some(nonce),
            ));
        }
        // Older client versions can ask directly, but only when capability
        // was advertised; unsupported/failed consent never implies approval.
        if context
            .client_capabilities()
            .is_some_and(|c| c.elicitation.is_some())
        {
            let form = serde_json::from_value(serde_json::json!({
                "mode":"form", "message":consent_message,
                "requestedSchema":{"type":"object","properties":{"approved":{"type":"boolean"}},"required":["approved"]}
            })).expect("fixed form schema");
            let result = context
                .peer
                .create_elicitation_with_timeout(form, Some(Duration::from_secs(90)))
                .await;
            let approved = result.ok().is_some_and(|r| {
                r.action == ElicitationAction::Accept
                    && r.content
                        .as_ref()
                        .and_then(|c| c.get("approved"))
                        .and_then(Value::as_bool)
                        == Some(true)
            });
            if approved {
                return match sessions
                    .create_approved(args.label, args.rights, true)
                    .await
                {
                    Ok(created) => Self::creation_success(created),
                    Err(e) => Self::creation_error(e.to_string()),
                };
            }
            return Self::creation_error("MCP client did not approve session creation".into());
        }
        Self::creation_error("Agent session creation is disabled and this MCP client cannot request user approval. Enable the five-minute creation window in Control Panel.".into())
    }

    fn creation_success(session: crate::session_policy::Session) -> CallToolResponse {
        CallToolResponse::Complete(structured(
            serde_json::to_value(session).expect("session serializable"),
        ))
    }
    fn creation_error(message: String) -> CallToolResponse {
        CallToolResponse::Complete(CallToolResult::error(vec![ContentBlock::text(message)]))
    }

    async fn route(&self, name: &str, mut value: Value) -> Result<CallToolResult> {
        if name == "browser_sessions" {
            let _: Empty = arguments(value)?;
            let sessions = self.sessions.as_ref().ok_or(Failure::Invalid)?;
            return Ok(structured(sessions.list().await?));
        }
        // A named session selects its own upstream connection and target inventory.
        // Unlike a global mode switch, selection is explicit on each call.
        if let Some(session_id) = value
            .as_object_mut()
            .ok_or(Failure::Invalid)?
            .remove("session_id")
        {
            let id = session_id
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or(Failure::Invalid)?;
            if value
                .as_object_mut()
                .and_then(|v| v.remove("mode"))
                .is_some_and(|v| v != "external")
            {
                return Err(Failure::Invalid);
            }
            let sessions = self.sessions.as_ref().ok_or(Failure::Invalid)?;
            let result = if name == "browser_status" || name == "browser_diagnostics" {
                let _: Empty = arguments(value)?;
                return Ok(structured(sessions.status(id).await?));
            } else if name == "browser_connect" {
                let _: Empty = arguments(value)?;
                return Ok(structured(sessions.connect(id).await?));
            } else if name == "browser_disconnect" {
                let _: Empty = arguments(value)?;
                return Ok(structured(sessions.disconnect(id).await?));
            } else {
                sessions
                    .call(id, name, value, self.browser.settings())
                    .await?
            };
            return Ok(result);
        }
        if name == "browser_connect" {
            let a: Connect = arguments(value)?;
            if a.mode == Mode::External {
                return Err(Failure::SessionRequired);
            }
            let mut status = self.selected_status(Mode::Internal).await?;
            status["ok"] = serde_json::json!(true);
            status["routing"] = serde_json::json!({"mode":"internal","scope":"per_call"});
            return Ok(structured(status));
        }
        if name == "browser_disconnect" {
            let a: Disconnect = arguments(value)?;
            return Err(if a.mode == Mode::External {
                Failure::SessionRequired
            } else {
                Failure::External(ExternalError::Unsupported)
            });
        }
        let explicit = value
            .as_object_mut()
            .ok_or(Failure::Invalid)?
            .remove("mode")
            .map(arguments::<Mode>)
            .transpose()?;
        let mode = mode_for(explicit, &value)?;
        if mode == Mode::External {
            return Err(Failure::SessionRequired);
        }
        if name == "browser_status" {
            let _: Empty = arguments(value)?;
            if explicit.is_none() {
                return Ok(structured(
                    self.dispatch(name, serde_json::json!({})).await?,
                ));
            }
            return Ok(structured(self.selected_status(Mode::Internal).await?));
        }
        if name == "browser_capability" {
            return Err(Failure::External(ExternalError::Unsupported));
        }
        Ok(structured(self.dispatch(name, value).await?))
    }

    async fn execute(&self, request: CallToolRequestParams) -> CallToolResponse {
        let started = Instant::now();
        let name = request.name.to_string();
        let admitted = catalog().iter().any(|t| t.name.as_ref() == name);
        // Unknown or untrusted names never become an OTLP dimension.
        let safe = if admitted {
            name.as_str()
        } else {
            "unknown_tool"
        };
        let context = crate::flow::Flow::from_request(self.telemetry.clone(), &request, safe);
        crate::flow::scope(context, async {
            crate::flow::step("request.received", "start", "mcp_tool_call");
            let result = if request.input_responses.is_some() || request.request_state.is_some() {
                Err(Failure::Invalid)
            } else if admitted {
                self.route(&name, Value::Object(request.arguments.unwrap_or_default()))
                    .await
            } else {
                Err(Failure::Unknown)
            };
            let (outcome_stage, outcome_detail) = match &result {
                Ok(reply) if reply.is_error == Some(true) => ("upstream_error", "provider_reply"),
                Ok(_) => ("success", "tool_completed"),
                Err(Failure::External(_)) => ("error", "external_backend"),
                Err(Failure::Session(_)) => ("error", "managed_policy_or_transport"),
                Err(Failure::Browser(_)) => ("error", "internal_browser"),
                Err(_) => ("rejected", "invalid_or_unknown"),
            };
            crate::flow::step("request.completed", outcome_stage, outcome_detail);
            let outcome = match &result {
                Ok(reply) if reply.is_error == Some(true) => Err(HandError::Transport),
                Ok(_) => Ok(()),
                Err(error) if error.expected() => {
                    Err(HandError::Invalid("browser caller rejected".into()))
                }
                Err(_) => Err(HandError::Transport),
            };
            // Preserve Gateway-owned audit and the existing classified error.
            let detail = result.as_ref().err().map(Failure::safe_diagnostics);
            self.telemetry.record_outcome_with_safe_details(
                "playwright",
                safe,
                started,
                outcome.as_ref().map(|_| ()),
                detail,
            );
            let mut reply = result
                .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.to_string())]));
            reply.result_type = Some(ResultType::COMPLETE);
            CallToolResponse::Complete(reply)
        })
        .await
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
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        let mut tools = catalog();
        let guidance = self.guidance().await;
        for tool in &mut tools {
            if matches!(
                tool.name.as_ref(),
                "browser_pages" | "browser_open" | "browser_sessions"
            ) {
                let base = tool.description.as_deref().unwrap_or("");
                tool.description =
                    Some(format!("{base} Agent guidance (English): {guidance}").into());
            }
        }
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
        let owner = self.clone();
        tokio::spawn(async move {
            if request.name.as_ref() == "browser_session_create" {
                owner.create_via_mcp(request, context).await
            } else {
                owner.execute(request).await
            }
        })
        .await
        .map_err(|_| ErrorData::internal_error("browser operation worker stopped", None))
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
        let private = Failure::Browser(BrowserError::Page(PageError::Navigation(
            "private destination and customer data".into(),
        )));
        assert_eq!(private.safe_diagnostics().1, "navigation");
        assert!(!format!("{:?}", private.safe_diagnostics()).contains("customer"));
        let open_transport =
            Failure::Browser(BrowserError::Cdp(crate::cdp::CdpError::Disconnected));
        assert_eq!(
            open_transport.safe_diagnostics(),
            ("operation", "cdp_disconnected")
        );
        assert!(!open_transport.expected());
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
        let _: Open = arguments(json!({"url":"https://example.test"})).unwrap();
        assert!(arguments::<Open>(json!({"url":"https://example.test","extra":true})).is_err());
    }
}
