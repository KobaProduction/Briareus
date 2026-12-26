//! Shared MCP presentation boundary. Only implemented operations are advertised.
//! The existing private HTTP runtime hosts this handler; no new OAuth authority.
use briareus_guidance::{Authority, help as unified_help, storage::GuidanceRepository};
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
    user_guidance: Option<(GuidanceRepository, Authority)>,
}

impl<D, P> Clone for SourceControlMcp<D, P> {
    fn clone(&self) -> Self {
        Self {
            application: self.application.clone(),
            telemetry: self.telemetry.clone(),
            policy: self.policy.clone(),
            version: self.version.clone(),
            user_guidance: self.user_guidance.clone(),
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
            user_guidance: None,
        }
    }

    pub fn guidance_tools(&self) -> Vec<briareus_guidance::instructions::ToolChoice> {
        let provider = self.application.provider();
        catalog(provider)
            .into_iter()
            .filter(|tool| self.supported_operations().any(|name| name == tool.name))
            .chain(std::iter::once(workflow::tool()))
            .map(|tool| briareus_guidance::help::choice(&tool))
            .collect()
    }
    pub fn with_guidance(mut self, repository: GuidanceRepository, authority: Authority) -> Self {
        self.user_guidance = Some((repository, authority));
        self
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

    fn supported_operations(&self) -> impl Iterator<Item = &'static str> + '_ {
        let provider = self.application.provider();
        [workflow::TOOL, FORK, provider.create_tool()]
            .into_iter()
            .chain(self.application.read_tools().iter().copied())
            .chain(Collaboration::tools(provider).iter().copied())
            .chain(CiOperation::tools(provider).iter().copied())
            .chain(ReviewOperation::tools(provider).iter().copied())
            .chain(AccountOperation::tools(provider).iter().copied())
            .chain(MutationOperation::tools(provider).iter().copied())
            .chain(LocalOperation::TOOLS.iter().copied())
    }

    fn workflow_guidance(&self, arguments: &Value) -> Result<Value, HandError> {
        if arguments.as_object().is_none_or(|value| !value.is_empty()) {
            return Err(HandError::Invalid("workflow takes no arguments".into()));
        }
        let guidance = workflow::guidance(self.application.workflow_skill());
        Ok(serde_json::json!({"result":guidance}))
    }

    async fn fork(&self, arguments: Value) -> Result<Value, HandError> {
        let input: ForkInput = serde_json::from_value(arguments)
            .map_err(|_| HandError::Invalid("invalid fork arguments".into()))?;
        let result = self.application.fork_repository(input).await?;
        serde_json::to_value(result).map_err(|_| HandError::InvalidResponse)
    }

    async fn dispatch(
        &self,
        name: &str,
        arguments: Value,
        policy: &RuntimePolicy,
    ) -> Result<Value, HandError> {
        let provider = self.application.provider();
        match name {
            workflow::TOOL => self.workflow_guidance(&arguments),
            name if name == provider.create_tool() => self.application.create(arguments).await,
            name if LocalOperation::TOOLS.contains(&name) => {
                self.application
                    .local_git(name, arguments, &policy.commit_identity)
                    .await
            }
            FORK => self.fork(arguments).await,
            name => {
                self.dispatch_provider_operation(provider, name, arguments)
                    .await
            }
        }
    }

    async fn dispatch_provider_operation(
        &self,
        provider: Provider,
        name: &str,
        arguments: Value,
    ) -> Result<Value, HandError> {
        match name {
            name if Collaboration::tools(provider).contains(&name) => {
                self.application.collaborate(name, arguments).await
            }
            name if CiOperation::tools(provider).contains(&name) => {
                self.application.ci(name, arguments).await
            }
            name if ReviewOperation::tools(provider).contains(&name) => {
                self.application.review(name, arguments).await
            }
            name if AccountOperation::tools(provider).contains(&name) => {
                self.application.account(name, arguments).await
            }
            name if MutationOperation::tools(provider).contains(&name) => {
                self.application.mutate(name, arguments).await
            }
            name => self.application.read(name, arguments).await,
        }
    }

    async fn dispatch_with_policy(
        &self,
        name: &str,
        arguments: Value,
        policy: &RuntimePolicy,
        unavailable: bool,
    ) -> Result<Value, HandError> {
        let provider = self.application.provider();
        let local = matches!(name, "authorize_local_git" | "push_local_git");
        if unavailable && (local || policy.is_source_mutation(provider, name)) {
            return Err(HandError::Runtime(
                "owner-local Git mutation policy unavailable; operation denied",
            ));
        }
        if let Some(denial) = policy.denial(provider, name) {
            return Err(HandError::Invalid(denial.message(provider).into()));
        }
        self.dispatch(name, arguments, policy)
            .await
            .map_err(|error| classify_github_agent_denial(provider, error))
    }

    async fn execute_traced(
        &self,
        name: &str,
        arguments: Value,
        started: Instant,
    ) -> (Result<Value, HandError>, RuntimePolicy) {
        let account_id = tool_account(&arguments);
        let provider = self.application.provider();
        let local = matches!(name, "authorize_local_git" | "push_local_git");
        let policy_result = self.current_policy(local.then_some(account_id)).await;
        let unavailable = policy_result.is_err();
        let policy = policy_result.unwrap_or_default();
        let result = self
            .telemetry
            .instrument_tool(
                provider.id(),
                name,
                started,
                self.dispatch_with_policy(name, arguments, &policy, unavailable),
            )
            .await;
        (result, policy)
    }

    fn workflow_reply(&self, provider: Provider, value: &Value) -> CallToolResult {
        let mut reply = CallToolResult::success(vec![ContentBlock::text(
            value["result"].as_str().unwrap_or_default(),
        )]);
        let metadata = serde_json::json!({"fastmcp":{"wrap_result":true},"io.modelcontextprotocol/serverInfo":{"name":provider.id(),"version":self.version}});
        reply.meta = Some(MetaObject(metadata.as_object().unwrap().clone()));
        reply
    }

    fn append_guidance(
        &self,
        reply: &mut CallToolResult,
        policy: &RuntimePolicy,
        provider: Provider,
        name: &str,
    ) {
        let Some(guidance) = policy
            .guidance(provider, name)
            .filter(|_| self.policy.is_some())
        else {
            return;
        };
        reply.content.push(ContentBlock::text(guidance));
        let mut metadata = serde_json::json!({"local_first_guidance":true,"remote_source_mutations_enabled":policy.remote_source_mutations_enabled});
        if provider == Provider::GitLab {
            metadata["local_git_transport_enabled"] =
                serde_json::json!(policy.local_git_transport_enabled);
        }
        let mut meta = serde_json::Map::new();
        meta.insert(format!("koba/{}-workflow", provider.id()), metadata);
        reply.meta = Some(MetaObject(meta));
    }

    fn tool_reply(&self, name: &str, value: Value, policy: &RuntimePolicy) -> CallToolResult {
        let provider = self.application.provider();
        let mut reply = if name == workflow::TOOL {
            self.workflow_reply(provider, &value)
        } else {
            CallToolResult::success(vec![ContentBlock::text(value.to_string())])
        };
        reply.structured_content = Some(value);
        self.append_guidance(&mut reply, policy, provider, name);
        reply
    }

    fn error_reply(&self, name: &str, error: HandError) -> CallToolResult {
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
}

async fn git_help_tools<D: AccountDirectory + 'static, P: SourceControlProvider + 'static>(
    hand: &SourceControlMcp<D, P>,
) -> Vec<Tool> {
    let provider = hand.application.provider();
    let mut tools: Vec<Tool> = catalog(provider)
        .into_iter()
        .filter(|tool| hand.supported_operations().any(|name| name == tool.name))
        .collect();
    if hand.policy.is_some() {
        let policy = hand.current_policy(None).await.unwrap_or_default();
        apply_policy_descriptions(&mut tools, &policy, provider);
    }
    tools.push(workflow::tool());
    tools
}

fn workflow_uri(provider: Provider) -> &'static str {
    match provider {
        Provider::GitHub => "skill://github-repository-workflow/SKILL.md",
        Provider::GitLab => "skill://gitlab-repository-workflow/SKILL.md",
    }
}

async fn resolve_git_guidance<D: AccountDirectory + 'static, P: SourceControlProvider + 'static>(
    hand: &SourceControlMcp<D, P>,
    uri: &'static str,
    args: serde_json::Map<String, Value>,
    context: &RequestContext<RoleServer>,
    tools: &[Tool],
) -> Result<Value, ErrorData> {
    let response = unified_help::resolve_with_user(
        unified_help::Guide {
            uri,
            markdown: "Source control guidance is provided in the guide field below.",
        },
        args.clone(),
        context,
        hand.user_guidance
            .as_ref()
            .map(|(repo, authority)| (repo, authority)),
        &tools,
    )
    .await?;
    Ok(response)
}

async fn git_help<D: AccountDirectory + 'static, P: SourceControlProvider + 'static>(
    hand: &SourceControlMcp<D, P>,
    args: serde_json::Map<String, Value>,
    context: &RequestContext<RoleServer>,
) -> Result<Value, ErrorData> {
    let provider = hand.application.provider();
    let tools = git_help_tools(hand).await;
    let uri = workflow_uri(provider);
    let mut response = resolve_git_guidance(hand, uri, args.clone(), context, &tools).await?;
    if args.is_empty() {
        response["guide"] =
            serde_json::json!(workflow::guidance(hand.application.workflow_skill()));
    }
    Ok(response)
}

async fn git_dispatch<D: AccountDirectory + 'static, P: SourceControlProvider + 'static>(
    hand: &SourceControlMcp<D, P>,
    request: CallToolRequestParams,
) -> Result<CallToolResponse, ErrorData> {
    let started = Instant::now();
    let name = hand
        .supported_operations()
        .find(|name| *name == request.name)
        .unwrap_or("unknown_tool");
    let arguments = Value::Object(request.arguments.unwrap_or_default());
    let (result, policy) = hand.execute_traced(name, arguments, started).await;
    let reply = match result {
        Ok(value) => hand.tool_reply(name, value, &policy),
        Err(error) => hand.error_reply(name, error),
    };
    Ok(CallToolResponse::Complete(reply))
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
            .filter(|tool| self.supported_operations().any(|name| name == tool.name))
            .collect();
        if self.policy.is_some() {
            apply_policy_descriptions(&mut tools, &policy, provider);
        }
        tools.push(workflow::tool());
        tools.push(unified_help::tool());
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if request.name.as_ref() == unified_help::TOOL {
            let response = git_help(self, request.arguments.unwrap_or_default(), &context).await?;
            return Ok(CallToolResponse::Complete(CallToolResult::structured(
                response,
            )));
        }

        let tool = request.name.to_string();
        let arguments = request.arguments.clone().unwrap_or_default();
        let mut response = git_dispatch(self, request).await?;
        briareus_guidance::apply_owner_hints!(self, &context, &tool, &arguments, &mut response);
        Ok(response)
    }
}

fn tool_account(arguments: &Value) -> &str {
    arguments
        .get("account_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

fn apply_policy_descriptions(tools: &mut [Tool], policy: &RuntimePolicy, provider: Provider) {
    for tool in tools {
        if let Some(prefix) = policy.description_prefix(provider, &tool.name) {
            let description = tool.description.as_deref().unwrap_or_default();
            tool.description = Some(format!("{prefix} {description}").into());
        }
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
