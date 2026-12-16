//! Shared MCP presentation boundary. Only implemented operations are advertised.
//! The existing private HTTP runtime hosts this handler; no new OAuth authority.
use std::{sync::Arc, time::Instant};

use briareus_hand_core::{AccountDirectory, HandError, Telemetry};
use rmcp::{
    ErrorData, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock,
        GetPromptRequestParams, GetPromptResponse, GetPromptResult, Implementation,
        ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult, ListToolsResult,
        MetaObject, PaginatedRequestParams, PromptMessage, ReadResourceRequestParams,
        ReadResourceResponse, ReadResourceResult, Role, ServerCapabilities, ServerConfig, Tool,
    },
    service::{RequestContext, RoleServer},
};
use serde_json::Value;

use crate::{
    accounts::AccountOperation,
    application::{SourceControl, SourceControlProvider},
    ci::CiOperation,
    collaboration::Collaboration,
    domain::{ForkInput, Provider},
    local_git::LocalOperation,
    mutation::MutationOperation,
    policy::{PolicyClient, RuntimePolicy},
    review::ReviewOperation,
    workflow,
};

const FORK: &str = "fork_repository";

fn classify_github_agent_denial(provider: Provider, error: HandError) -> HandError {
    if provider == Provider::GitHub && matches!(error, HandError::Forbidden) {
        error.provider_rejection()
    } else {
        error
    }
}

fn catalog(provider: Provider) -> Vec<Tool> {
    let source = match provider {
        Provider::GitHub => include_str!("github_tools.json"),
        Provider::GitLab => include_str!("gitlab_tools.json"),
    };
    serde_json::from_str(source).expect("static source-control catalog is valid")
}

pub struct SourceControlMcp<D, P> {
    application: Arc<SourceControl<D, P>>,
    telemetry: Telemetry,
    policy: Option<PolicyClient>,
    version: String,
}

impl<D, P> Clone for SourceControlMcp<D, P> {
    fn clone(&self) -> Self {
        Self {
            application: self.application.clone(),
            telemetry: self.telemetry.clone(),
            policy: self.policy.clone(),
            version: self.version.clone(),
        }
    }
}

impl<D: AccountDirectory, P: SourceControlProvider> SourceControlMcp<D, P> {
    pub fn new(application: SourceControl<D, P>, telemetry: Telemetry) -> Self {
        let version = workflow::version(application.source_fingerprint());
        Self {
            application: Arc::new(application),
            telemetry,
            policy: None,
            version,
        }
    }

    pub fn with_policy(mut self, policy: PolicyClient) -> Self {
        self.policy = Some(policy);
        self
    }
    async fn current_policy(&self, account_id: Option<&str>) -> Result<RuntimePolicy, HandError> {
        match &self.policy {
            Some(client) => {
                client
                    .current(self.application.provider(), account_id)
                    .await
            }
            None => Ok(RuntimePolicy::default()),
        }
    }

    async fn dispatch(
        &self,
        name: &str,
        arguments: Value,
        policy: &RuntimePolicy,
    ) -> Result<Value, HandError> {
        if name == workflow::TOOL {
            if arguments.as_object().is_none_or(|v| !v.is_empty()) {
                return Err(HandError::Invalid("workflow takes no arguments".into()));
            }
            return Ok(
                serde_json::json!({"result":workflow::guidance(self.application.workflow_skill())}),
            );
        }
        if name == self.application.provider().create_tool() {
            return self.application.create(arguments).await;
        }
        if Collaboration::tools(self.application.provider()).contains(&name) {
            return self.application.collaborate(name, arguments).await;
        }
        if CiOperation::tools(self.application.provider()).contains(&name) {
            return self.application.ci(name, arguments).await;
        }
        if ReviewOperation::tools(self.application.provider()).contains(&name) {
            return self.application.review(name, arguments).await;
        }
        if AccountOperation::tools(self.application.provider()).contains(&name) {
            return self.application.account(name, arguments).await;
        }
        if MutationOperation::tools(self.application.provider()).contains(&name) {
            return self.application.mutate(name, arguments).await;
        }
        if LocalOperation::TOOLS.contains(&name) {
            return self
                .application
                .local_git(name, arguments, &policy.commit_identity)
                .await;
        }
        if name != FORK {
            return self.application.read(name, arguments).await;
        }
        let input: ForkInput = serde_json::from_value(arguments)
            .map_err(|_| HandError::Invalid("invalid fork arguments".into()))?;
        let result = self.application.fork_repository(input).await?;
        serde_json::to_value(result).map_err(|_| HandError::InvalidResponse)
    }

    async fn execute_traced(
        &self,
        name: &str,
        arguments: Value,
        started: Instant,
    ) -> (Result<Value, HandError>, RuntimePolicy) {
        let account_id = arguments
            .get("account_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let provider = self.application.provider();
        let local = matches!(name, "authorize_local_git" | "push_local_git");
        let policy_result = self.current_policy(local.then_some(account_id)).await;
        let policy_unavailable = policy_result.is_err();
        let policy = policy_result.unwrap_or_default();
        let result = self
            .telemetry
            .instrument_tool(provider.id(), name, started, async {
                if policy_unavailable && (local || policy.is_source_mutation(provider, name)) {
                    Err(HandError::Runtime(
                        "owner-local Git mutation policy unavailable; operation denied",
                    ))
                } else if let Some(denial) = policy.denial(provider, name) {
                    Err(HandError::Invalid(denial.message(provider).into()))
                } else {
                    self.dispatch(name, arguments, &policy)
                        .await
                        .map_err(|error| classify_github_agent_denial(provider, error))
                }
            })
            .await;
        (result, policy)
    }
}

impl<D: AccountDirectory + 'static, P: SourceControlProvider + 'static> ServerHandler
    for SourceControlMcp<D, P>
{
    fn get_info(&self) -> ServerConfig {
        let provider = self.application.provider();
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
        .with_server_info(Implementation::new(provider.id(), self.version.clone()))
        .with_instructions(workflow::instructions(provider))
    }
    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(workflow::resources(
            self.application.provider(),
        )))
    }
    async fn list_resource_templates(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        Ok(ListResourceTemplatesResult::with_all_items(
            workflow::templates(self.application.provider()),
        ))
    }
    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let content = workflow::read(
            self.application.provider(),
            self.application.workflow_skill(),
            &request.uri,
        )
        .ok_or_else(|| ErrorData::resource_not_found("unknown workflow resource", None))?;
        Ok(ReadResourceResult::new(vec![content]).into())
    }
    async fn list_prompts(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        Ok(ListPromptsResult::with_all_items(workflow::prompts()))
    }
    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        if request.name != workflow::PROMPT
            || request.arguments.as_ref().is_some_and(|v| !v.is_empty())
        {
            return Err(ErrorData::invalid_params(
                "unknown workflow prompt or unexpected arguments",
                None,
            ));
        }
        Ok(GetPromptResult::new(vec![PromptMessage::new_text(
            Role::User,
            workflow::guidance(self.application.workflow_skill()),
        )])
        .with_description(workflow::PROMPT_DESCRIPTION)
        .into())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let provider = self.application.provider();
        let policy = self.current_policy(None).await.unwrap_or_default();
        let mut tools: Vec<Tool> = catalog(provider)
            .into_iter()
            .filter(|tool| {
                tool.name == FORK
                    || tool.name == self.application.provider().create_tool()
                    || self.application.read_tools().contains(&tool.name.as_ref())
                    || LocalOperation::TOOLS.contains(&tool.name.as_ref())
                    || MutationOperation::tools(provider).contains(&tool.name.as_ref())
                    || AccountOperation::tools(provider).contains(&tool.name.as_ref())
                    || ReviewOperation::tools(self.application.provider())
                        .contains(&tool.name.as_ref())
                    || CiOperation::tools(self.application.provider()).contains(&tool.name.as_ref())
                    || Collaboration::tools(self.application.provider())
                        .contains(&tool.name.as_ref())
            })
            .collect();
        if self.policy.is_some() {
            for tool in &mut tools {
                if let Some(prefix) = policy.description_prefix(provider, &tool.name) {
                    tool.description = Some(
                        format!(
                            "{prefix} {}",
                            tool.description.as_deref().unwrap_or_default()
                        )
                        .into(),
                    );
                }
            }
        }
        tools.push(workflow::tool());
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let started = Instant::now();
        let name = if request.name == workflow::TOOL {
            workflow::TOOL
        } else if request.name == FORK {
            FORK
        } else if request.name == self.application.provider().create_tool() {
            self.application.provider().create_tool()
        } else {
            self.application
                .read_tools()
                .iter()
                .chain(Collaboration::tools(self.application.provider()))
                .chain(CiOperation::tools(self.application.provider()))
                .chain(ReviewOperation::tools(self.application.provider()))
                .chain(AccountOperation::tools(self.application.provider()))
                .chain(MutationOperation::tools(self.application.provider()))
                .chain(LocalOperation::TOOLS)
                .copied()
                .find(|name| *name == request.name)
                .unwrap_or("unknown_tool")
        };
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let provider = self.application.provider();
        let (result, policy) = self.execute_traced(name, arguments, started).await;
        let reply = match result {
            Ok(value) => {
                let mut reply = if name == workflow::TOOL {
                    let mut r = CallToolResult::success(vec![ContentBlock::text(
                        value["result"].as_str().unwrap_or_default(),
                    )]);
                    let metadata = serde_json::json!({"fastmcp":{"wrap_result":true},"io.modelcontextprotocol/serverInfo":{"name":provider.id(),"version":self.version}});
                    r.meta = Some(MetaObject(metadata.as_object().unwrap().clone()));
                    r
                } else {
                    CallToolResult::success(vec![ContentBlock::text(value.to_string())])
                };
                reply.structured_content = Some(value);
                if let Some(guidance) = policy
                    .guidance(provider, name)
                    .filter(|_| self.policy.is_some())
                {
                    reply.content.push(ContentBlock::text(guidance));
                    let mut metadata = serde_json::json!({"local_first_guidance":true,"remote_source_mutations_enabled":policy.remote_source_mutations_enabled});
                    if provider == Provider::GitLab {
                        metadata["local_git_transport_enabled"] =
                            serde_json::json!(policy.local_git_transport_enabled);
                    }
                    let mut meta = serde_json::Map::new();
                    meta.insert(format!("koba/{}-workflow", provider.id()), metadata);
                    reply.meta = Some(rmcp::model::MetaObject(meta));
                }
                reply
            }
            Err(error) => {
                let mut message = error.to_string();
                if (name == FORK || name == self.application.provider().create_tool())
                    && matches!(
                        error.root_cause(),
                        HandError::Transport
                            | HandError::InvalidResponse
                            | HandError::UpstreamStatus(500..=599)
                    )
                {
                    message.push_str("; inspect the exact destination before retrying");
                }
                CallToolResult::error(vec![ContentBlock::text(message)])
            }
        };
        Ok(CallToolResponse::Complete(reply))
    }
}

#[cfg(test)]
mod denial_tests {
    use super::*;

    #[test]
    fn github_agent_permission_denial_is_a_rejection_not_a_hand_failure() {
        let denial = classify_github_agent_denial(Provider::GitHub, HandError::Forbidden);
        assert!(denial.is_caller_rejection());
        assert!(matches!(denial.root_cause(), HandError::Forbidden));
        assert_eq!(denial.to_string(), HandError::Forbidden.to_string());

        for error in [
            HandError::Transport,
            HandError::UpstreamStatus(503),
            HandError::InvalidResponse,
            HandError::Unauthorized,
        ] {
            assert!(!classify_github_agent_denial(Provider::GitHub, error).is_caller_rejection());
        }
        assert!(
            !classify_github_agent_denial(Provider::GitLab, HandError::Forbidden)
                .is_caller_rejection()
        );
    }
}
