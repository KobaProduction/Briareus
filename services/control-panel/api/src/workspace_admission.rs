//! Node-local reservations for empty workspaces. This module owns only bounded
//! UUID metadata in SQL. It has no provider, program, path, process or network API.
mod schema;
mod store;
#[cfg(test)]
mod tests;
pub use schema::WorkspaceDatabase;
pub(crate) use schema::open as open_owner_db;
pub(crate) use store::WorkspaceStore;

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

const DEFAULT_COUNT: u8 = 2;
const MIN_COUNT: u8 = 1;
const MAX_COUNT: u8 = 10;
const MAX_STATE_BYTES: usize = 1024;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pool {
    desired_count: u8,
    #[serde(deserialize_with = "unique_leases")]
    leases: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct WorkspaceCounts {
    desired_count: u8,
    active_count: u8,
    available_count: u8,
    min_count: u8,
    max_count: u8,
}

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub(crate) enum WorkspaceError {
    #[error("workspace capacity must be between 1 and 10")]
    Invalid,
    #[error("workspace capacity already changed; reload before saving")]
    Stale,
    #[error("workspace capacity cannot be lowered below active reservations")]
    Occupied,
    #[error("workspace capacity is full")]
    Full,
    #[error("provide one canonical UUIDv4 as Idempotency-Key")]
    InvalidReservation,
    #[error("empty workspace reservation not found")]
    Unknown,
    #[error("workspace capacity service unavailable")]
    Unavailable,
}

impl Default for Pool {
    fn default() -> Self {
        Self {
            desired_count: DEFAULT_COUNT,
            leases: BTreeSet::new(),
        }
    }
}

fn unique_leases<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeSet<String>, D::Error> {
    let rows = Vec::<String>::deserialize(d)?;
    let count = rows.len();
    let leases: BTreeSet<_> = rows.into_iter().collect();
    if leases.len() != count {
        return Err(serde::de::Error::custom("duplicate lease"));
    }
    Ok(leases)
}

fn valid_count(n: u8) -> bool {
    (MIN_COUNT..=MAX_COUNT).contains(&n)
}

fn valid_lease(id: &str) -> bool {
    Uuid::parse_str(id).is_ok_and(|value| value.get_version_num() == 4 && value.to_string() == id)
}

impl Pool {
    fn read(value: &str) -> Result<Self, WorkspaceError> {
        if value.len() > MAX_STATE_BYTES {
            return Err(WorkspaceError::Unavailable);
        }
        let pool: Self = serde_json::from_str(value).map_err(|_| WorkspaceError::Unavailable)?;
        if !valid_count(pool.desired_count)
            || pool.leases.len() > usize::from(pool.desired_count)
            || pool.leases.iter().any(|id| !valid_lease(id))
        {
            return Err(WorkspaceError::Unavailable);
        }
        Ok(pool)
    }

    fn counts(&self) -> WorkspaceCounts {
        let active_count = u8::try_from(self.leases.len()).expect("validated workspace count");
        WorkspaceCounts {
            desired_count: self.desired_count,
            active_count,
            available_count: self.desired_count - active_count,
            min_count: MIN_COUNT,
            max_count: MAX_COUNT,
        }
    }

    fn set_capacity(&mut self, desired: u8, expected: u8) -> Result<(), WorkspaceError> {
        if !valid_count(desired) || !valid_count(expected) {
            return Err(WorkspaceError::Invalid);
        }
        if desired == self.desired_count {
            return Ok(());
        }
        if expected != self.desired_count {
            return Err(WorkspaceError::Stale);
        }
        if usize::from(desired) < self.leases.len() {
            return Err(WorkspaceError::Occupied);
        }
        self.desired_count = desired;
        Ok(())
    }

    fn reserve(&mut self, id: Uuid) -> Result<(), WorkspaceError> {
        if id.get_version_num() != 4 {
            return Err(WorkspaceError::InvalidReservation);
        }
        let key = id.to_string();
        if self.leases.contains(&key) {
            return Ok(());
        }
        if self.leases.len() >= usize::from(self.desired_count) {
            return Err(WorkspaceError::Full);
        }
        self.leases.insert(key);
        Ok(())
    }

    fn release(&mut self, id: Uuid) -> Result<(), WorkspaceError> {
        if self.leases.remove(&id.to_string()) {
            Ok(())
        } else {
            Err(WorkspaceError::Unknown)
        }
    }
}
