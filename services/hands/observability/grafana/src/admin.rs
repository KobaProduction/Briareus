//! Read-only identity and RBAC adaptation of upstream tools/admin.go and user.go.
use crate::grafana::{GrafanaApi, invalid, uid};
use briareus_hand_core::{AccountDirectory, HandError, http::ApiSegment};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize, JsonSchema)]
pub struct Teams {
    pub account_id: String,
    #[serde(default)]
    pub query: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct OrgUsers {
    pub account_id: String,
    #[serde(default)]
    pub query: String,
    #[serde(default = "hundred")]
    pub limit: u32,
    #[serde(default = "one")]
    pub page: u32,
}
fn hundred() -> u32 {
    100
}
fn one() -> u32 {
    1
}
#[derive(Deserialize, JsonSchema)]
pub struct Roles {
    pub account_id: String,
    #[serde(default, rename = "delegatableOnly")]
    pub delegatable_only: bool,
}
#[derive(Deserialize, JsonSchema)]
pub struct Role {
    pub account_id: String,
    #[serde(rename = "roleUID")]
    pub role_uid: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct UserRoles {
    pub account_id: String,
    #[serde(rename = "userIds")]
    pub ids: Vec<u64>,
}
#[derive(Deserialize, JsonSchema)]
pub struct TeamRoles {
    pub account_id: String,
    #[serde(rename = "teamIds")]
    pub ids: Vec<u64>,
}
#[derive(Deserialize, JsonSchema)]
pub struct ResourcePermissions {
    pub account_id: String,
    pub resource: String,
    #[serde(rename = "resourceId")]
    pub resource_id: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct ResourceDescription {
    pub account_id: String,
    #[serde(rename = "resourceType")]
    pub resource_type: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct Plugin {
    pub account_id: String,
    #[serde(rename = "pluginId")]
    pub plugin_id: String,
}
fn allowed_resource(value: &str) -> Result<(), HandError> {
    if !matches!(
        value,
        "dashboards" | "datasources" | "folders" | "teams" | "users" | "serviceaccounts"
    ) {
        return Err(invalid("unsupported RBAC resource type"));
    }
    Ok(())
}
fn role_id(id: &str) -> Result<(), HandError> {
    if id.is_empty()
        || id.len() > 256
        || id == "."
        || id == ".."
        || id
            .bytes()
            .any(|b| b.is_ascii_control() || b == b'/' || b == b'\\')
    {
        return Err(invalid("invalid role UID"));
    }
    Ok(())
}
fn fields(v: &Value, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|k| v.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    )
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn teams(&self, p: &Teams) -> Result<Value, HandError> {
        if p.query.len() > 512 {
            return Err(invalid("team query too long"));
        }
        self.client(&p.account_id)
            .await?
            .json(
                Method::GET,
                &["api", "teams", "search"],
                &[("query", &p.query), ("perpage", "100")],
                None,
            )
            .await
    }
    pub async fn org_users(&self, p: &OrgUsers) -> Result<Value, HandError> {
        if p.query.len() > 512 || p.page == 0 || !(1..=1000).contains(&p.limit) {
            return Err(invalid("invalid query, page or limit"));
        }
        self.client(&p.account_id)
            .await?
            .json(
                Method::GET,
                &["api", "org", "users", "search"],
                &[
                    ("query", &p.query),
                    ("perpage", &p.limit.to_string()),
                    ("page", &p.page.to_string()),
                ],
                None,
            )
            .await
    }
    pub async fn roles(&self, p: &Roles) -> Result<Value, HandError> {
        let q = if p.delegatable_only {
            vec![("delegatable", "true")]
        } else {
            vec![]
        };
        self.client(&p.account_id)
            .await?
            .json(Method::GET, &["api", "access-control", "roles"], &q, None)
            .await
    }
    pub async fn role(&self, p: &Role, assignments: bool) -> Result<Value, HandError> {
        role_id(&p.role_uid)?;
        let mut path = vec![
            ApiSegment::Literal("api"),
            ApiSegment::Literal("access-control"),
            ApiSegment::Literal("roles"),
            ApiSegment::Opaque(&p.role_uid),
        ];
        if assignments {
            path.push(ApiSegment::Literal("assignments"));
        }
        Ok(self
            .client(&p.account_id)
            .await?
            .json_response(Method::GET, &path, &[], None)
            .await?
            .body)
    }
    pub async fn assigned_roles(
        &self,
        account: &str,
        ids: &[u64],
        teams: bool,
    ) -> Result<Value, HandError> {
        if ids.is_empty() || ids.len() > 100 || ids.contains(&0) {
            return Err(invalid("1..100 positive IDs required"));
        }
        let (resource, key) = if teams {
            ("teams", "teamIds")
        } else {
            ("users", "userIds")
        };
        let mut body = json!({});
        body[key] = json!(ids);
        // POST here is a read-only RBAC search, not an assignment change.
        self.client(account)
            .await?
            .json(
                Method::POST,
                &["api", "access-control", resource, "roles", "search"],
                &[],
                Some(&body),
            )
            .await
    }
    pub async fn resource_permissions(&self, p: &ResourcePermissions) -> Result<Value, HandError> {
        allowed_resource(&p.resource)?;
        uid(&p.resource_id)?;
        self.get(
            &p.account_id,
            &["api", "access-control", &p.resource, &p.resource_id],
        )
        .await
    }
    pub async fn resource_description(&self, p: &ResourceDescription) -> Result<Value, HandError> {
        allowed_resource(&p.resource_type)?;
        self.get(
            &p.account_id,
            &["api", "access-control", &p.resource_type, "description"],
        )
        .await
    }
    pub async fn user_info(&self, account: &str) -> Result<Value, HandError> {
        let client = self.client(account).await?;
        let user = client
            .json(Method::GET, &["api", "user"], &[], None)
            .await?;
        if !user.is_object() {
            return Err(HandError::InvalidResponse);
        }
        let mut info = fields(&user, &["login", "email", "name", "isGrafanaAdmin"]);
        let org = client.json(Method::GET, &["api", "org"], &[], None).await;
        info["currentOrgId"] = org
            .ok()
            .and_then(|v| v.get("id").cloned())
            .or_else(|| user.get("orgId").cloned())
            .unwrap_or(Value::Null);
        // An unavailable org listing is not evidence that no orgs exist.
        if let Ok(orgs) = client
            .json(Method::GET, &["api", "user", "orgs"], &[], None)
            .await
        {
            let rows = orgs.as_array().ok_or(HandError::InvalidResponse)?;
            info["orgs"] = json!(
                rows.iter()
                    .map(|v| fields(v, &["orgId", "name", "role"]))
                    .collect::<Vec<_>>()
            );
        } else {
            info["orgs"] = Value::Null;
        }
        Ok(info)
    }
    pub async fn plugin(&self, p: &Plugin) -> Result<Value, HandError> {
        uid(&p.plugin_id)?;
        let result = self
            .get(&p.account_id, &["api", "plugins", &p.plugin_id, "settings"])
            .await;
        match result {
            Err(HandError::UpstreamStatus(404)) => {
                Ok(json!({"installed":false,"pluginId":p.plugin_id}))
            }
            Ok(v) => Ok(
                json!({"installed":true,"pluginId":v["id"],"name":v["name"],"type":v["type"],"version":v["info"]["version"],"enabled":v["enabled"]}),
            ),
            Err(e) => Err(e),
        }
    }
}
