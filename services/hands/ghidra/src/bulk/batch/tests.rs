use super::*;

fn work() -> Work {
    work_of_size(2)
}

fn work_of_size(count: usize) -> Work {
    let items: Vec<_> = (0..count)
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
        {"index":0,"function_name":"FUN_1000","source_address":"1000","attempted":false,"applied":false,"completed":false},
        {"index":1,"function_name":"FUN_1001","source_address":"1001","attempted":false,"applied":false,"completed":false}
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
    saved["attempted"] = json!(true);
    saved["completed"] = json!(false);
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
    applied["attempted"] = json!(true);
    applied["completed"] = json!(false);
    let response = json!({"file_id":"first","items":[applied]});
    batch.readback(&response, &plan[..1]).unwrap();
    assert_eq!(batch.results[0]["status"], "applied");
    let changed = json!({"file_id":"first","saved":true,"completed":true,"save_attempted":true,
        "verified":[{"index":0,"function_name":"changed"}]});
    batch.verify_final(&changed).unwrap();
    assert_eq!(batch.results[0]["status"], "conflict");
    assert!(batch.results[0].get("readback_verified").is_none());
}

#[test]
fn native_slices_are_fenced_by_receipts_even_when_verified_annotations_changed() {
    let mut w = work();
    let mut reply = prior();
    reply["items"][0]["applied"] = json!(true);
    reply["items"][0]["attempted"] = json!(true);
    let plan = w.preflight(&reply).unwrap();
    assert_eq!(w.results[0]["status"], "conflict");
    assert_eq!(w.envelope(&plan, true)["expected_applied"], json!([0]));
    let row = json!({"index":1,"committed":true,"applied":true,"attempted":true,
        "completed":false,"reason":"readback unavailable"});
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

fn interrupted_rows() -> Vec<Value> {
    let mut rows: Vec<_> = (0..17)
        .map(|i| {
            json!({
                "index":i,"function_name":format!("FUN_100{i}"),"source_address":format!("100{i}"),
                "attempted":i<16,"applied":i>0&&i<16,"completed":false
            })
        })
        .collect();
    rows[0]["reason"] = json!("Previously rejected annotation");
    rows[0]["plate_comment"] = json!("New note by another analyst");
    rows
}

#[test]
fn retry_after_conflict_and_interrupted_first_slice_keeps_the_other_edit() {
    let mut resumed = work_of_size(17);
    resumed.valid.get_mut(&0).unwrap().replace_existing_comment = true;
    let reply = json!({"file_id":"first","completed":false,"items":interrupted_rows()});
    let plan = resumed.preflight(&reply).unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0]["index"], 16);
    assert_eq!(resumed.results[0]["status"], "rejected");
    let body = resumed.envelope(&plan, true);
    assert_eq!(
        body["expected_attempted"],
        json!((0..16).collect::<Vec<_>>())
    );
    assert_eq!(body["expected_applied"], json!((1..16).collect::<Vec<_>>()));
}

#[test]
fn contradictory_or_incomplete_receipts_never_confirm_save() {
    let success = json!({"saved":true,"completed":true,"save_attempted":true});
    assert!(receipt::finish(&success, false).is_ok());
    assert!(receipt::finish(&success, true).is_err());
    for (field, bad) in [
        ("completed", json!(false)),
        ("saved", json!(false)),
        ("save_attempted", Value::Null),
        ("save_error", json!("failed")),
        ("errors", json!(["partial"])),
        ("error", json!("failed")),
    ] {
        let mut reply = success.clone();
        reply[field] = bad;
        assert!(receipt::finish(&reply, false).is_err(), "{field}");
    }
}

#[test]
fn failed_save_and_saved_replay_have_distinct_receipts() {
    let failed = json!({"saved":false,"completed":false,"save_attempted":true,"save_error":"disk"});
    assert!(receipt::finish(&failed, false).is_ok());
    let replay = json!({"saved":true,"completed":true,"save_attempted":false});
    assert!(receipt::finish(&replay, true).is_ok());
    assert!(receipt::finish(&replay, false).is_err());
}

#[test]
fn ambiguous_attempt_is_never_replanned() {
    let mut reply = prior();
    reply["items"][0]["attempted"] = json!(true);
    assert!(work().preflight(&reply).is_err());
    reply["items"][0]["attempted"] = Value::Null;
    assert!(work().preflight(&reply).is_err());
    reply["items"][0]["attempted"] = json!(false);
    reply["items"][0]["applied"] = json!(true);
    assert!(work().preflight(&reply).is_err());
}

#[test]
fn traced_slice_passes_exact_proof_for_transactional_compare() {
    let mut batch = work();
    let input = batch.valid.get_mut(&0).unwrap();
    input.confidence = confidence::Confidence::Traced;
    input.evidence.reference = "/Traces/T#42".into();
    input.evidence.kind = confidence::EvidenceKind::RuntimeTrace;
    let mut row = prior()["items"][0].clone();
    row["trace_proof"] = json!({"kind":"saved_debugger_event","verified":true,"entry":"1000",
        "reference":"/Traces/T#42","snap":"42","trace_file_id":"trace","program_file_id":"first",
        "program_sha256":"a".repeat(64),"mapped_pc":"1000","runtime_pc":"4000","bytes":"c3",
        "thread_key":"1","event_time_ms":"123"});
    let item = plan(0, input, &row).unwrap();
    assert_eq!(item["trace_reference"], "/Traces/T#42");
    assert_eq!(item["trace_proof"], row["trace_proof"]);
}
