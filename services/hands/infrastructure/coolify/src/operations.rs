//! Explicit, strictly typed MCP operation boundary.
use crate::api::{CoolifyApi, LogWindow, ResourceKind, RuntimeResource};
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
impl Operation {
    pub fn parse(name: &str, arguments: Value) -> Result<Self, HandError> {
        serde_json::from_value(json!({"tool":name,"arguments":arguments}))
            .map_err(|_| HandError::Invalid("invalid tool name or arguments".into()))
    }
    pub fn account_id(&self) -> &str {
        match self {
            Self::ReadProjectWorkflow(_) => "",
            Self::Sources(_) => "",
            Self::Connection(p) => &p.account_id,
            Self::CurrentTeam(p) => &p.account_id,
            Self::ListServers(p) => &p.account_id,
            Self::ServerResources(p) => &p.account_id,
            Self::ListApplications(p) => &p.account_id,
            Self::ListServices(p) => &p.account_id,
            Self::GetService(p) => &p.account_id,
            Self::GetApplication(p) => &p.account_id,
            Self::ApplicationStorages(p) => &p.account_id,
            Self::ApplicationVariables(p) => &p.account_id,
            Self::SharedVariables(p) => &p.account_id,
            Self::PrepareApplicationVariableRead(p) => &p.account_id,
            Self::ConfirmApplicationVariableRead(p) => &p.account_id,
            Self::GetApplicationLogs(p) => &p.account_id,
            Self::GetServiceLogs(p) => &p.account_id,
            Self::RestartApplication(p) => &p.account_id,
            Self::RestartService(p) => &p.account_id,
            Self::DeployApplication(p) => &p.account_id,
            Self::DeployService(p) => &p.account_id,
            Self::ListDeployments(p) => &p.account_id,
            Self::ListApplicationDeployments(p) => &p.account_id,
            Self::GetDeployment(p) => &p.account_id,
            Self::GetDeploymentLogs(p) => &p.account_id,
        }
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
    pub async fn execute<D: AccountDirectory>(
        &self,
        api: &CoolifyApi<D>,
    ) -> Result<Value, HandError> {
        match self {
            Self::ReadProjectWorkflow(_) => return Ok(json!(crate::mcp::SKILL)),
            Self::Sources(_) => return api.sources().await,
            _ => {}
        }
        let account = api.resolve(self.account_id()).await?;
        match self {
            Self::ReadProjectWorkflow(_) => Ok(json!(crate::mcp::SKILL)),
            Self::Sources(_) => api.sources().await,
            Self::Connection(_) => Ok(api.connection(&account)),
            Self::CurrentTeam(_) => api.current_team(&account).await,
            Self::ListServers(_) => api.servers(&account).await,
            Self::ServerResources(p) => api.server_resources(&account, &p.server_uuid).await,
            Self::ListApplications(_) => api.applications(&account).await,
            Self::ListServices(_) => api.services(&account).await,
            Self::GetService(p) => api.service(&account, &p.service_uuid).await,
            Self::GetApplication(p) => api.application(&account, &p.uuid).await,
            Self::ApplicationStorages(p) => {
                api.application_storages(&account, &p.application_uuid)
                    .await
            }
            Self::ApplicationVariables(p) => {
                api.application_variables(&account, &p.application_uuid)
                    .await
            }
            Self::SharedVariables(p) => {
                api.shared_variables(
                    &account,
                    &p.scope,
                    &p.project_uuid,
                    &p.environment_uuid,
                    &p.server_uuid,
                    &p.mode,
                )
                .await
            }
            Self::PrepareApplicationVariableRead(p) => {
                api.prepare_read(&account, &p.application_uuid, &p.key)
                    .await
            }
            Self::ConfirmApplicationVariableRead(p) => {
                api.confirm_read(
                    &account,
                    &p.application_uuid,
                    &p.key,
                    &p.confirmation_token,
                    p.permission_confirmed,
                    &p.purpose,
                )
                .await
            }
            Self::GetApplicationLogs(p) => {
                api.runtime_logs(
                    &account,
                    RuntimeResource::Application(&p.application_uuid, &p.service_name),
                    LogWindow {
                        lines: p.lines,
                        show_timestamps: p.show_timestamps,
                        offset: p.offset,
                        max_chars: p.max_chars,
                    },
                )
                .await
            }
            Self::GetServiceLogs(p) => {
                api.runtime_logs(
                    &account,
                    RuntimeResource::Service(&p.service_uuid, &p.sub_service_name),
                    LogWindow {
                        lines: p.lines,
                        show_timestamps: p.show_timestamps,
                        offset: p.offset,
                        max_chars: p.max_chars,
                    },
                )
                .await
            }
            Self::RestartApplication(p) => {
                api.restart(
                    &account,
                    ResourceKind::Application,
                    &p.application_uuid,
                    p.confirm,
                    false,
                )
                .await
            }
            Self::RestartService(p) => {
                api.restart(
                    &account,
                    ResourceKind::Service,
                    &p.service_uuid,
                    p.confirm,
                    p.pull_latest,
                )
                .await
            }
            Self::DeployApplication(p) => {
                api.deploy(
                    &account,
                    ResourceKind::Application,
                    &p.application_uuid,
                    p.confirm,
                    p.force_rebuild,
                )
                .await
            }
            Self::DeployService(p) => {
                api.deploy(
                    &account,
                    ResourceKind::Service,
                    &p.service_uuid,
                    p.confirm,
                    p.force_rebuild,
                )
                .await
            }
            Self::ListDeployments(_) => api.deployments(&account).await,
            Self::ListApplicationDeployments(p) => {
                api.application_deployments(&account, &p.application_uuid)
                    .await
            }
            Self::GetDeployment(p) => api.deployment(&account, &p.uuid).await,
            Self::GetDeploymentLogs(p) => {
                api.deployment_logs(&account, &p.uuid, p.offset, p.max_chars)
                    .await
            }
        }
    }
}
