//! Private MCP facade. Gateway is the authentication boundary in V1.
//! The V1 transport is stateless. Each create returns an opaque Hand-issued
//! lease identifier; it is not an OAuth identity or an upstream session ID.
use crate::{
    Error,
    profiles::Operation,
    sessions::{Factory, Sessions},
};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::{RequestContext, RoleServer},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::sync::Arc;

pub struct Mobile<F: Factory> {
    sessions: Arc<Sessions<F>>,
}
impl<F: Factory> Clone for Mobile<F> {
    fn clone(&self) -> Self {
        Self {
            sessions: self.sessions.clone(),
        }
    }
}
impl<F: Factory> Mobile<F> {
    pub fn from_shared(sessions: Arc<Sessions<F>>) -> Self {
        Self { sessions }
    }
    pub fn new(sessions: Sessions<F>) -> Self {
        Self {
            sessions: Arc::new(sessions),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selected {
    profile_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Owned {
    profile_id: String,
    lease_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Find {
    profile_id: String,
    lease_id: String,
    strategy: String,
    selector: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tap {
    profile_id: String,
    lease_id: String,
    element_id: String,
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|_| Error::InvalidOperation)
}
fn lease(value: &str) -> Result<&str, Error> {
    let id = uuid::Uuid::parse_str(value).map_err(|_| Error::NotOwned)?;
    if id.get_version_num() != 4 || id.to_string() != value {
        return Err(Error::NotOwned);
    }
    Ok(value)
}
fn tool(name: &'static str, description: &'static str, fields: &[&str]) -> Tool {
    let properties = fields
        .iter()
        .map(|name| ((*name).to_owned(), json!({"type":"string"})))
        .collect::<serde_json::Map<String, Value>>();
    Tool::new(
        name,
        description,
        json!({"type":"object","properties":properties,
        "required":fields,"additionalProperties":false})
        .as_object()
        .unwrap()
        .clone(),
    )
}

fn ownership_tools() -> Vec<Tool> {
    vec![
        tool(
            "list_mobile_profiles",
            "List operator-approved mobile device profiles.",
            &[],
        ),
        tool(
            "create_mobile_session",
            "Create an owned remote session and launch the configured test application.",
            &["profile_id"],
        ),
        tool(
            "close_mobile_session",
            "Delete the owned remote session and release its process.",
            &["profile_id", "lease_id"],
        ),
    ]
}

fn inspection_tools() -> Vec<Tool> {
    vec![
        tool(
            "get_mobile_ui",
            "Read the selected owned session's UI hierarchy.",
            &["profile_id", "lease_id"],
        ),
        tool(
            "get_mobile_screenshot",
            "Capture the selected session's screen as inline PNG data.",
            &["profile_id", "lease_id"],
        ),
        tool(
            "find_mobile_element",
            "Find a native UI element using id, accessibility id or XPath.",
            &["profile_id", "lease_id", "strategy", "selector"],
        ),
    ]
}

fn interaction_tools() -> Vec<Tool> {
    vec![
        tool(
            "tap_mobile_element",
            "Tap a native element in the selected owned session.",
            &["profile_id", "lease_id", "element_id"],
        ),
        tool(
            "mobile_back",
            "Navigate back in the selected owned session.",
            &["profile_id", "lease_id"],
        ),
    ]
}

fn mobile_tools() -> Vec<Tool> {
    let mut tools = ownership_tools();
    tools.extend(inspection_tools());
    tools.extend(interaction_tools());
    tools
}
impl<F: Factory + 'static> Mobile<F> {
    async fn create_session_tool(&self, args: Value) -> Result<CallToolResult, Error> {
        let selected: Selected = decode(args)?;
        let issued = uuid::Uuid::new_v4().to_string();
        self.sessions.create(&issued, &selected.profile_id).await?;
        Ok(CallToolResult::structured(
            json!({"profile_id":selected.profile_id,"lease_id":issued,"created":true}),
        ))
    }

    async fn close_session_tool(&self, args: Value) -> Result<CallToolResult, Error> {
        let selected: Owned = decode(args)?;
        self.sessions
            .close(lease(&selected.lease_id)?, &selected.profile_id)
            .await?;
        Ok(CallToolResult::structured(
            json!({"profile_id":selected.profile_id,"closed":true}),
        ))
    }

    async fn simple_operation(&self, name: &str, args: Value) -> Result<CallToolResult, Error> {
        let selected: Owned = decode(args)?;
        let operation = match name {
            "get_mobile_ui" => Operation::Hierarchy {},
            "get_mobile_screenshot" => Operation::Screenshot {},
            _ => Operation::Back {},
        };
        self.sessions
            .operate(lease(&selected.lease_id)?, &selected.profile_id, &operation)
            .await
    }

    async fn find_element_tool(&self, args: Value) -> Result<CallToolResult, Error> {
        let selected: Find = decode(args)?;
        let operation = Operation::Find {
            strategy: selected.strategy,
            selector: selected.selector,
        };
        self.sessions
            .operate(lease(&selected.lease_id)?, &selected.profile_id, &operation)
            .await
    }

    async fn tap_element_tool(&self, args: Value) -> Result<CallToolResult, Error> {
        let selected: Tap = decode(args)?;
        let operation = Operation::Tap {
            element_id: selected.element_id,
        };
        self.sessions
            .operate(lease(&selected.lease_id)?, &selected.profile_id, &operation)
            .await
    }

    async fn dispatch_tool(&self, name: &str, args: Value) -> Result<CallToolResult, Error> {
        match name {
            "list_mobile_profiles" => {
                let _: Empty = decode(args)?;
                Ok(CallToolResult::structured(self.sessions.list_profiles()))
            }
            "create_mobile_session" => self.create_session_tool(args).await,
            "close_mobile_session" => self.close_session_tool(args).await,
            "get_mobile_ui" | "get_mobile_screenshot" | "mobile_back" => {
                self.simple_operation(name, args).await
            }
            "find_mobile_element" => self.find_element_tool(args).await,
            "tap_mobile_element" => self.tap_element_tool(args).await,
            _ => Err(Error::InvalidOperation),
        }
    }
}
impl<F: Factory + 'static> ServerHandler for Mobile<F> {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("appium", env!("CARGO_PKG_VERSION")))
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(mobile_tools()))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let result = self.dispatch_tool(request.name.as_ref(), args).await;
        Ok(CallToolResponse::Complete(match result {
            Ok(result) => result,
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        }))
    }
}
