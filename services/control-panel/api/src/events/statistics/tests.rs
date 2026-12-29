use super::*;
use crate::events::Events;

const PROJECT: &str = "ghp_0123456789abcdef01234567";

#[test]
fn statistics_validates_and_projects_only_owner_hints() {
    let encode = |v: serde_json::Value| serde_json::to_vec(&v).unwrap();
    let hint = json!({"project_id":PROJECT,"full":false,"paths":["/Boot/u.elf"]});
    let event = decode(&encode(hint.clone())).unwrap();
    assert_eq!(event.topic, "management.events");
    assert_eq!(event.kind, "analysis.statistics.changed");
    assert_eq!(event.data["paths"], hint["paths"]);
    assert_eq!(event.data["project_id"], PROJECT);
    assert_eq!(event.data["available"], true);
    assert!(
        decode(br#"{"full":true}"#)
            .unwrap()
            .data
            .get("project_id")
            .is_none()
    );
    let mut sensitive = hint;
    sensitive["comment"] = json!("must not be carried by a browser event");
    assert!(decode(&encode(sensitive)).is_none());
}

#[test]
fn statistics_rejects_path_traversal_oversized_and_unscoped_events() {
    for paths in [
        json!([]),
        json!(vec!["/foo"; 65]),
        json!(["/Boot/../target"]),
        json!(["/Boot//target"]),
        json!(["/Boot\n/name"]),
        json!(["relative"]),
        json!([format!("/{}", "x".repeat(512))]),
    ] {
        let event = json!({"project_id":PROJECT,"paths":paths,"full":false});
        assert!(decode(&serde_json::to_vec(&event).unwrap()).is_none());
    }
    assert!(decode(br#"{"paths":["/a"],"full":false}"#).is_none());
    assert!(decode(br#"{"project_id":"name","full":true}"#).is_none());
    assert!(decode(&vec![0; 65537]).is_none());
}

#[tokio::test]
async fn statistics_reconciles_on_attach_without_overwriting_other_snapshots() {
    let bus = Events::local();
    bus.publish(TOPIC, "account.created", json!({})).await;
    let mut rx = bus.subscribe();
    for online in [true, false, true] {
        bus.statistics_status(online);
        bus.statistics_status(online);
        let change = rx.try_recv().unwrap();
        assert_eq!(change.data["available"], online);
        assert!(rx.try_recv().is_err());
        assert_eq!(bus.statistics_online(), online);
        if online {
            assert_eq!(change.data["full"], true);
        } else {
            assert_eq!(change.kind, "analysis.statistics.unavailable");
        }
    }
    assert_eq!(bus.snapshot(TOPIC).await.unwrap().kind, "account.created");
}
