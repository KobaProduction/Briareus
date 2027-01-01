use super::*;
use crate::events::Events;

const PROJECT: &str = "ghp_0123456789abcdef01234567";

#[test]
fn statistics_tasks_are_scoped_and_validate_phase_and_generation() {
    let task = json!({"kind":"statistics_task","project_id":PROJECT,
        "task_id":uuid::Uuid::new_v4().to_string(), "revision":1, "processed":3,
        "session_generation":uuid::Uuid::new_v4().to_string(),"state":"waiting"});
    let event = decode(&serde_json::to_vec(&task).unwrap()).unwrap();
    assert_eq!(event.kind, "analysis.statistics.task");
    assert_eq!(event.data["state"], "waiting");
    assert_eq!(event.data["processed"], 3);
    let mut progress = task.clone();
    progress["functions_scanned"] = json!(24561);
    progress["total_modules"] = json!(119);
    let event = decode(&serde_json::to_vec(&progress).unwrap()).unwrap();
    assert_eq!(event.data["functions_scanned"], 24561);
    assert_eq!(event.data["total_modules"], 119);
    assert_bad_task_fields(task);
}
fn assert_bad_task_fields(task: serde_json::Value) {
    for (field, invalid) in [
        ("state", json!("unknown")),
        ("revision", json!(0)),
        ("functions_scanned", json!(-1)),
        ("total_modules", json!("invalid")),
        ("project_id", json!("project")),
        ("session_generation", json!("other")),
        ("task_id", json!("secret")),
        ("notes", json!("private")),
    ] {
        let mut bad = task.clone();
        bad[field] = invalid;
        assert!(decode(&serde_json::to_vec(&bad).unwrap()).is_none());
    }
}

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

#[test]
fn owner_signals_are_scoped_and_never_forward_extra_fields() {
    for (kind, expected) in [
        ("jobs", "analysis.jobs.changed"),
        ("contents", "analysis.project.contents"),
    ] {
        let payload = json!({"kind":kind,"project_id":PROJECT});
        let event = decode(&serde_json::to_vec(&payload).unwrap()).unwrap();
        assert_eq!(event.kind, expected);
        assert_eq!(event.data, json!({"project_id":PROJECT}));
    }
    assert!(decode(br#"{"kind":"overview"}"#).is_some());
    for bad in [
        json!({"kind":"overview","project_id":PROJECT}),
        json!({"kind":"jobs"}),
        json!({"kind":"contents","project_id":"unknown"}),
        json!({"kind":"jobs","project_id":PROJECT,"comment":"secret"}),
    ] {
        assert!(decode(&serde_json::to_vec(&bad).unwrap()).is_none());
    }
}

fn check_change(online: bool, change: &Envelope) {
    assert_eq!(change.data["available"], online);
    if online {
        assert_eq!(change.data["full"], true);
    } else {
        assert_eq!(change.kind, "analysis.statistics.unavailable");
    }
}

#[tokio::test]
async fn statistics_reconciles_on_attach_without_overwriting_other_snapshots() {
    let bus = Events::local();
    bus.publish(TOPIC, "account.created", json!({})).await;
    let mut rx = bus.subscribe();
    for online in [true, false, true] {
        bus.statistics_status(online);
        bus.statistics_status(online);
        check_change(online, &rx.try_recv().unwrap());
        if online {
            for kind in ["analysis.project.contents", "analysis.jobs.changed"] {
                let event = rx.try_recv().unwrap();
                assert_eq!(event.kind, kind);
                assert_eq!(event.data["full"], true);
            }
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(bus.statistics_online(), online);
    }
    assert_eq!(bus.snapshot(TOPIC).await.unwrap().kind, "account.created");
}
