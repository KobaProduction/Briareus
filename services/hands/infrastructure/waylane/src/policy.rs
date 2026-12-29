use crate::panel::Result;
use briareus_hand_core::{AccountDirectory, HandError, ResolvedAccount};
use briareus_provider_accounts::{ProviderAccountStore, WaylaneRuntimePolicy};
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
        self.waylane_runtime(account)
            .await
            .map_err(|_| HandError::Runtime("WayLane account or policy unavailable"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_subscription_and_device_are_required() {
        let item = serde_json::json!({"subscription_uuid":"one","feed_origin":"https://feed.example.test","hwid":"private","user_agent":"test","allow_registration":true});
        let p: WaylaneRuntimePolicy = serde_json::from_value(
            serde_json::json!({"revision":1,"updated_at":"revision","nodes":{},"test":item,"devices":{"mobile":item}}),
        )
        .unwrap();
        assert!(p.device(None, Some("one")).is_some());
        assert!(p.device(Some("mobile"), Some("one")).is_some());
        assert!(p.device(Some("unknown"), Some("one")).is_none());
        assert!(p.device(None, Some("another")).is_none());
    }
}
