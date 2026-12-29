use super::*;

fn work() -> Work {
    let items: Vec<_> = (0..2)
        .map(|i| {
            json!({
                "address":format!("100{i}"),"expected_native_name":format!("FUN_100{i}"),
                "name":format!("fixture_{i}"),"description":"Fixture function",
                "confidence":"hypothesis","evidence":{"kind":"manual","reference":"test"}
            })
        })
        .collect();
    let args = json!({"program":"/test","file_id":"first",
        "request_id":"1477b551-a09f-46a1-a025-c68c2c8418a7","items":items});
    Work::new("test", args.as_object().unwrap().clone()).unwrap()
}

fn prior() -> Value {
    json!({"file_id":"first","completed":false,"items":[
        {"index":0,"function_name":"FUN_1000","source_address":"1000"},
        {"index":1,"function_name":"FUN_1001","source_address":"1001"}
    ]})
}

#[test]
fn interrupted_slice_reconciles_verified_indices_only() {
    let mut before = work();
    let planned = before.preflight(&prior()).unwrap();
    let mut reply = prior();
    let mut saved = planned[0].clone();
    saved["source_address"] = json!("1000");
    saved["applied"] = json!(true);
    reply["items"][0] = saved;
    let mut after = work();
    let resumed = after.preflight(&reply).unwrap();
    assert_eq!(resumed, planned[1..]);
    assert_eq!(after.results[0]["status"], "already_applied");
    let failure = after.failure(protocol());
    let partial = after.finish("test", &failure);
    assert_eq!(partial["items"][0]["saved"], false);
    assert_eq!(partial["items"][1]["status"], "unknown");
}

#[test]
fn reject_changed_identity_unmanaged_notes_and_invalid_order() {
    let mut changed = prior();
    changed["file_id"] = json!("new");
    assert!(work().preflight(&changed).is_err());
    let mut reversed = prior();
    reversed["items"].as_array_mut().unwrap().reverse();
    assert!(work().preflight(&reversed).is_err());
    let mut prior = prior();
    prior["items"][0]["plate_comment"] = json!("analyst note");
    let mut batch = work();
    assert_eq!(batch.preflight(&prior).unwrap().len(), 1);
    assert_eq!(batch.results[0]["status"], "rejected");
}

#[test]
fn final_readback_can_invalidate_an_earlier_success() {
    let mut batch = work();
    let plan = batch.preflight(&prior()).unwrap();
    let mut applied = plan[0].clone();
    applied["applied"] = json!(true);
    let response = json!({"file_id":"first","items":[applied]});
    batch.readback(&response, &plan[..1]).unwrap();
    assert_eq!(batch.results[0]["status"], "applied");
    let changed = json!({"file_id":"first","verified":[{"index":0,"function_name":"changed"}]});
    batch.verify_final(&changed).unwrap();
    assert_eq!(batch.results[0]["status"], "conflict");
    assert!(batch.results[0].get("readback_verified").is_none());
}

#[test]
fn native_slices_are_fenced_by_receipts_even_when_verified_annotations_changed() {
    let mut w = work();
    let mut reply = prior();
    reply["items"][0]["applied"] = json!(true);
    let plan = w.preflight(&reply).unwrap();
    assert_eq!(w.results[0]["status"], "conflict");
    assert_eq!(w.envelope(&plan, true)["expected_applied"], json!([0]));
    let row = json!({"index":1,"committed":true,"reason":"readback unavailable"});
    w.readback(&json!({"file_id":"first","items":[row]}), &plan)
        .unwrap();
    assert_eq!(w.envelope(&[], true)["expected_applied"], json!([0, 1]));
}

#[test]
fn completed_rejection_never_writes_even_when_name_matches_afterwards() {
    let mut w = work();
    let mut reply = prior();
    reply["completed"] = json!(true);
    for row in reply["items"].as_array_mut().unwrap() {
        row["completed"] = json!(true);
    }
    assert!(w.preflight(&reply).unwrap().is_empty());
    assert!(w.results.iter().all(|r| r["status"] == "rejected"));
}
