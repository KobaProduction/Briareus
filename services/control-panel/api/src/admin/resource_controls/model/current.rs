//! Docker declarations independently observed for the exact container. A missing
//! observation is outside this value; null here is explicit absence of a Docker cap.
use crate::admin::ApiError;
use serde::{Deserialize, Deserializer, Serialize};

use super::Limits;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CurrentLimits {
    #[serde(deserialize_with = "explicit")]
    pub cpu_millicores: Option<u32>,
    pub memory_mib: u32,
    pub pids_limit: PidsSetting,
    pub shm_mib: u32,
}
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum PidsSetting {
    Count(u32),
    Default(PidsDefault),
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PidsDefault {
    Inherited,
    Zero,
    Unlimited,
}

impl PidsSetting {
    pub(in crate::admin::resource_controls) fn finite(self) -> Option<u32> {
        match self {
            Self::Count(count) => Some(count),
            Self::Default(_) => None,
        }
    }
    pub(in crate::admin::resource_controls) fn compose(self) -> Option<String> {
        match self {
            Self::Count(count) => Some(count.to_string()),
            Self::Default(PidsDefault::Inherited) => None,
            Self::Default(PidsDefault::Zero) => Some("0".into()),
            Self::Default(PidsDefault::Unlimited) => Some("-1".into()),
        }
    }
}

fn explicit<'de, D: Deserializer<'de>>(input: D) -> Result<Option<u32>, D::Error> {
    Option::deserialize(input)
}
impl CurrentLimits {
    pub(in crate::admin::resource_controls) fn validate(&self) -> Result<(), ApiError> {
        if let Some(cpu) = self.cpu_millicores {
            super::bounded(cpu, 1, 256_000, "cpu_millicores")?;
        }
        if let Some(pids) = self.pids_limit.finite() {
            super::bounded(pids, 16, 1_048_576, "pids_limit")?;
        }
        super::bounded(self.memory_mib, 64, 1_048_576, "memory_mib")?;
        super::bounded(self.shm_mib, 1, self.memory_mib, "shm_mib")
    }
}
impl From<&Limits> for CurrentLimits {
    fn from(value: &Limits) -> Self {
        Self {
            cpu_millicores: Some(value.cpu_millicores),
            memory_mib: value.memory_mib,
            pids_limit: PidsSetting::Count(value.pids_limit),
            shm_mib: value.shm_mib,
        }
    }
}
impl PartialEq<Limits> for CurrentLimits {
    fn eq(&self, value: &Limits) -> bool {
        self == &Self::from(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn explicitly_unbounded_is_not_missing_cpu_evidence() {
        let mut wire = serde_json::json!({"cpu_millicores":null,"memory_mib":16_384,"pids_limit":"zero","shm_mib":4096});
        let observed = serde_json::from_value::<CurrentLimits>(wire.clone()).unwrap();
        assert_eq!(observed.cpu_millicores, None);
        assert!(observed.validate().is_ok());
        wire.as_object_mut().unwrap().remove("cpu_millicores");
        assert!(serde_json::from_value::<CurrentLimits>(wire).is_err());
    }
}
