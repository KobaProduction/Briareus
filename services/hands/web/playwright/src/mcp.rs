//! Native Playwright MCP boundary. The original 28 internal tool schemas
//! are retained exactly; the external catalog is exposed only when connected.
use crate::{
    browser::{Browser, BrowserError, Interaction},
    external::{External, ExternalError},
    files::FileError,
    page::PageError,
    policy::{ColorScheme, PolicyError, TabPolicy},
    tabs::TabError,
};
use briareus_hand_core::{AuditReporter, HandError, Telemetry};
use rmcp::{
    ErrorData, ServerHandler,
    model::*,
    service::{RequestContext, RoleServer},
};
use serde::Deserialize;
use serde_json::Value;
use std::time::Instant;

#[derive(Clone)]
pub struct Hand {
    pub browser: Browser,
    pub external: External,
    pub telemetry: Telemetry,
    pub audit: AuditReporter,
}
pub fn catalog() -> Vec<Tool> {
    serde_json::from_str(include_str!("tools.json")).expect("captured Playwright tool catalog")
}
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error("invalid browser tool arguments")]
    Invalid,
    #[error("unknown browser tool")]
    Unknown,
    #[error(transparent)]
    Browser(#[from] BrowserError),
    #[error(transparent)]
    External(#[from] ExternalError),
}
impl Failure {
    fn expected(&self) -> bool {
        matches!(
            self,
            Self::Invalid
                | Self::Unknown
                | Self::External(
                    ExternalError::Configuration
                        | ExternalError::Disconnected
                        | ExternalError::Unknown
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
            "browser_external_status" => {
                let _: Empty = arguments(value)?;
                self.external.status().await?
            }
            "browser_external_connect" => {
                let _: Empty = arguments(value)?;
                self.external.connect().await?
            }
            "browser_external_disconnect" => {
                let _: Empty = arguments(value)?;
                self.external.disconnect().await?
            }
            "browser_external_reset" => {
                let _: Empty = arguments(value)?;
                self.external.reset().await?
            }
            _ => return Err(Failure::Unknown),
        })
    }
    async fn execute(&self, request: CallToolRequestParams) -> CallToolResponse {
        let started = Instant::now();
        let name = request.name.to_string();
        let internal = catalog().iter().any(|t| t.name.as_ref() == name);
        let remote = !internal
            && self
                .external
                .tools()
                .await
                .iter()
                .any(|t| t.name.as_ref() == name);
        // Only admitted, bounded catalog names become telemetry dimensions.
        let safe = if internal || remote {
            name.as_str()
        } else {
            "unknown_tool"
        };
        let result = if request.input_responses.is_some() || request.request_state.is_some() {
            Err(Failure::Invalid)
        } else if internal {
            self.dispatch(&name, Value::Object(request.arguments.unwrap_or_default()))
                .await
                .map(|value| {
                    let mut reply =
                        CallToolResult::success(vec![ContentBlock::text(value.to_string())]);
                    reply.structured_content = Some(value);
                    reply
                })
        } else if remote {
            self.external.call(request).await.map_err(Failure::from)
        } else {
            Err(Failure::Unknown)
        };
        let outcome = match &result {
            Ok(reply) if reply.is_error == Some(true) => Err(HandError::Transport),
            Ok(_) => Ok(()),
            Err(error) if error.expected() => {
                Err(HandError::Invalid("browser caller rejected".into()))
            }
            Err(_) => Err(HandError::Transport),
        };
        // The shared reporter emits only safe operation/category/timing
        // summaries: no URLs, DOM, typed values, screenshots or external data.
        self.audit
            .record_outcome("playwright", safe, "", started, &outcome);
        self.telemetry.record_outcome_with_rejection_warning(
            "playwright",
            safe,
            started,
            outcome.as_ref().map(|_| ()),
            false,
        );
        let mut reply = result
            .unwrap_or_else(|e| CallToolResult::error(vec![ContentBlock::text(e.to_string())]));
        reply.result_type = Some(ResultType::COMPLETE);
        CallToolResponse::Complete(reply)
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
        tools.extend(self.external.tools().await);
        Ok(ListToolsResult::with_all_items(tools))
    }
    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourcesResult, ErrorData> {
        self.external
            .resources()
            .await
            .map(ListResourcesResult::with_all_items)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))
    }
    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListResourceTemplatesResult, ErrorData> {
        self.external
            .resource_templates()
            .await
            .map(ListResourceTemplatesResult::with_all_items)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))
    }
    async fn list_prompts(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListPromptsResult, ErrorData> {
        self.external
            .prompts()
            .await
            .map(ListPromptsResult::with_all_items)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))
    }
    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ReadResourceResponse, ErrorData> {
        self.external
            .read_resource(request)
            .await
            .map(ReadResourceResponse::Complete)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))
    }
    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<GetPromptResponse, ErrorData> {
        self.external
            .get_prompt(request)
            .await
            .map(GetPromptResponse::Complete)
            .map_err(|e| ErrorData::internal_error(e.to_string(), None))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let owner = self.clone();
        tokio::spawn(async move { owner.execute(request).await })
            .await
            .map_err(|_| ErrorData::internal_error("browser operation worker stopped", None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn captured_catalog_is_exact_and_unique() {
        let tools = catalog();
        assert_eq!(tools.len(), 28);
        let names: std::collections::BTreeSet<_> = tools.iter().map(|t| t.name.as_ref()).collect();
        assert_eq!(names.len(), 28);
        for name in [
            "browser_open",
            "browser_snapshot",
            "browser_download",
            "browser_external_status",
            "browser_external_connect",
            "browser_external_reset",
        ] {
            assert!(names.contains(name));
        }
        assert!(
            !names
                .iter()
                .any(|n| n.starts_with("devtools_") || n.starts_with("external_"))
        );
        let _: Open = arguments(json!({"url":"https://example.test"})).unwrap();
        assert!(arguments::<Open>(json!({"url":"https://example.test","extra":true})).is_err());
    }
}
