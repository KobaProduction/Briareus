use crate::accounts::{Profiles, WaylaneRuntimePolicy};
use crate::panel::Result;
use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};
use briareus_provider_accounts::ProviderAccountStore;
use std::future::Future;

/// Policy and credential resolution must use the same authoritative owner.
pub trait WayLaneDirectory: AccountDirectory {
    fn profile(
        &self,
        account: &ResolvedAccount,
    ) -> impl Future<Output = Result<WaylaneRuntimePolicy>> + Send;
}

impl WayLaneDirectory for ProviderAccountStore {
    async fn profile(&self, account: &ResolvedAccount) -> Result<WaylaneRuntimePolicy> {
        Profiles(self)
            .waylane_runtime(account)
            .await
            .map_err(|_| HandError::Runtime("WayLane account or policy unavailable"))
    }
}

#[cfg(test)]
#[path = "../tests/units/policy.rs"]
mod tests;
