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
