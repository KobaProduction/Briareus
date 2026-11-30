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
struct Roles {
    #[serde(rename = "projectRoles", default)]
    project_roles: Vec<Role>,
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
        if status != StatusCode::OK {
            return Ok((status, Vec::new()));
        }
        let mut result = Vec::new();
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|_| ProvisioningError)?;
            if result.len() + chunk.len() > MAX_RESPONSE {
                return Err(ProvisioningError);
            }
            result.extend_from_slice(&chunk);
        }
        Ok((status, result))
    }

    async fn exists(&self, role: &NodeRole) -> Result<bool, ProvisioningError> {
        let (status, body) = self
            .call(
                "ListProjectRoles",
                &ListRoles {
                    project_id: role.project(),
                    filters: [RoleFilter {
                        role_key_filter: RoleKeyFilter {
                            key: role.key(),
                            method: "TEXT_FILTER_METHOD_EQUALS",
                        },
                    }],
                },
            )
            .await?;
        if status != StatusCode::OK {
            return Err(ProvisioningError);
        }
        let roles: Roles = serde_json::from_slice(&body).map_err(|_| ProvisioningError)?;
        Ok(roles
            .project_roles
            .iter()
            .any(|entry| entry.project_id == role.project() && entry.key == role.key()))
    }
}

impl NodeRoleProvisioner for ZitadelRoleProvisioner {
    async fn ensure_role(&self, role: &NodeRole) -> Result<RoleRegistration, ProvisioningError> {
        if self.exists(role).await? {
            return Ok(RoleRegistration::Existing);
        }
        let key = role.key();
        let (status, body) = self
            .call(
                "AddProjectRole",
                &AddRole {
                    project_id: role.project(),
                    role_key: key,
                    display_name: format!("{}{}", key[..1].to_ascii_uppercase(), &key[1..]),
                    group: "Nodes",
                },
            )
            .await?;
        if status == StatusCode::CONFLICT {
            // A concurrent creation is accepted only after confirming the exact role.
            return if self.exists(role).await? {
                Ok(RoleRegistration::Existing)
            } else {
                Err(ProvisioningError)
            };
        }
        if status != StatusCode::OK {
            return Err(ProvisioningError);
        }
        let created: Created = serde_json::from_slice(&body).map_err(|_| ProvisioningError)?;
        chrono::DateTime::parse_from_rfc3339(&created.creation_date)
            .map_err(|_| ProvisioningError)?;
        Ok(RoleRegistration::Created)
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

    #[tokio::test]
    async fn conflicting_creation_requires_confirmation_of_exact_role() {
        for confirm in [true, false] {
            let calls = Arc::new(AtomicUsize::new(0));
            let routes = Router::new()
                .route(
                    "/zitadel.project.v2.ProjectService/ListProjectRoles",
                    post({
                        move |State(calls): State<Arc<AtomicUsize>>| async move {
                            let attempt = calls.fetch_add(1, Ordering::SeqCst);
                            Json(if attempt > 0 && confirm {
                                json!({"projectRoles":[{"projectId":"project","key":"node"}]})
                            } else {
                                json!({"projectRoles":[{"projectId":"other","key":"node"}]})
                            })
                        }
                    }),
                )
                .route(
                    "/zitadel.project.v2.ProjectService/AddProjectRole",
                    post(|| async { StatusCode::CONFLICT.into_response() }),
                )
                .with_state(calls.clone());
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
    }
}
