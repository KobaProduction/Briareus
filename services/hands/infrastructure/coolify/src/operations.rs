//! Explicit, strictly typed MCP operation boundary.
use crate::api::{
    CoolifyApi, DeployRequest, LogWindow, ResourceKind, RestartRequest, RuntimeResource,
    SharedVariableQuery,
};
use crate::variables::ReadConfirmation;
use briareus_hand_core::ResolvedAccount;
use briareus_hand_core::{AccountDirectory, HandError};
use serde::Deserialize;
use serde_json::{Value, json};

fn status() -> String {
    "status".into()
}
fn lines() -> i64 {
    200
}
fn max_chars() -> i64 {
    20_000
}
fn yes() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadProjectWorkflowArgs {}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionArgs {
    account_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerResourcesArgs {
    account_id: String,
    server_uuid: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetServiceArgs {
    account_id: String,
    service_uuid: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetApplicationArgs {
    account_id: String,
    uuid: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationStoragesArgs {
    account_id: String,
    application_uuid: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedVariablesArgs {
    account_id: String,
    scope: String,
    #[serde(default)]
    project_uuid: String,
    #[serde(default)]
    environment_uuid: String,
    #[serde(default)]
    server_uuid: String,
    #[serde(default = "status")]
    mode: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareApplicationVariableReadArgs {
    account_id: String,
    application_uuid: String,
    key: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmApplicationVariableReadArgs {
    account_id: String,
    application_uuid: String,
    key: String,
    confirmation_token: String,
    permission_confirmed: bool,
    purpose: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetApplicationLogsArgs {
    account_id: String,
    application_uuid: String,
    #[serde(default = "lines")]
    lines: i64,
    #[serde(default)]
    service_name: String,
    #[serde(default = "yes")]
    show_timestamps: bool,
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default = "max_chars")]
    max_chars: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetServiceLogsArgs {
    account_id: String,
    service_uuid: String,
    sub_service_name: String,
    #[serde(default = "lines")]
    lines: i64,
    #[serde(default = "yes")]
    show_timestamps: bool,
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default = "max_chars")]
    max_chars: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestartApplicationArgs {
    account_id: String,
    application_uuid: String,
    #[serde(default)]
    confirm: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestartServiceArgs {
    account_id: String,
    service_uuid: String,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    pull_latest: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployApplicationArgs {
    account_id: String,
    application_uuid: String,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    force_rebuild: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployServiceArgs {
    account_id: String,
    service_uuid: String,
    #[serde(default)]
    confirm: bool,
    #[serde(default)]
    force_rebuild: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetDeploymentLogsArgs {
    account_id: String,
    uuid: String,
    #[serde(default)]
    offset: Option<i64>,
    #[serde(default = "max_chars")]
    max_chars: i64,
}
#[derive(Deserialize)]
#[serde(tag = "tool", content = "arguments")]
pub enum Operation {
    #[serde(rename = "read_project_workflow")]
    ReadProjectWorkflow(ReadProjectWorkflowArgs),
    #[serde(rename = "coolify_sources")]
    Sources(ReadProjectWorkflowArgs),
    #[serde(rename = "coolify_connection")]
    Connection(ConnectionArgs),
    #[serde(rename = "coolify_current_team")]
    CurrentTeam(ConnectionArgs),
    #[serde(rename = "coolify_list_servers")]
    ListServers(ConnectionArgs),
    #[serde(rename = "coolify_server_resources")]
    ServerResources(ServerResourcesArgs),
    #[serde(rename = "coolify_list_applications")]
    ListApplications(ConnectionArgs),
    #[serde(rename = "coolify_list_services")]
    ListServices(ConnectionArgs),
    #[serde(rename = "coolify_get_service")]
    GetService(GetServiceArgs),
    #[serde(rename = "coolify_get_application")]
    GetApplication(GetApplicationArgs),
    #[serde(rename = "coolify_application_storages")]
    ApplicationStorages(ApplicationStoragesArgs),
    #[serde(rename = "coolify_application_variables")]
    ApplicationVariables(ApplicationStoragesArgs),
    #[serde(rename = "coolify_shared_variables")]
    SharedVariables(SharedVariablesArgs),
    #[serde(rename = "coolify_prepare_application_variable_read")]
    PrepareApplicationVariableRead(PrepareApplicationVariableReadArgs),
    #[serde(rename = "coolify_confirm_application_variable_read")]
    ConfirmApplicationVariableRead(ConfirmApplicationVariableReadArgs),
    #[serde(rename = "coolify_get_application_logs")]
    GetApplicationLogs(GetApplicationLogsArgs),
    #[serde(rename = "coolify_get_service_logs")]
    GetServiceLogs(GetServiceLogsArgs),
    #[serde(rename = "coolify_restart_application")]
    RestartApplication(RestartApplicationArgs),
    #[serde(rename = "coolify_restart_service")]
    RestartService(RestartServiceArgs),
    #[serde(rename = "coolify_deploy_application")]
    DeployApplication(DeployApplicationArgs),
    #[serde(rename = "coolify_deploy_service")]
    DeployService(DeployServiceArgs),
    #[serde(rename = "coolify_list_deployments")]
    ListDeployments(ConnectionArgs),
    #[serde(rename = "coolify_list_application_deployments")]
    ListApplicationDeployments(ApplicationStoragesArgs),
    #[serde(rename = "coolify_get_deployment")]
    GetDeployment(GetApplicationArgs),
    #[serde(rename = "coolify_get_deployment_logs")]
    GetDeploymentLogs(GetDeploymentLogsArgs),
}
fn log_window(lines: i64, show_timestamps: bool, offset: Option<i64>, max_chars: i64) -> LogWindow {
    LogWindow {
        lines,
        show_timestamps,
        offset,
        max_chars,
    }
}

impl SharedVariablesArgs {
    fn selection(&self) -> SharedVariableQuery<'_> {
        SharedVariableQuery {
            scope: &self.scope,
            project_id: &self.project_uuid,
            environment_id: &self.environment_uuid,
            server_id: &self.server_uuid,
            mode: &self.mode,
        }
    }
}

impl ConfirmApplicationVariableReadArgs {
    fn confirmation<'a>(&'a self, account: &'a ResolvedAccount) -> ReadConfirmation<'a> {
        ReadConfirmation {
            account,
            application: &self.application_uuid,
            key: &self.key,
            token: &self.confirmation_token,
            confirmed: self.permission_confirmed,
            purpose: &self.purpose,
        }
    }
}

impl GetApplicationLogsArgs {
    fn resource(&self) -> RuntimeResource<'_> {
        RuntimeResource::Application(&self.application_uuid, &self.service_name)
    }
    fn window(&self) -> LogWindow {
        log_window(
            self.lines,
            self.show_timestamps,
            self.offset,
            self.max_chars,
        )
    }
}

impl GetServiceLogsArgs {
    fn resource(&self) -> RuntimeResource<'_> {
        RuntimeResource::Service(&self.service_uuid, &self.sub_service_name)
    }
    fn window(&self) -> LogWindow {
        log_window(
            self.lines,
            self.show_timestamps,
            self.offset,
            self.max_chars,
        )
    }
}

impl RestartApplicationArgs {
    fn request(&self) -> RestartRequest<'_> {
        RestartRequest {
            resource: ResourceKind::Application,
            uuid: &self.application_uuid,
            confirmed: self.confirm,
            pull_latest: false,
        }
    }
}

impl RestartServiceArgs {
    fn request(&self) -> RestartRequest<'_> {
        RestartRequest {
            resource: ResourceKind::Service,
            uuid: &self.service_uuid,
            confirmed: self.confirm,
            pull_latest: self.pull_latest,
        }
    }
}

impl DeployApplicationArgs {
    fn request(&self) -> DeployRequest<'_> {
        DeployRequest {
            resource: ResourceKind::Application,
            uuid: &self.application_uuid,
            confirmed: self.confirm,
            force_rebuild: self.force_rebuild,
        }
    }
}

impl DeployServiceArgs {
    fn request(&self) -> DeployRequest<'_> {
        DeployRequest {
            resource: ResourceKind::Service,
            uuid: &self.service_uuid,
            confirmed: self.confirm,
            force_rebuild: self.force_rebuild,
        }
    }
}

impl Operation {
    pub fn parse(name: &str, arguments: Value) -> Result<Self, HandError> {
        serde_json::from_value(json!({"tool":name,"arguments":arguments}))
            .map_err(|_| HandError::Invalid("invalid tool name or arguments".into()))
    }
    fn read_account_id(&self) -> Option<&str> {
        match self {
            Self::Connection(p)
            | Self::CurrentTeam(p)
            | Self::ListServers(p)
            | Self::ListApplications(p)
            | Self::ListServices(p)
            | Self::ListDeployments(p) => Some(&p.account_id),
            Self::GetApplication(p) | Self::GetDeployment(p) => Some(&p.account_id),
            Self::ApplicationStorages(p)
            | Self::ApplicationVariables(p)
            | Self::ListApplicationDeployments(p) => Some(&p.account_id),
            Self::ServerResources(p) => Some(&p.account_id),
            Self::GetService(p) => Some(&p.account_id),
            _ => None,
        }
    }

    fn privileged_account_id(&self) -> Option<&str> {
        match self {
            Self::SharedVariables(p) => Some(&p.account_id),
            Self::PrepareApplicationVariableRead(p) => Some(&p.account_id),
            Self::ConfirmApplicationVariableRead(p) => Some(&p.account_id),
            Self::GetApplicationLogs(p) => Some(&p.account_id),
            Self::GetServiceLogs(p) => Some(&p.account_id),
            Self::RestartApplication(p) => Some(&p.account_id),
            Self::RestartService(p) => Some(&p.account_id),
            Self::DeployApplication(p) => Some(&p.account_id),
            Self::DeployService(p) => Some(&p.account_id),
            Self::GetDeploymentLogs(p) => Some(&p.account_id),
            _ => None,
        }
    }

    fn account_id(&self) -> Result<&str, HandError> {
        self.read_account_id()
            .or_else(|| self.privileged_account_id())
            .ok_or_else(|| HandError::Invalid("invalid tool name or arguments".into()))
    }
    pub fn wrapped(&self) -> bool {
        matches!(
            self,
            Self::ReadProjectWorkflow(_)
                | Self::ListServers(_)
                | Self::ServerResources(_)
                | Self::ListApplications(_)
                | Self::ListServices(_)
                | Self::ListDeployments(_)
                | Self::ListApplicationDeployments(_)
        )
    }
    pub fn permission(&self) -> &'static str {
        match self {
            Self::RestartApplication(_)
            | Self::RestartService(_)
            | Self::DeployApplication(_)
            | Self::DeployService(_) => "deploy",
            Self::SharedVariables(_)
            | Self::PrepareApplicationVariableRead(_)
            | Self::ConfirmApplicationVariableRead(_)
            | Self::GetApplicationLogs(_)
            | Self::GetServiceLogs(_)
            | Self::GetDeploymentLogs(_) => "read:sensitive",
            _ => "read",
        }
    }
    async fn inventory<D: AccountDirectory>(
        &self,
        api: &CoolifyApi<D>,
        account: &ResolvedAccount,
    ) -> Option<Result<Value, HandError>> {
        match self {
            Self::Connection(_) => Some(Ok(api.connection(account))),
            Self::CurrentTeam(_) => Some(api.current_team(account).await),
            Self::ListServers(_) => Some(api.servers(account).await),
            Self::ServerResources(p) => Some(api.server_resources(account, &p.server_uuid).await),
            Self::ListApplications(_) => Some(api.applications(account).await),
            Self::ListServices(_) => Some(api.services(account).await),
            Self::GetService(p) => Some(api.service(account, &p.service_uuid).await),
            Self::GetApplication(p) => Some(api.application(account, &p.uuid).await),
            Self::ApplicationStorages(p) => {
                Some(api.application_storages(account, &p.application_uuid).await)
            }
            _ => None,
        }
    }

    async fn variable_operations<D: AccountDirectory>(
        &self,
        api: &CoolifyApi<D>,
        account: &ResolvedAccount,
    ) -> Option<Result<Value, HandError>> {
        match self {
            Self::ApplicationVariables(p) => Some(
                api.application_variables(account, &p.application_uuid)
                    .await,
            ),
            Self::SharedVariables(p) => Some(api.shared_variables(account, p.selection()).await),
            Self::PrepareApplicationVariableRead(p) => {
                Some(api.prepare_read(account, &p.application_uuid, &p.key).await)
            }
            Self::ConfirmApplicationVariableRead(p) => {
                Some(api.confirm_read(&p.confirmation(account)).await)
            }
            _ => None,
        }
    }

    async fn log_operations<D: AccountDirectory>(
        &self,
        api: &CoolifyApi<D>,
        account: &ResolvedAccount,
    ) -> Option<Result<Value, HandError>> {
        match self {
            Self::GetApplicationLogs(p) => {
                Some(api.runtime_logs(account, p.resource(), p.window()).await)
            }
            Self::GetServiceLogs(p) => {
                Some(api.runtime_logs(account, p.resource(), p.window()).await)
            }
            _ => None,
        }
    }

    async fn mutation_operations<D: AccountDirectory>(
        &self,
        api: &CoolifyApi<D>,
        account: &ResolvedAccount,
    ) -> Option<Result<Value, HandError>> {
        match self {
            Self::RestartApplication(p) => Some(api.restart(account, p.request()).await),
            Self::RestartService(p) => Some(api.restart(account, p.request()).await),
            Self::DeployApplication(p) => Some(api.deploy(account, p.request()).await),
            Self::DeployService(p) => Some(api.deploy(account, p.request()).await),
            _ => None,
        }
    }

    async fn deployment_operations<D: AccountDirectory>(
        &self,
        api: &CoolifyApi<D>,
        account: &ResolvedAccount,
    ) -> Option<Result<Value, HandError>> {
        match self {
            Self::ListDeployments(_) => Some(api.deployments(account).await),
            Self::ListApplicationDeployments(p) => Some(
                api.application_deployments(account, &p.application_uuid)
                    .await,
            ),
            Self::GetDeployment(p) => Some(api.deployment(account, &p.uuid).await),
            Self::GetDeploymentLogs(p) => Some(
                api.deployment_logs(account, &p.uuid, p.offset, p.max_chars)
                    .await,
            ),
            _ => None,
        }
    }

    async fn read_operations<D: AccountDirectory>(
        &self,
        api: &CoolifyApi<D>,
        account: &ResolvedAccount,
    ) -> Option<Result<Value, HandError>> {
        if let Some(result) = self.inventory(api, account).await {
            return Some(result);
        }
        if let Some(result) = self.variable_operations(api, account).await {
            return Some(result);
        }
        if let Some(result) = self.log_operations(api, account).await {
            return Some(result);
        }
        self.deployment_operations(api, account).await
    }

    pub async fn execute<D: AccountDirectory>(
        &self,
        api: &CoolifyApi<D>,
    ) -> Result<Value, HandError> {
        match self {
            Self::ReadProjectWorkflow(_) => return Ok(json!(crate::mcp::SKILL)),
            Self::Sources(_) => return api.sources().await,
            _ => {}
        }
        let account = api.resolve(self.account_id()?).await?;
        if let Some(result) = self.read_operations(api, &account).await {
            return result;
        }
        if let Some(result) = self.mutation_operations(api, &account).await {
            return result;
        }
        Err(HandError::Invalid("invalid tool name or arguments".into()))
    }
}
