//! Coolify's domain API. All routes, permissions and projections are owned here;
//! the private MCP layer never forwards arbitrary paths or provider payloads.
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp, ProviderHttpCache, ResolvedAccount,
    http::{ApiSegment, ProviderRequestHeaders},
    note_response_shape_mismatch,
};
use reqwest::{
    Method,
    header::{HeaderMap, HeaderValue, USER_AGENT},
};
use serde_json::{Value, json};

use crate::{
    logs,
    variables::{self, Confirmations, ReadConfirmation},
};

const APPLICATION: &str = "uuid name description status container_present server_status git_repository git_branch git_commit_sha build_pack dockerfile_location docker_compose_location base_directory environment_id destination_id source_id compose_parsing_version is_raw_compose_deployment_enabled include_source_commit_in_build inject_build_args_to_dockerfile disable_build_cache is_git_shallow_clone_enabled is_git_submodules_enabled is_git_lfs_enabled watch_paths ports_exposes fqdn restart_count restart_limit_reached last_online_at last_restart_at last_restart_type created_at updated_at";
const DEPLOYMENT: &str = "id deployment_uuid application_id application_name server_id server_name status commit commit_message force_rebuild restart_only rollback pull_request_id is_api is_webhook created_at updated_at finished_at";
const TEAM: &str = "id name description personal_team created_at updated_at";
const SERVER: &str =
    "uuid name description proxy_type server_role unreachable_count created_at updated_at";
const RESOURCE: &str = "uuid name type status created_at updated_at";
const SERVICE: &str =
    "uuid name description status environment_id destination_id service_type created_at updated_at";
const COMPONENT: &str = "uuid name status type";
const STORAGE: &str = "uuid name mount_path is_directory created_at updated_at";

pub fn project(raw: &Value, fields: &str) -> Value {
    Value::Object(
        fields
            .split_whitespace()
            .filter_map(|k| raw.get(k).map(|v| (k.to_owned(), v.clone())))
            .collect(),
    )
}
fn object(raw: &Value) -> Result<(), HandError> {
    if raw.is_object() {
        Ok(())
    } else {
        Err(HandError::InvalidResponse)
    }
}
fn rows(raw: &Value) -> Result<&[Value], HandError> {
    let list = raw.as_array().ok_or(HandError::InvalidResponse)?;
    if !list.iter().all(Value::is_object) {
        return Err(HandError::InvalidResponse);
    }
    Ok(list)
}
fn projected_rows(raw: &Value, fields: &str) -> Result<Value, HandError> {
    Ok(Value::Array(
        rows(raw)?.iter().map(|r| project(r, fields)).collect(),
    ))
}

/// Only a closed set of JSON types is observable; no values, keys or bodies.
fn list_shape(raw: &Value) -> &'static str {
    match raw {
        Value::Array(items) if items.iter().all(Value::is_object) => "array<object>",
        Value::Array(_) => "array<nonobject>",
        Value::Object(_) => "object",
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "boolean",
        Value::Null => "null",
    }
}

fn deployment_rows(raw: &Value, stage: &'static str) -> Result<Value, HandError> {
    let result = projected_rows(raw, DEPLOYMENT);
    if matches!(&result, Err(HandError::InvalidResponse)) {
        // This enriches the existing MCP ERROR event and span; no second
        // alert event, provider response text or response keys are recorded.
        note_response_shape_mismatch("coolify", stage, "array<object>", list_shape(raw));
    }
    result
}
fn merge(mut base: Value, extra: Value) -> Value {
    if let Some(fields) = extra.as_object() {
        for (k, v) in fields {
            base[k] = v.clone();
        }
    }
    base
}
fn invalid(message: impl Into<String>) -> HandError {
    HandError::Invalid(message.into())
}

pub fn identifier<'a>(value: &'a str, label: &str) -> Result<&'a str, HandError> {
    if value.is_empty() || value.len() > 128 {
        return Err(invalid(format!(
            "{label} must be a nonempty identifier up to 128 characters"
        )));
    }
    if matches!(value, "." | "..")
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    {
        return Err(invalid(format!("{label} contains invalid characters")));
    }
    Ok(value)
}
fn confirmation(confirm: bool) -> Result<(), HandError> {
    if confirm {
        Ok(())
    } else {
        Err(invalid(
            "This operation requires confirm=True and authorized resource scope",
        ))
    }
}

pub struct CoolifyApi<D> {
    directory: D,
    clients: ProviderHttpCache,
    confirmations: Confirmations,
}
pub struct SharedVariableQuery<'a> {
    pub scope: &'a str,
    pub project_id: &'a str,
    pub environment_id: &'a str,
    pub server_id: &'a str,
    pub mode: &'a str,
}

pub struct RestartRequest<'a> {
    pub resource: ResourceKind,
    pub uuid: &'a str,
    pub confirmed: bool,
    pub pull_latest: bool,
}

pub struct DeployRequest<'a> {
    pub resource: ResourceKind,
    pub uuid: &'a str,
    pub confirmed: bool,
    pub force_rebuild: bool,
}

fn coolify_http(account: &ResolvedAccount) -> Result<JsonHttp, HandError> {
    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static("briareus-coolify"));
    JsonHttp::with_headers(
        &account.base_url,
        ProviderRequestHeaders::new("Authorization", &format!("Bearer {}", account.credential))
            .with_defaults(headers),
        account.verify_tls,
        account.ca_cert_pem.as_deref(),
    )
    .map(|client| client.with_provider_scope("coolify"))
}

fn projected_storage_rows(raw: &Value, key: &str, kind: &str) -> Result<Value, HandError> {
    Ok(Value::Array(
        rows(&raw[key])?
            .iter()
            .map(|row| merge(project(row, STORAGE), json!({"type":kind})))
            .collect(),
    ))
}

fn storage_inventory(raw: &Value, application: &str) -> Result<Value, HandError> {
    object(raw)?;
    let persistent = projected_storage_rows(raw, "persistent_storages", "persistent")?;
    let files = projected_storage_rows(raw, "file_storages", "file")?;
    let count = rows(&persistent)?.len() + rows(&files)?.len();
    Ok(json!({
        "application_uuid":application, "count":count, "contents_exposed":false,
        "host_paths_exposed":false, "persistent_storages":persistent, "file_storages":files,
    }))
}

fn shared_variable_items(raw: &Value) -> Result<&[Value], HandError> {
    let entries = if raw.is_object() {
        raw.get("data")
            .or_else(|| raw.get("variables"))
            .ok_or(HandError::InvalidResponse)?
    } else {
        raw
    };
    rows(entries)
}

fn shared_variable_view(mode: &str) -> Result<variables::SummaryView, HandError> {
    match mode {
        "status" => Ok(variables::SummaryView::SharedStatus),
        "masked" => Ok(variables::SummaryView::SharedMasked),
        _ => Err(invalid("mode must be status or masked")),
    }
}

fn application_log_route<'a>(
    id: &'a str,
    service: &'a str,
    lines: i64,
    query: &mut Vec<(&'static str, &'a str)>,
) -> Result<(&'static str, &'a str, Value), HandError> {
    let id = identifier(id, "application_uuid")?;
    if !service.is_empty() {
        query.push(("service_name", identifier(service, "service_name")?));
    }
    Ok((
        "applications",
        id,
        json!({"application_uuid":id,"service_name":if service.is_empty(){None}else{Some(service)},"lines_requested":lines}),
    ))
}

fn service_log_route<'a>(
    id: &'a str,
    component: &'a str,
    lines: i64,
    query: &mut Vec<(&'static str, &'a str)>,
) -> Result<(&'static str, &'a str, Value), HandError> {
    let id = identifier(id, "service_uuid")?;
    query.insert(
        0,
        (
            "sub_service_name",
            identifier(component, "sub_service_name")?,
        ),
    );
    Ok((
        "services",
        id,
        json!({"service_uuid":id,"sub_service_name":component,"lines_requested":lines}),
    ))
}

fn log_route<'a>(
    resource: RuntimeResource<'a>,
    lines: i64,
    query: &mut Vec<(&'static str, &'a str)>,
) -> Result<(&'static str, &'a str, Value), HandError> {
    match resource {
        RuntimeResource::Application(id, service) => {
            application_log_route(id, service, lines, query)
        }
        RuntimeResource::Service(id, component) => service_log_route(id, component, lines, query),
    }
}

fn restart_query(resource: ResourceKind, pull_latest: bool) -> Vec<(&'static str, &'static str)> {
    if resource == ResourceKind::Service {
        vec![("latest", bool_str(pull_latest))]
    } else {
        vec![]
    }
}

fn deploy_projection(
    raw: &Value,
    request: &DeployRequest<'_>,
    id: &str,
) -> Result<Value, HandError> {
    let deployments = projected_rows(&raw["deployments"], "resource_uuid deployment_uuid message")?;
    let operation = if request.resource == ResourceKind::Service {
        "deploy_service"
    } else {
        "deploy"
    };
    let mut result = json!({"deployments":deployments,
        "operation":operation,"state":"submitted","force_rebuild":request.force_rebuild});
    result[request.resource.field()] = json!(id);
    Ok(result)
}

fn restart_projection(raw: &Value, resource: ResourceKind, id: &str, pull_latest: bool) -> Value {
    let is_service = resource == ResourceKind::Service;
    let mut projected = project(
        raw,
        if is_service {
            "message"
        } else {
            "message deployment_uuid"
        },
    );
    projected[resource.field()] = json!(id);
    projected["operation"] = json!(if is_service {
        "restart_service"
    } else {
        "restart"
    });
    projected["state"] = json!("submitted");
    if is_service {
        projected["pull_latest"] = json!(pull_latest);
    }
    projected
}

impl<D: AccountDirectory> CoolifyApi<D> {
    pub fn new(directory: D, capacity: usize, confirmations: Confirmations) -> Self {
        Self {
            directory,
            clients: ProviderHttpCache::new(capacity),
            confirmations,
        }
    }
    pub async fn sources(&self) -> Result<Value, HandError> {
        self.directory.sources().await
    }
    pub async fn resolve(&self, account: &str) -> Result<ResolvedAccount, HandError> {
        // Do not label an account-authority failure as a provider permission failure.
        self.directory.resolve(account).await.map_err(|e| match e {
            HandError::Unauthorized | HandError::Forbidden => HandError::AccountUnavailable,
            other => other,
        })
    }
    pub fn connection(&self, a: &ResolvedAccount) -> Value {
        merge(
            a.public(),
            json!({
                "credential_configured":true,
                "permission_contract":"read for metadata; read:sensitive for logs/variable values; deploy for restart/deploy",
                "required_permissions":{
                    "resource_metadata":"read",
                    "application_variable_metadata":"read",
                    "runtime_and_deployment_logs":"read:sensitive",
                    "shared_variable_status_and_mask":"read:sensitive",
                    "confirmed_application_variable_value":"read:sensitive",
                    "restart_and_deploy":"deploy"},
                "effective_token_permissions_verified":false,
                "permission_diagnostics":"Required permissions are documented, not inferred from the configured token. An API 403 identifies the operation's required permission and explains possible scope/owner restrictions."
            }),
        )
    }
    async fn request(
        &self,
        a: &ResolvedAccount,
        method: Method,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Value, HandError> {
        let client = self
            .clients
            .get_or_create_with(a, "coolify-rest", || coolify_http(a))?;
        let mut segments = vec![ApiSegment::Literal("api"), ApiSegment::Literal("v1")];
        segments.extend(path.iter().map(|part| ApiSegment::Opaque(part)));
        Ok(client
            .json_response(method, &segments, query, None)
            .await?
            .body)
    }
    async fn get(
        &self,
        a: &ResolvedAccount,
        path: &[&str],
        query: &[(&str, &str)],
    ) -> Result<Value, HandError> {
        self.request(a, Method::GET, path, query).await
    }
    async fn metadata(
        &self,
        a: &ResolvedAccount,
        path: &[&str],
        fields: &str,
    ) -> Result<Value, HandError> {
        let raw = self.get(a, path, &[]).await?;
        object(&raw)?;
        Ok(project(&raw, fields))
    }
    async fn listing(
        &self,
        a: &ResolvedAccount,
        path: &[&str],
        fields: &str,
    ) -> Result<Value, HandError> {
        projected_rows(&self.get(a, path, &[]).await?, fields)
    }

    pub async fn current_team(&self, a: &ResolvedAccount) -> Result<Value, HandError> {
        self.metadata(a, &["teams", "current"], TEAM).await
    }
    pub async fn servers(&self, a: &ResolvedAccount) -> Result<Value, HandError> {
        self.listing(a, &["servers"], SERVER).await
    }
    pub async fn server_resources(
        &self,
        a: &ResolvedAccount,
        id: &str,
    ) -> Result<Value, HandError> {
        self.listing(a, &["servers", id, "resources"], RESOURCE)
            .await
    }
    pub async fn applications(&self, a: &ResolvedAccount) -> Result<Value, HandError> {
        self.listing(a, &["applications"], APPLICATION).await
    }
    pub async fn application(&self, a: &ResolvedAccount, id: &str) -> Result<Value, HandError> {
        self.metadata(a, &["applications", id], APPLICATION).await
    }
    pub async fn services(&self, a: &ResolvedAccount) -> Result<Value, HandError> {
        self.listing(a, &["services"], SERVICE).await
    }
    pub async fn service(&self, a: &ResolvedAccount, id: &str) -> Result<Value, HandError> {
        let id = identifier(id, "service_uuid")?;
        let raw = self.get(a, &["services", id], &[]).await?;
        object(&raw)?;
        let mut result = project(&raw, SERVICE);
        for key in ["applications", "databases"] {
            if let Some(v) = raw.get(key).filter(|v| !v.is_null()) {
                result[key] = projected_rows(v, COMPONENT)?;
            }
        }
        Ok(result)
    }
    pub async fn application_storages(
        &self,
        a: &ResolvedAccount,
        id: &str,
    ) -> Result<Value, HandError> {
        let raw = self.get(a, &["applications", id, "storages"], &[]).await?;
        storage_inventory(&raw, id)
    }
    async fn env_rows(&self, a: &ResolvedAccount, id: &str) -> Result<Value, HandError> {
        let id = identifier(id, "application_uuid")?;
        let raw = self.get(a, &["applications", id, "envs"], &[]).await?;
        rows(&raw)?;
        Ok(raw)
    }
    pub async fn application_variables(
        &self,
        a: &ResolvedAccount,
        id: &str,
    ) -> Result<Value, HandError> {
        let raw = self.env_rows(a, id).await?;
        let mut list = rows(&raw)?
            .iter()
            .map(|row| variables::summary(row, variables::SummaryView::Application))
            .collect::<Vec<_>>();
        sort_variables(&mut list);
        Ok(
            json!({"application_uuid":id,"count":list.len(),"variables":list,"values_exposed":false}),
        )
    }
    pub async fn shared_variables(
        &self,
        a: &ResolvedAccount,
        selection: SharedVariableQuery<'_>,
    ) -> Result<Value, HandError> {
        let view = shared_variable_view(selection.mode)?;
        let path = shared_path(
            selection.scope,
            selection.project_id,
            selection.environment_id,
            selection.server_id,
        )?;
        let raw = self.get(a, &path, &[]).await?;
        let mut list = shared_variable_items(&raw)?
            .iter()
            .map(|row| variables::summary(row, view))
            .collect::<Vec<_>>();
        sort_variables(&mut list);
        Ok(
            json!({"scope":selection.scope,"count":list.len(),"variables":list,
            "raw_values_exposed":false,"mode":selection.mode}),
        )
    }
    async fn application_variable(
        &self,
        a: &ResolvedAccount,
        id: &str,
        key: &str,
    ) -> Result<Value, HandError> {
        identifier(key, "variable key")?;
        let raw = self.env_rows(a, id).await?;
        let mut matches = rows(&raw)?
            .iter()
            .filter(|v| v["key"].as_str() == Some(key));
        let first = matches
            .next()
            .ok_or_else(|| invalid("The requested application variable is absent or ambiguous"))?;
        if matches.next().is_some() {
            return Err(invalid(
                "The requested application variable is absent or ambiguous",
            ));
        }
        Ok(first.clone())
    }
    pub async fn prepare_read(
        &self,
        a: &ResolvedAccount,
        id: &str,
        key: &str,
    ) -> Result<Value, HandError> {
        let row = self.application_variable(a, id, key).await?;
        variables::local_value(&row)?;
        let token = self.confirmations.issue(a, id, key)?;
        Ok(
            json!({"application_uuid":id,"key":key,"confirmation_token":token,"expires_in_seconds":self.confirmations.ttl,"status":"separate_confirmation_required","permission_required":"Coolify read:sensitive and independent operator authority","value_exposed":false}),
        )
    }
    pub async fn confirm_read(&self, request: &ReadConfirmation<'_>) -> Result<Value, HandError> {
        self.confirmations.consume(request)?;
        let row = self
            .application_variable(request.account, request.application, request.key)
            .await?;
        let value = variables::local_value(&row)?;
        Ok(
            json!({"application_uuid":request.application,"key":request.key,
            "value":value,"value_length":value.chars().count(),
            "read_confirmed":true,"shared_value_exposed":false}),
        )
    }
    pub async fn runtime_logs(
        &self,
        a: &ResolvedAccount,
        resource: RuntimeResource<'_>,
        window: LogWindow,
    ) -> Result<Value, HandError> {
        logs::validate(window.offset, window.max_chars)?;
        if !(1..=5000).contains(&window.lines) {
            return Err(invalid("lines must be between 1 and 5000"));
        }
        let lines = window.lines.to_string();
        let stamps = bool_str(window.show_timestamps);
        let mut query = vec![("lines", lines.as_str()), ("show_timestamps", stamps)];
        let (kind, id, base) = log_route(resource, window.lines, &mut query)?;
        let raw = self
            .get(a, &[kind, id, "logs"], &query)
            .await
            .map_err(HandError::provider_rejection)?;
        object(&raw)?;
        Ok(merge(
            base,
            logs::page(&raw, &a.credential, window.offset, window.max_chars)?,
        ))
    }
    pub async fn deployments(&self, a: &ResolvedAccount) -> Result<Value, HandError> {
        let response = self.get(a, &["deployments"], &[]).await?;
        deployment_rows(&response, "deployments.list")
    }
    pub async fn deployment(&self, a: &ResolvedAccount, id: &str) -> Result<Value, HandError> {
        self.metadata(a, &["deployments", id], DEPLOYMENT).await
    }
    pub async fn application_deployments(
        &self,
        a: &ResolvedAccount,
        id: &str,
    ) -> Result<Value, HandError> {
        let raw = self
            .get(a, &["deployments", "applications", id], &[])
            .await?;
        let items = deployment_rows(&raw["deployments"], "deployments.applications.list")?;
        Ok(json!({"count":rows(&items)?.len(),"deployments":items}))
    }
    pub async fn deployment_logs(
        &self,
        a: &ResolvedAccount,
        id: &str,
        offset: Option<i64>,
        max: i64,
    ) -> Result<Value, HandError> {
        logs::validate(offset, max)?;
        let raw = self.get(a, &["deployments", id], &[]).await?;
        object(&raw)?;
        Ok(merge(
            project(&raw, DEPLOYMENT),
            logs::page(&raw, &a.credential, offset, max)?,
        ))
    }
    pub async fn restart(
        &self,
        account: &ResolvedAccount,
        request: RestartRequest<'_>,
    ) -> Result<Value, HandError> {
        confirmation(request.confirmed)?;
        let id = identifier(request.uuid, request.resource.field())?;
        let raw = self
            .request(
                account,
                Method::POST,
                &[request.resource.path(), id, "restart"],
                &restart_query(request.resource, request.pull_latest),
            )
            .await?;
        object(&raw)?;
        Ok(restart_projection(
            &raw,
            request.resource,
            id,
            request.pull_latest,
        ))
    }
    pub async fn deploy(
        &self,
        account: &ResolvedAccount,
        request: DeployRequest<'_>,
    ) -> Result<Value, HandError> {
        confirmation(request.confirmed)?;
        let id = identifier(request.uuid, request.resource.field())?;
        let raw = self
            .request(
                account,
                Method::POST,
                &["deploy"],
                &[("uuid", id), ("force", bool_str(request.force_rebuild))],
            )
            .await?;
        deploy_projection(&raw, &request, id)
    }
}

fn bool_str(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}
fn sort_variables(list: &mut [Value]) {
    list.sort_by_key(|v| v["key"].as_str().unwrap_or_default().to_lowercase());
}
fn project_scope_path(project: &str) -> Result<Vec<&str>, HandError> {
    Ok(vec![
        "projects",
        identifier(project, "project_uuid")?,
        "envs",
    ])
}

fn environment_scope_path<'a>(
    project: &'a str,
    environment: &'a str,
) -> Result<Vec<&'a str>, HandError> {
    Ok(vec![
        "projects",
        identifier(project, "project_uuid")?,
        "environments",
        identifier(environment, "environment_uuid")?,
        "envs",
    ])
}

fn shared_path<'a>(
    scope: &str,
    p: &'a str,
    e: &'a str,
    s: &'a str,
) -> Result<Vec<&'a str>, HandError> {
    match scope {
        "team" if p.is_empty() && e.is_empty() && s.is_empty() => Ok(vec!["team", "envs"]),
        "project" if e.is_empty() && s.is_empty() => project_scope_path(p),
        "environment" if s.is_empty() => environment_scope_path(p, e),
        "server" if p.is_empty() && e.is_empty() => {
            Ok(vec!["servers", identifier(s, "server_uuid")?, "envs"])
        }
        "team" | "project" | "environment" | "server" => Err(invalid(format!(
            "{scope} scope has unexpected resource identifiers"
        ))),
        _ => Err(invalid(
            "scope must be team, project, environment or server",
        )),
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    Application,
    Service,
}
impl ResourceKind {
    fn path(self) -> &'static str {
        match self {
            Self::Application => "applications",
            Self::Service => "services",
        }
    }
    fn field(self) -> &'static str {
        match self {
            Self::Application => "application_uuid",
            Self::Service => "service_uuid",
        }
    }
}
pub enum RuntimeResource<'a> {
    Application(&'a str, &'a str),
    Service(&'a str, &'a str),
}
pub struct LogWindow {
    pub lines: i64,
    pub show_timestamps: bool,
    pub offset: Option<i64>,
    pub max_chars: i64,
}

#[cfg(test)]
mod response_contract_tests {
    use super::*;

    #[test]
    fn deployment_list_shape_is_a_closed_non_secret_taxonomy() {
        let good = json!([{"status":"finished", "secret":"not-observable"}]);
        assert_eq!(list_shape(&good), "array<object>");
        assert!(deployment_rows(&good, "deployments.list").is_ok());
        for (invalid, category) in [
            (json!({"message":"synthetic-private-body"}), "object"),
            (json!([{"status":"queued"}, 123]), "array<nonobject>"),
            (json!("synthetic-private-body"), "string"),
            (Value::Null, "null"),
        ] {
            assert_eq!(list_shape(&invalid), category);
            assert!(matches!(
                deployment_rows(&invalid, "deployments.list"),
                Err(HandError::InvalidResponse)
            ));
        }
    }
}
