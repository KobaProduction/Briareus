//! ZITADEL provisioning adapter for the application node-role port.
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::{Client, StatusCode, redirect::Policy};
use serde::{Deserialize, Serialize};

use crate::{
    application::node_registration::{
        NodeRole, NodeRoleProvisioner, ProvisioningError, RoleRegistration,
    },
    domain::PublicOrigin,
};

const MAX_RESPONSE: usize = 65536;
const SERVICE: &str = "/zitadel.project.v2.ProjectService/";

#[derive(Deserialize)]
struct Role {
    #[serde(rename = "projectId")]
    project_id: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ResultCount {
    Number(u64),
    Decimal(String),
}

impl ResultCount {
    fn count(&self) -> Result<u64, ProvisioningError> {
        match self {
            Self::Number(value) => Ok(*value),
            Self::Decimal(value) => value.parse().map_err(|_| ProvisioningError),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pagination {
    total_result: Option<ResultCount>,
}

#[derive(Deserialize)]
struct Roles {
    #[serde(rename = "projectRoles")]
    project_roles: Option<Vec<Role>>,
    pagination: Option<Pagination>,
}

impl Roles {
    // The request is scoped to the exact project and equality-filtered role key.
    // Some ZITADEL responses expose only the matching result count, not the rows.
    fn confirms(&self, role: &NodeRole) -> Result<bool, ProvisioningError> {
        if let Some(rows) = &self.project_roles {
            // Never use count metadata to override a returned mismatching row.
            return Ok(rows
                .iter()
                .any(|entry| entry.project_id == role.project() && entry.key == role.key()));
        }
        let pagination = self.pagination.as_ref().ok_or(ProvisioningError)?;
        match pagination
            .total_result
            .as_ref()
            .map(ResultCount::count)
            .transpose()?
            .unwrap_or(0)
        {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ProvisioningError),
        }
    }
}

#[derive(Deserialize)]
struct Created {
    #[serde(rename = "creationDate")]
    creation_date: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListRoles<'a> {
    project_id: &'a str,
    filters: [RoleFilter<'a>; 1],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RoleFilter<'a> {
    role_key_filter: RoleKeyFilter<'a>,
}

#[derive(Serialize)]
struct RoleKeyFilter<'a> {
    key: &'a str,
    method: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AddRole<'a> {
    project_id: &'a str,
    role_key: &'a str,
    display_name: String,
    group: &'static str,
}

pub(crate) struct ZitadelRoleProvisioner {
    origin: PublicOrigin,
    client: Client,
    token: String,
}

// A successful ZITADEL response is consumed as a bounded stream; all other
// status codes retain their original status-only classification.
async fn read_bounded_response(response: reqwest::Response) -> Result<Vec<u8>, ProvisioningError> {
    let mut result = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| ProvisioningError)?;
        if chunk.len() > MAX_RESPONSE - result.len() {
            return Err(ProvisioningError);
        }
        result.extend_from_slice(&chunk);
    }
    Ok(result)
}

fn list_role_filter(role: &NodeRole) -> ListRoles<'_> {
    ListRoles {
        project_id: role.project(),
        filters: [RoleFilter {
            role_key_filter: RoleKeyFilter {
                key: role.key(),
                method: "TEXT_FILTER_METHOD_EQUALS",
            },
        }],
    }
}

fn add_node_role(role: &NodeRole) -> AddRole<'_> {
    let key = role.key();
    AddRole {
        project_id: role.project(),
        role_key: key,
        display_name: format!("{}{}", key[..1].to_ascii_uppercase(), &key[1..]),
        group: "Nodes",
    }
}

fn confirmed_creation(body: &[u8]) -> Result<RoleRegistration, ProvisioningError> {
    let created: Created = serde_json::from_slice(body).map_err(|_| ProvisioningError)?;
    chrono::DateTime::parse_from_rfc3339(&created.creation_date).map_err(|_| ProvisioningError)?;
    Ok(RoleRegistration::Created)
}
impl ZitadelRoleProvisioner {
    pub(crate) fn new(issuer: &str, token: &str) -> anyhow::Result<Self> {
        let origin = PublicOrigin::parse(issuer)?;
        anyhow::ensure!(
            !token.is_empty() && !token.chars().any(char::is_whitespace),
            "Protected node provisioning credential required"
        );
        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            origin,
            client,
            token: token.to_owned(),
        })
    }

    async fn call(
        &self,
        operation: &str,
        body: &impl Serialize,
    ) -> Result<(StatusCode, Vec<u8>), ProvisioningError> {
        let response = self
            .client
            .post(format!("{}{SERVICE}{operation}", self.origin.url()))
            .bearer_auth(&self.token)
            .header("Connect-Protocol-Version", "1")
            .json(body)
            .send()
            .await
            .map_err(|_| ProvisioningError)?;
        let status = response.status();
        let body = if status == StatusCode::OK {
            read_bounded_response(response).await?
        } else {
            Vec::new()
        };
        Ok((status, body))
    }

    async fn confirm_concurrent_creation(
        &self,
        role: &NodeRole,
    ) -> Result<RoleRegistration, ProvisioningError> {
        // A concurrent creation counts only if the exact project-role key exists.
        if self.exists(role).await? {
            Ok(RoleRegistration::Existing)
        } else {
            Err(ProvisioningError)
        }
    }

    async fn exists(&self, role: &NodeRole) -> Result<bool, ProvisioningError> {
        let (status, body) = self
            .call("ListProjectRoles", &list_role_filter(role))
            .await?;
        if status != StatusCode::OK {
            return Err(ProvisioningError);
        }
        let roles: Roles = serde_json::from_slice(&body).map_err(|_| ProvisioningError)?;
        roles.confirms(role)
    }
}

impl NodeRoleProvisioner for ZitadelRoleProvisioner {
    async fn ensure_role(&self, role: &NodeRole) -> Result<RoleRegistration, ProvisioningError> {
        if self.exists(role).await? {
            return Ok(RoleRegistration::Existing);
        }
        let (status, body) = self.call("AddProjectRole", &add_node_role(role)).await?;
        if status == StatusCode::CONFLICT {
            return self.confirm_concurrent_creation(role).await;
        }
        if status != StatusCode::OK {
            return Err(ProvisioningError);
        }
        confirmed_creation(&body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, extract::State, response::IntoResponse, routing::post};
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn exact_filter_accepts_count_only_without_overriding_explicit_rows() {
        let role = NodeRole::new("project", "node").unwrap();
        let check = |raw: &str| {
            serde_json::from_str::<Roles>(raw)
                .map_err(|_| ProvisioningError)
                .and_then(|roles| roles.confirms(&role))
        };
        assert!(check(r#"{"pagination":{"totalResult":"1","appliedLimit":"100"}}"#).unwrap());
        assert!(!check(r#"{"pagination":{"totalResult":"0"}}"#).unwrap());
        assert!(!check(r#"{"pagination":{}}"#).unwrap());
        assert!(!check(r#"{"pagination":{"totalResult":"1"},"projectRoles":[{"projectId":"other","key":"node"}]}"#).unwrap());
        assert!(check(r#"{"pagination":{"totalResult":"2"}}"#).is_err());
        assert!(check(r#"{"pagination":{"totalResult":"bad"}}"#).is_err());
        assert!(check("{}").is_err());
    }

    fn conflict_role_rows(confirm: bool, attempt: usize) -> serde_json::Value {
        if attempt > 0 && confirm {
            json!({"projectRoles":[{"projectId":"project","key":"node"}]})
        } else {
            json!({"projectRoles":[{"projectId":"other","key":"node"}]})
        }
    }

    fn conflict_fixture_routes(confirm: bool, calls: Arc<AtomicUsize>) -> Router {
        let role_lookup = post(move |State(calls): State<Arc<AtomicUsize>>| async move {
            let attempt = calls.fetch_add(1, Ordering::SeqCst);
            Json(conflict_role_rows(confirm, attempt))
        });
        Router::new()
            .route(
                "/zitadel.project.v2.ProjectService/ListProjectRoles",
                role_lookup,
            )
            .route(
                "/zitadel.project.v2.ProjectService/AddProjectRole",
                post(|| async { StatusCode::CONFLICT.into_response() }),
            )
            .with_state(calls)
    }

    async fn assert_conflict_requires_confirmation(confirm: bool) {
        let calls = Arc::new(AtomicUsize::new(0));
        let routes = conflict_fixture_routes(confirm, calls.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let adapter = ZitadelRoleProvisioner::new(&issuer, "synthetic-provisioner").unwrap();
        let role = NodeRole::new("project", "node").unwrap();
        let result = adapter.ensure_role(&role).await;
        if confirm {
            assert_eq!(result.unwrap(), RoleRegistration::Existing);
        } else {
            assert!(result.is_err());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn conflicting_creation_requires_confirmation_of_exact_role() {
        for confirm in [true, false] {
            assert_conflict_requires_confirmation(confirm).await;
        }
    }
}
