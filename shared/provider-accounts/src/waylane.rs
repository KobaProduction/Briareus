//! WayLane device material is accepted only on the private write boundary.
//! Public snapshots and secrets consumed inside the Hand have distinct types.
use crate::ProviderAccountError as Error;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroizing;

type Nodes = BTreeMap<String, Vec<String>>;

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

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaylaneRuntimePolicy {
    pub revision: i32,
    pub updated_at: String,
    pub nodes: Nodes,
    pub test: Option<WaylaneRuntimeDevice>,
    pub devices: BTreeMap<String, WaylaneRuntimeDevice>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaylaneRuntimeDevice {
    pub subscription_uuid: String,
    pub feed_origin: String,
    pub hwid: String,
    pub user_agent: String,
    pub allow_registration: bool,
}

impl Drop for WaylaneRuntimeDevice {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.hwid.zeroize();
    }
}

impl WaylaneRuntimePolicy {
    pub fn device(
        &self,
        name: Option<&str>,
        subscription: Option<&str>,
    ) -> Option<&WaylaneRuntimeDevice> {
        let device = match name {
            None => self.test.as_ref(),
            Some(name) => self.devices.get(name),
        }?;
        (device.allow_registration && Some(device.subscription_uuid.as_str()) == subscription)
            .then_some(device)
    }

    pub(crate) fn public(&self) -> WaylanePolicy {
        WaylanePolicy {
            revision: self.revision,
            updated_at: self.updated_at.clone(),
            nodes: self.nodes.clone(),
            test: self.test.as_ref().map(WaylaneRuntimeDevice::public),
            devices: self
                .devices
                .iter()
                .map(|(k, v)| (k.clone(), v.public()))
                .collect(),
        }
    }
}

impl WaylaneRuntimeDevice {
    fn public(&self) -> WaylaneDevice {
        WaylaneDevice {
            subscription_uuid: self.subscription_uuid.clone(),
            feed_origin: self.feed_origin.clone(),
            hwid_set: !self.hwid.is_empty(),
            user_agent: self.user_agent.clone(),
            allow_registration: self.allow_registration,
        }
    }
}

fn valid_header(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && s.trim() == s && s.bytes().all(|c| (32..=126).contains(&c))
}

fn valid_device_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn valid_node(id: &str, actions: &[String]) -> bool {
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
    pub(crate) fn validate(&self) -> Result<(), Error> {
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
            return Err(Error::Invalid);
        }
        Ok(())
    }
}

impl WaylaneDeviceUpdate {
    fn matches_public(&self, saved: &WaylaneDevice) -> bool {
        saved.hwid_set
            && self.subscription_uuid == saved.subscription_uuid
            && self.feed_origin == saved.feed_origin
            && self.user_agent == saved.user_agent
            && self.allow_registration == saved.allow_registration
    }

    fn resolve_hwid(&self, old: Option<&WaylaneRuntimeDevice>) -> Result<String, Error> {
        let prior = old.filter(|d| {
            d.feed_origin == self.feed_origin && d.subscription_uuid == self.subscription_uuid
        });
        let hwid = self
            .hwid
            .as_deref()
            .or_else(|| prior.map(|d| &d.hwid))
            .ok_or(Error::Invalid)?;
        if !valid_header(hwid) {
            return Err(Error::Invalid);
        }
        Ok(hwid.clone())
    }

    fn resolve(
        &self,
        old: Option<&WaylaneRuntimeDevice>,
        sub: Option<&str>,
    ) -> Result<WaylaneRuntimeDevice, Error> {
        if Some(self.subscription_uuid.as_str()) != sub {
            return Err(Error::Invalid);
        }
        Ok(WaylaneRuntimeDevice {
            subscription_uuid: self.subscription_uuid.clone(),
            feed_origin: self.feed_origin.clone(),
            hwid: self.resolve_hwid(old)?,
            user_agent: self.user_agent.clone(),
            allow_registration: self.allow_registration,
        })
    }
}

impl WaylanePolicyUpdate {
    fn resolve_devices(
        &self,
        old: &WaylaneRuntimePolicy,
        sub: Option<&str>,
    ) -> Result<BTreeMap<String, WaylaneRuntimeDevice>, Error> {
        let mut devices = BTreeMap::new();
        for (alias, device) in &self.devices {
            devices.insert(alias.clone(), device.resolve(old.devices.get(alias), sub)?);
        }
        Ok(devices)
    }

    pub(crate) fn resolve(
        &self,
        old: &WaylaneRuntimePolicy,
        sub: Option<&str>,
    ) -> Result<WaylaneRuntimePolicy, Error> {
        if self.expected_revision != old.revision || self.updated_at != old.updated_at {
            return Err(Error::Conflict);
        }
        let devices = self.resolve_devices(old, sub)?;
        let resolved = WaylaneRuntimePolicy {
            revision: old.revision.checked_add(1).ok_or(Error::Conflict)?,
            updated_at: self.updated_at.clone(),
            nodes: self.nodes.clone(),
            test: self
                .test
                .as_ref()
                .map(|d| d.resolve(old.test.as_ref(), sub))
                .transpose()?,
            devices,
        };
        resolved.public().validate()?;
        Ok(resolved)
    }
}

impl WaylanePolicyUpdate {
    pub(crate) fn matches_public(&self, saved: &WaylanePolicy) -> bool {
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

    pub(crate) fn materialize_hwids(&mut self, policy: &WaylaneRuntimePolicy) -> Result<(), Error> {
        if let (Some(target), Some(source)) = (&mut self.test, &policy.test) {
            target.hwid = Some(Zeroizing::new(source.hwid.clone()));
        }
        for (alias, target) in &mut self.devices {
            let source = policy.devices.get(alias).ok_or(Error::Invalid)?;
            target.hwid = Some(Zeroizing::new(source.hwid.clone()));
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SUB: &str = "0c805c8b-1e30-4575-8ac5-385e411eaefe";

    fn empty() -> WaylaneRuntimePolicy {
        WaylaneRuntimePolicy {
            updated_at: "2026-07-07T00:00:00Z".into(),
            ..Default::default()
        }
    }

    fn update() -> WaylanePolicyUpdate {
        serde_json::from_value(json!({
            "updated_at":empty().updated_at, "expected_revision":0, "nodes":{}, "devices":{},
            "test":{"hwid":"private-test-hwid","allow_registration":true, "subscription_uuid": SUB,
                    "user_agent":"TestAgent/1","feed_origin":"https://feed.example.test"}
        }))
        .unwrap()
    }

    #[test]
    fn retained_hwid_requires_same_profile_and_origin() {
        let mut input = update();
        let prior = input.resolve(&empty(), Some(SUB)).unwrap();
        assert!(
            !serde_json::to_string(&prior.public())
                .unwrap()
                .contains("private-test-hwid")
        );
        input.test.as_mut().unwrap().hwid = None;
        input.expected_revision = 1;
        assert!(input.resolve(&prior, Some(SUB)).is_ok());
        let device = input.test.take().unwrap();
        input.devices.insert("mobile".into(), device);
        assert!(input.resolve(&prior, Some(SUB)).is_err());
        input.test = input.devices.remove("mobile");
        input.test.as_mut().unwrap().feed_origin = "https://other.example.test".into();
        assert!(input.resolve(&prior, Some(SUB)).is_err());
    }

    #[test]
    fn stale_account_and_unknown_actions_are_denied() {
        let mut input = update();
        assert!(input.resolve(&empty(), None).is_err());
        input.nodes.insert(SUB.into(), vec!["delete".into()]);
        assert!(input.resolve(&empty(), Some(SUB)).is_err());
        input.nodes.insert(SUB.into(), vec!["rename".into()]);
        assert!(input.resolve(&empty(), Some(SUB)).is_ok());
        input.updated_at = "2026-07-07T00:01:00Z".into();
        assert!(matches!(
            input.resolve(&empty(), Some(SUB)),
            Err(Error::Conflict)
        ));
    }

    #[test]
    fn origins_are_exact_and_header_values_are_single_line() {
        for origin in [
            "http://feed.example.test",
            "https://user@feed.example.test",
            "https://feed.example.test/path",
        ] {
            let mut input = update();
            input.test.as_mut().unwrap().feed_origin = origin.into();
            assert!(input.resolve(&empty(), Some(SUB)).is_err());
        }
        let mut input = update();
        input.test.as_mut().unwrap().user_agent = "ua\r\nX-Key: bad".into();
        assert!(input.resolve(&empty(), Some(SUB)).is_err());
    }
}
