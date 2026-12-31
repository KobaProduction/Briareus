//! WayLane device material is accepted only on the private write boundary.
//! Public snapshots and secrets consumed inside the Hand have distinct types.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroizing;

pub type Nodes = BTreeMap<String, Vec<String>>;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WaylanePolicy {
    pub revision: i32,
    pub updated_at: String,
    pub nodes: Nodes,
    pub test: Option<WaylaneDevice>,
    pub devices: BTreeMap<String, WaylaneDevice>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WaylaneDevice {
    pub subscription_uuid: String,
    pub feed_origin: String,
    pub hwid_set: bool,
    pub user_agent: String,
    pub allow_registration: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaylanePolicyUpdate {
    pub expected_revision: i32,
    pub updated_at: String,
    pub nodes: Nodes,
    pub test: Option<WaylaneDeviceUpdate>,
    pub devices: BTreeMap<String, WaylaneDeviceUpdate>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaylaneDeviceUpdate {
    pub subscription_uuid: String,
    pub feed_origin: String,
    pub hwid: Option<Zeroizing<String>>,
    pub user_agent: String,
    pub allow_registration: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid WayLane policy")]
pub struct WaylaneContractError;

pub fn valid_header(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && s.trim() == s && s.bytes().all(|c| (32..=126).contains(&c))
}

pub fn valid_device_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub fn valid_node(id: &str, actions: &[String]) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|v| v.to_string() == id)
        && (1..=3).contains(&actions.len())
        && actions.iter().collect::<BTreeSet<_>>().len() == actions.len()
        && actions
            .iter()
            .all(|v| matches!(v.as_str(), "rename" | "reconnect" | "assign_xray"))
}

impl WaylaneDevice {
    fn valid(&self) -> bool {
        self.hwid_set
            && uuid::Uuid::parse_str(&self.subscription_uuid).is_ok()
            && valid_header(&self.user_agent)
            && self.feed_origin.len() <= 512
            && url::Url::parse(&self.feed_origin).is_ok_and(|url| {
                url.scheme() == "https" && url.origin().ascii_serialization() == self.feed_origin
            })
    }
}

impl WaylanePolicy {
    pub fn validate(&self) -> Result<(), WaylaneContractError> {
        if self.revision < 0
            || chrono::DateTime::parse_from_rfc3339(&self.updated_at).is_err()
            || self.nodes.len() > 512
            || self.devices.len() > 32
            || !self
                .nodes
                .iter()
                .all(|(id, actions)| valid_node(id, actions))
            || !self.devices.keys().all(|k| valid_device_key(k))
            || !self
                .devices
                .values()
                .chain(self.test.iter())
                .all(WaylaneDevice::valid)
        {
            return Err(WaylaneContractError);
        }
        Ok(())
    }
}

impl WaylaneDeviceUpdate {
    pub fn matches_public(&self, saved: &WaylaneDevice) -> bool {
        saved.hwid_set
            && self.subscription_uuid == saved.subscription_uuid
            && self.feed_origin == saved.feed_origin
            && self.user_agent == saved.user_agent
            && self.allow_registration == saved.allow_registration
    }
}

impl WaylanePolicyUpdate {
    pub fn matches_public(&self, saved: &WaylanePolicy) -> bool {
        let same_default = match (&self.test, &saved.test) {
            (Some(before), Some(after)) => before.matches_public(after),
            (None, None) => true,
            _ => false,
        };
        same_default
            && self.expected_revision.checked_add(1) == Some(saved.revision)
            && self.updated_at == saved.updated_at
            && self.nodes == saved.nodes
            && self.devices.len() == saved.devices.len()
            && self
                .devices
                .iter()
                .all(|(name, d)| saved.devices.get(name).is_some_and(|s| d.matches_public(s)))
    }
}
