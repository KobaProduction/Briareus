use super::WayLaneAccounts;
use briareus_provider_accounts::{AccountAdapter, AccountProbe, ProbeAuth};
#[test]
fn waylane_checks_only_the_admin_api_key() {
    let owner = WayLaneAccounts;
    assert_eq!(
        owner.probe("waylane_api_key").unwrap(),
        AccountProbe {
            path: "/api/admin",
            auth: ProbeAuth::Header("X-Api-Key")
        }
    );
    assert!(owner.probe("github_token").is_none());
}
