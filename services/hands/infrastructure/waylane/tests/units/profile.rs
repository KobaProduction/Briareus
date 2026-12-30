use super::profile::{ResolvePolicy, WaylaneRuntimePolicy};
use briareus_provider_accounts::ProviderAccountError as Error;
use briareus_waylane_contracts::WaylanePolicyUpdate;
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
