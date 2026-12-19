use serde::{Deserialize, Serialize};
mod current;
pub use current::{CurrentLimits, PidsDefault, PidsSetting};

use super::super::ApiError;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub cpu_millicores: u32,
    pub memory_mib: u32,
    pub pids_limit: u32,
    pub shm_mib: u32,
}

impl Limits {
    pub(super) fn validate(&self) -> Result<(), ApiError> {
        bounded(self.cpu_millicores, 1, 256_000, "cpu_millicores")?;
        bounded(self.memory_mib, 64, 1_048_576, "memory_mib")?;
        bounded(self.pids_limit, 16, 1_048_576, "pids_limit")?;
        bounded(self.shm_mib, 1, self.memory_mib, "shm_mib")
    }
}

fn bounded(value: u32, min: u32, max: u32, field: &str) -> Result<(), ApiError> {
    (min..=max)
        .contains(&value)
        .then_some(())
        .ok_or_else(|| ApiError::validation(field))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    pub(super) expected_revision: i32,
    pub(super) limits: Limits,
}

impl Update {
    pub(super) fn next_revision(&self) -> Result<i32, ApiError> {
        self.limits.validate()?;
        if self.expected_revision < 0 {
            return Err(ApiError::validation("expected_revision"));
        }
        self.expected_revision
            .checked_add(1)
            .ok_or_else(|| ApiError::conflict("revision exhausted"))
    }
}
