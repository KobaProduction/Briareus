mod nodes;
use crate::accounts::WaylaneRuntimePolicy;
use crate::{
    panel::{self, Panel, Result},
    policy::WayLaneDirectory,
    projection::*,
};
use briareus_hand_core::HandError;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[cfg(test)]
#[path = "../tests/units/api.rs"]
pub(crate) mod tests;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Account {
    account_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Collection {
    Nodes,
    Hosts,
    Groups,
    Xray,
    Blazecore,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Inventory {
    account_id: String,
    resource: Collection,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Node {
    account_id: String,
    node_uuid: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Find {
    account_id: String,
    uuid_prefix: String,
    owner_id: Option<u32>,
    #[serde(default)]
    offset: u32,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    account_id: String,
    subscription_uuid: Option<String>,
    #[serde(default)]
    include_hosts: bool,
    #[serde(default)]
    include_devices: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Latency {
    account_id: String,
    node_uuid: String,
    engine: String,
    config_id: String,
    expected_generation: u32,
    source_revision: Option<u32>,
    tags: Vec<String>,
}

#[derive(Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum Action {
    Rename,
    Reconnect,
    AssignXray,
}
impl Action {
    fn key(&self) -> &'static str {
        match self {
            Self::Rename => "rename",
            Self::Reconnect => "reconnect",
            Self::AssignXray => "assign_xray",
        }
    }
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Change {
    account_id: String,
    node_uuid: String,
    #[serde(rename = "operation")]
    action: Action,
    #[serde(default)]
    confirm: bool,
    display_name: Option<String>,
    expected_name: Option<String>,
    expected_generation: Option<u32>,
    config_id: Option<String>,
    expected_revision: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Diagnose {
    account_id: String,
    /// Approved device alias. Omit for the operator's default test profile.
    device: Option<String>,
    confirm_device_registration: bool,
}

fn uuid(s: &str) -> Result<String> {
    Uuid::parse_str(s)
        .map(|id| id.to_string())
        .map_err(|_| HandError::Invalid("expected a UUID".into()))
}

async fn saved_documents(panel: &Panel, offset: usize, limit: Option<usize>) -> Result<Value> {
    panel.require("cores", "read")?;
    if offset > i32::MAX as usize {
        return Err(HandError::Invalid("invalid document offset".into()));
    }
    let limit = limit.unwrap_or(50).clamp(1, 100);
    let path = format!(
        "/api/core-configurations/blazecore/catalog-page?compatibility=true&limit={limit}&offset={offset}"
    );
    let page = panel.get(&path).await?;
    let items = rows(&page, "items")?
        .iter()
        .take(limit)
        .map(|row| fields(row, CORE))
        .collect::<Vec<_>>();
    Ok(json!({"items":items, "offset":offset, "next_offset":page["next_offset"].as_u64()}))
}

const RESOURCES: &[(&str, &str)] = &[
    ("nodes", "read update reconnect stats update_core"),
    ("subscriptions", "read"),
    ("hosts", "read"),
    ("groups", "read"),
    ("cores", "read"),
    ("hwids", "read"),
    ("admins", "read"),
];
fn panel_grants(panel: &Panel) -> Value {
    let mut grants = json!({});
    for &(resource, actions) in RESOURCES {
        for action in actions.split_ascii_whitespace() {
            let scope = match panel.level(resource, action) {
                2 => "all",
                1 => "own",
                _ => "denied",
            };
            grants[resource][action] = json!(scope);
        }
    }
    grants
}

fn search_path(p: &Find) -> Result<String> {
    let prefix = p.uuid_prefix.replace('-', "");
    if !(4..=32).contains(&prefix.len()) || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HandError::Invalid(
            "provide 4 to 32 hexadecimal characters from an internal UUID".into(),
        ));
    }
    let mut path = format!(
        "/api/subscriptions?uuid_search={prefix}&limit=30&offset={}",
        p.offset
    );
    if let Some(owner) = p.owner_id {
        path.push_str(&format!("&owner_id={owner}"));
    }
    Ok(path)
}

async fn subscription(panel: &Panel, p: &Inspect) -> Result<(String, Value)> {
    let id = uuid(
        p.subscription_uuid
            .as_deref()
            .or(panel.account.external_id.as_deref())
            .ok_or_else(|| HandError::Invalid("select an internal subscription UUID".into()))?,
    )?;
    let path = format!("/api/subscriptions/{id}");
    let sub = panel.get(&path).await?;
    if sub["uuid"] != id {
        return Err(HandError::InvalidResponse);
    }
    Ok((path, sub))
}

async fn subscription_hosts(panel: &Panel, sub: &Value) -> Result<Value> {
    panel.require("groups", "read")?;
    panel.require("hosts", "read")?;
    candidates(
        sub,
        &panel.get("/api/groups").await?,
        &panel.get("/api/hosts").await?,
    )
}

async fn subscription_devices(panel: &Panel, path: &str) -> Result<Value> {
    panel.require("hwids", "read")?;
    let devices = panel.get(&format!("{path}/devices")).await?;
    let items = rows(&devices, "devices")?
        .iter()
        .take(100)
        .map(|v| {
            fields(
                v,
                "device_os os_version device_model created_at last_used_at",
            )
        })
        .collect::<Vec<_>>();
    Ok(json!({"count":devices["count"].as_u64(),"items":items}))
}

async fn feed_link(panel: &Panel, profile: &WaylaneRuntimePolicy, p: &Diagnose) -> Result<String> {
    let subscription = panel.account.external_id.as_deref();
    let device = profile
        .device(p.device.as_deref(), subscription)
        .ok_or(HandError::Forbidden)?;
    let id = uuid(&device.subscription_uuid)?;
    let data = panel.get(&format!("/api/subscriptions/{id}/link")).await?;
    if data["subscription_uuid"] != id {
        return Err(HandError::InvalidResponse);
    }
    data["url"]
        .as_str()
        .map(str::to_owned)
        .ok_or(HandError::InvalidResponse)
}

pub struct WayLaneApi<D> {
    directory: D,
}
impl<D: WayLaneDirectory> WayLaneApi<D> {
    pub fn new(directory: D) -> Self {
        Self { directory }
    }

    async fn policy(&self, panel: &Panel) -> Result<WaylaneRuntimePolicy> {
        let policy = self.directory.profile(&panel.account).await?;
        if policy.updated_at != panel.account.updated_at {
            return Err(HandError::Forbidden);
        }
        Ok(policy)
    }

    async fn recheck(&self, panel: &Panel, revision: i32) -> Result<WaylaneRuntimePolicy> {
        let latest = self.policy(panel).await?;
        if revision <= 0 || latest.revision != revision {
            return Err(HandError::Forbidden);
        }
        Ok(latest)
    }
    async fn panel(&self, id: &str) -> Result<Panel> {
        let id = uuid(id)?;
        let account = self.directory.resolve(&id).await?;
        if account.id != id {
            return Err(HandError::AccountUnavailable);
        }
        Panel::connect(account).await
    }
    pub async fn accounts(&self) -> Result<Value> {
        let sources = self.directory.sources().await?;
        let accounts = rows(&sources, "sources")?
            .iter()
            .filter(|v| v["enabled"] == true)
            .map(|v| fields(v, "id alias updated_at"))
            .collect::<Vec<_>>();
        Ok(json!({"accounts":accounts}))
    }
    pub async fn access(&self, p: Account) -> Result<Value> {
        let panel = self.panel(&p.account_id).await?;
        let grants = panel_grants(&panel);
        let profile = self.policy(&panel).await?;
        let subscription = panel.account.external_id.as_deref();
        let devices = profile
            .devices
            .keys()
            .filter(|key| profile.device(Some(key), subscription).is_some())
            .collect::<Vec<_>>();
        Ok(
            json!({"account_id":panel.account.id,"panel_grants":grants,"owner":panel.role["is_owner"]==true,
            "test_subscription_configured":panel.account.external_id.is_some(),
            "approved_test_device":profile.device(None,subscription).is_some(),"devices":devices,
            "change_targets":profile.nodes.len(),"policy_revision":profile.revision}),
        )
    }

    pub async fn inventory(&self, p: Inventory) -> Result<Value> {
        let panel = self.panel(&p.account_id).await?;
        let (resource, path, key, columns) = match p.resource {
            Collection::Nodes => ("nodes", "/api/node-registry/nodes", "nodes", NODE),
            Collection::Hosts => ("hosts", "/api/hosts", "hosts", HOST),
            Collection::Groups => ("groups", "/api/groups", "groups", GROUP),
            Collection::Xray => ("cores", "/api/cores", "cores", CORE),
            Collection::Blazecore => return saved_documents(&panel, p.offset, p.limit).await,
        };
        panel.require(resource, "read")?;
        let data = panel.get(path).await?;
        let records = rows(&data, key)?;
        let items = records
            .iter()
            .skip(p.offset)
            .take(p.limit.unwrap_or(50).clamp(1, 100))
            .map(|v| fields(v, columns))
            .collect::<Vec<_>>();
        Ok(json!({"total":records.len(),"offset":p.offset,"items":items}))
    }

    pub async fn node_status(&self, p: Node) -> Result<Value> {
        let base = format!("/api/node-registry/nodes/{}", uuid(&p.node_uuid)?);
        let panel = self.panel(&p.account_id).await?;
        panel.require("nodes", "read")?;
        let node = panel.get(&base).await?;
        if node["node_uuid"] != uuid(&p.node_uuid)? {
            return Err(HandError::InvalidResponse);
        }
        let operation = panel.get(&format!("{base}/operation")).await?;
        let xray = runtime(panel.get(&format!("{base}/xray")).await);
        let blaze = runtime(panel.get(&format!("{base}/blazecore")).await);
        Ok(
            json!({"node":fields(&node,NODE),"operation":fields(&operation,OP),"xray":xray,"blazecore":blaze}),
        )
    }

    pub async fn subscription_find(&self, p: Find) -> Result<Value> {
        let path = search_path(&p)?;
        let panel = self.panel(&p.account_id).await?;
        panel.require("subscriptions", "read")?;
        let data = panel.get(&path).await?;
        let items = rows(&data, "items")?
            .iter()
            .take(30)
            .map(|v| fields(v, SUB))
            .collect::<Vec<_>>();
        Ok(json!({"total":data["total"].as_u64(),"items":items}))
    }

    pub async fn subscription_inspect(&self, p: Inspect) -> Result<Value> {
        let panel = self.panel(&p.account_id).await?;
        panel.require("subscriptions", "read")?;
        let (path, sub) = subscription(&panel, &p).await?;
        let mut result = json!({"subscription":fields(&sub,SUB)});
        if p.include_hosts {
            result["hosts"] = subscription_hosts(&panel, &sub).await?;
        }
        if p.include_devices {
            result["devices"] = subscription_devices(&panel, &path).await?;
        }
        Ok(result)
    }

    pub async fn diagnose(&self, p: Diagnose) -> Result<Value> {
        if !p.confirm_device_registration {
            return Err(HandError::Forbidden);
        }
        let panel = self.panel(&p.account_id).await?;
        panel.require("subscriptions", "read")?;
        let profile = self.policy(&panel).await?;
        let subscription = panel.account.external_id.as_deref();
        let link = feed_link(&panel, &profile, &p).await?;
        let latest = self.recheck(&panel, profile.revision).await?;
        let device = latest
            .device(p.device.as_deref(), subscription)
            .ok_or(HandError::Forbidden)?;
        delivered(&panel::feed(&link, &device.feed_origin, &device.hwid, &device.user_agent).await?)
    }
}
