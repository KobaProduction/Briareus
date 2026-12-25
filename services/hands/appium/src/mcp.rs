//! Private MCP facade. Gateway is the authentication boundary in V1.
//! The V1 transport is stateless. Each create returns an opaque Hand-issued
//! lease identifier; it is not an OAuth identity or an upstream session ID.
use crate::{
    Error,
    profiles::{FindStrategy, Operation},
    sessions::{Factory, Sessions},
};
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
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
    guidance: Option<GuidanceRepository>,
    authority: Option<Authority>,
}
impl<F: Factory> Clone for Mobile<F> {
    fn clone(&self) -> Self {
        Self {
            sessions: self.sessions.clone(),
            guidance: self.guidance.clone(),
            authority: self.authority.clone(),
        }
    }
}
impl<F: Factory> Mobile<F> {
    async fn help(
        &self,
        args: serde_json::Map<String, Value>,
        context: &RequestContext<RoleServer>,
    ) -> Result<Value, ErrorData> {
        let response = unified_help::resolve_with_user(
            unified_help::Guide {
                uri: "skill://appium/SKILL.md",
                markdown: include_str!("../README.md"),
            },
            args,
            context,
            self.guidance.as_ref().zip(self.authority.as_ref()),
            &mobile_tool_catalog(),
        )
        .await?;
        Ok(response)
    }
    pub fn from_shared(sessions: Arc<Sessions<F>>) -> Self {
        Self {
            sessions,
            guidance: None,
            authority: None,
        }
    }
    pub fn with_guidance(mut self, repository: GuidanceRepository, authority: Authority) -> Self {
        self.guidance = Some(repository);
        self.authority = Some(authority);
        self
    }
    pub fn new(sessions: Sessions<F>) -> Self {
        Self {
            sessions: Arc::new(sessions),
            guidance: None,
            authority: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyArguments {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectedProfileArguments {
    profile_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeasedSessionArguments {
    profile_id: String,
    lease_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindElementArguments {
    profile_id: String,
    lease_id: String,
    strategy: FindStrategy,
    selector: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TapElementArguments {
    profile_id: String,
    lease_id: String,
    element_id: String,
}

fn decode_arguments<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|_| Error::InvalidOperation)
}
fn validate_lease_id(value: &str) -> Result<&str, Error> {
    let id = uuid::Uuid::parse_str(value).map_err(|_| Error::NotOwned)?;
    if id.get_version_num() != 4 || id.to_string() != value {
        return Err(Error::NotOwned);
    }
    Ok(value)
}

fn fixed_operation_for_tool(name: &str) -> Option<Operation> {
    match name {
        "get_mobile_ui" => Some(Operation::Hierarchy {}),
        "get_mobile_screenshot" => Some(Operation::Screenshot {}),
        "mobile_back" => Some(Operation::Back {}),
        _ => None,
    }
}
fn tool_definition(name: &'static str, description: &'static str, fields: &[&str]) -> Tool {
    let properties = fields
        .iter()
        .map(|name| ((*name).to_owned(), json!({"type":"string"})))
        .collect::<serde_json::Map<String, Value>>();
    let schema = serde_json::Map::from_iter([
        ("type".to_owned(), json!("object")),
        ("properties".to_owned(), Value::Object(properties)),
        ("required".to_owned(), json!(fields)),
        ("additionalProperties".to_owned(), json!(false)),
    ]);
    Tool::new(name, description, schema)
}

fn ownership_tool_definitions() -> Vec<Tool> {
    vec![
        tool_definition(
            "list_mobile_profiles",
            "List operator-approved mobile device profiles.",
            &[],
        ),
        tool_definition(
            "create_mobile_session",
            "Create an owned remote session and launch the configured test application.",
            &["profile_id"],
        ),
        tool_definition(
            "close_mobile_session",
            "Delete the owned remote session and release its process.",
            &["profile_id", "lease_id"],
        ),
    ]
}

fn inspection_tool_definitions() -> Vec<Tool> {
    vec![
        tool_definition(
            "get_mobile_ui",
            "Read the selected owned session's UI hierarchy.",
            &["profile_id", "lease_id"],
        ),
        tool_definition(
            "get_mobile_screenshot",
            "Capture the selected session's screen as inline PNG data.",
            &["profile_id", "lease_id"],
        ),
        tool_definition(
            "find_mobile_element",
            "Find a native UI element using id, accessibility id or XPath.",
            &["profile_id", "lease_id", "strategy", "selector"],
        ),
    ]
}

fn interaction_tool_definitions() -> Vec<Tool> {
    vec![
        tool_definition(
            "tap_mobile_element",
            "Tap a native element in the selected owned session.",
            &["profile_id", "lease_id", "element_id"],
        ),
        tool_definition(
            "mobile_back",
            "Navigate back in the selected owned session.",
            &["profile_id", "lease_id"],
        ),
    ]
}

pub fn mobile_tool_catalog() -> Vec<Tool> {
    let mut tools = ownership_tool_definitions();
    tools.extend(inspection_tool_definitions());
    tools.extend(interaction_tool_definitions());
    tools
}
impl<F: Factory + 'static> Mobile<F> {
    async fn create_session_tool(&self, args: Value) -> Result<CallToolResult, Error> {
        let selected: SelectedProfileArguments = decode_arguments(args)?;
        let issued = uuid::Uuid::new_v4().to_string();
        self.sessions.create(&issued, &selected.profile_id).await?;
        Ok(CallToolResult::structured(
            json!({"profile_id":selected.profile_id,"lease_id":issued,"created":true}),
        ))
    }

    async fn close_session_tool(&self, args: Value) -> Result<CallToolResult, Error> {
        let selected: LeasedSessionArguments = decode_arguments(args)?;
        self.sessions
            .close(validate_lease_id(&selected.lease_id)?, &selected.profile_id)
            .await?;
        Ok(CallToolResult::structured(
            json!({"profile_id":selected.profile_id,"closed":true}),
        ))
    }

    async fn execute_leased_operation(
        &self,
        selected: LeasedSessionArguments,
        operation: Operation,
    ) -> Result<CallToolResult, Error> {
        self.sessions
            .operate(
                validate_lease_id(&selected.lease_id)?,
                &selected.profile_id,
                &operation,
            )
            .await
    }

    async fn find_element_tool(&self, args: Value) -> Result<CallToolResult, Error> {
        let selected: FindElementArguments = decode_arguments(args)?;
        let operation = Operation::Find {
            strategy: selected.strategy,
            selector: selected.selector,
        };
        self.execute_leased_operation(
            LeasedSessionArguments {
                profile_id: selected.profile_id,
                lease_id: selected.lease_id,
            },
            operation,
        )
        .await
    }

    async fn tap_element_tool(&self, args: Value) -> Result<CallToolResult, Error> {
        let selected: TapElementArguments = decode_arguments(args)?;
        let operation = Operation::Tap {
            element_id: selected.element_id,
        };
        self.execute_leased_operation(
            LeasedSessionArguments {
                profile_id: selected.profile_id,
                lease_id: selected.lease_id,
            },
            operation,
        )
        .await
    }

    async fn dispatch_fixed_operation(
        &self,
        name: &str,
        args: Value,
    ) -> Result<CallToolResult, Error> {
        let operation = fixed_operation_for_tool(name).ok_or(Error::InvalidOperation)?;
        self.execute_leased_operation(decode_arguments(args)?, operation)
            .await
    }

    async fn dispatch_tool(&self, name: &str, args: Value) -> Result<CallToolResult, Error> {
        match name {
            "list_mobile_profiles" => {
                let _: EmptyArguments = decode_arguments(args)?;
                Ok(CallToolResult::structured(self.sessions.list_profiles()))
            }
            "create_mobile_session" => self.create_session_tool(args).await,
            "close_mobile_session" => self.close_session_tool(args).await,
            "find_mobile_element" => self.find_element_tool(args).await,
            "tap_mobile_element" => self.tap_element_tool(args).await,
            _ => self.dispatch_fixed_operation(name, args).await,
        }
    }
}
impl<F: Factory + 'static> ServerHandler for Mobile<F> {
    async fn list_resources(
        &self,
        _: Option<rmcp::model::PaginatedRequestParams>,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListResourcesResult, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://appium/SKILL.md",
            markdown: include_str!("../README.md"),
        };
        Ok(rmcp::model::ListResourcesResult::with_all_items(vec![
            guide.resource(),
        ]))
    }
    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        _: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ReadResourceResponse, rmcp::ErrorData> {
        let guide = unified_help::Guide {
            uri: "skill://appium/SKILL.md",
            markdown: include_str!("../README.md"),
        };
        Ok(rmcp::model::ReadResourceResult::new(vec![guide.read(&request.uri)?]).into())
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_resources().build())
            .with_server_info(Implementation::new("appium", env!("CARGO_PKG_VERSION")))
            .with_instructions("Call get_help without arguments for the bundled Hand guide; use get_help with a published tool name for its schema. Developer guidance is read-only. User guidance is available only to verified callers when supported.")
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            mobile_tool_catalog()
                .into_iter()
                .chain(std::iter::once(unified_help::tool()))
                .collect(),
        ))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name.as_ref() == unified_help::TOOL {
            return Ok(CallToolResponse::Complete(CallToolResult::structured(
                self.help(request.arguments.unwrap_or_default(), &context)
                    .await?,
            )));
        }

        let tool = request.name.to_string();
        let arguments = request.arguments.unwrap_or_default();
        let result = self
            .dispatch_tool(&tool, Value::Object(arguments.clone()))
            .await;
        let mut response = CallToolResponse::Complete(result.unwrap_or_else(|error| {
            CallToolResult::error(vec![ContentBlock::text(error.to_string())])
        }));
        briareus_guidance::apply_separate_hints!(self, &context, &tool, &arguments, &mut response);
        Ok(response)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_tool_names_map_to_explicit_operations_only() {
        assert_eq!(
            fixed_operation_for_tool("get_mobile_ui"),
            Some(Operation::Hierarchy {})
        );
        assert_eq!(
            fixed_operation_for_tool("get_mobile_screenshot"),
            Some(Operation::Screenshot {})
        );
        assert_eq!(
            fixed_operation_for_tool("mobile_back"),
            Some(Operation::Back {})
        );
        assert_eq!(fixed_operation_for_tool("unknown_mobile_tool"), None);
    }
}
