use super::profiles;
use briareus_provider_accounts::{AccountAdapter, AccountProbe, AccountPublic, ProbeAuth};
use serde_json::Value;

#[derive(Debug)]
pub struct WayLaneAccounts;
impl AccountAdapter for WayLaneAccounts {
    fn migrations(&self) -> &'static [&'static str] {
        &[profiles::CREATE_POLICY]
    }
    fn schema_probe(&self) -> Option<&'static str> {
        Some(
            "SELECT account_id,account_revision,revision,encrypted_payload FROM waylane_account_policy LIMIT 0",
        )
    }
    fn provider(&self) -> &'static str {
        "waylane"
    }
    fn probe(&self, auth: &str) -> Option<AccountProbe> {
        (auth == "waylane_api_key").then_some(AccountProbe {
            path: "/api/admin",
            auth: ProbeAuth::Header("X-Api-Key"),
        })
    }
    fn accepts(&self, account: &AccountPublic) -> bool {
        account.provider == self.provider()
            && account.verify_tls
            && account
                .external_id
                .as_deref()
                .is_none_or(|id| uuid::Uuid::parse_str(id).is_ok())
    }
    fn verified(&self, _: &AccountPublic, data: &Value) -> bool {
        data["id"].as_u64().is_some_and(|id| id > 0) && data["role"].is_object()
    }
}
