use briareus_provider_accounts::ProviderAccountError as Error;
use briareus_waylane_contracts::{
    Nodes, WaylaneDevice, WaylaneDeviceUpdate, WaylanePolicy, WaylanePolicyUpdate, valid_header,
};
use serde::Deserialize;
use std::collections::BTreeMap;
use zeroize::Zeroizing;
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

trait ResolveDevice {
    fn resolve_hwid(&self, old: Option<&WaylaneRuntimeDevice>) -> Result<String, Error>;
    fn resolve(
        &self,
        old: Option<&WaylaneRuntimeDevice>,
        sub: Option<&str>,
    ) -> Result<WaylaneRuntimeDevice, Error>;
}
impl ResolveDevice for WaylaneDeviceUpdate {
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

pub(super) trait ResolvePolicy {
    fn resolve_devices(
        &self,
        old: &WaylaneRuntimePolicy,
        sub: Option<&str>,
    ) -> Result<BTreeMap<String, WaylaneRuntimeDevice>, Error>;
    fn resolve(
        &self,
        old: &WaylaneRuntimePolicy,
        sub: Option<&str>,
    ) -> Result<WaylaneRuntimePolicy, Error>;
    fn materialize_hwids(&mut self, policy: &WaylaneRuntimePolicy) -> Result<(), Error>;
}

impl ResolvePolicy for WaylanePolicyUpdate {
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

    fn resolve(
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
        resolved.public().validate().map_err(|_| Error::Invalid)?;
        Ok(resolved)
    }
    fn materialize_hwids(&mut self, policy: &WaylaneRuntimePolicy) -> Result<(), Error> {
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
