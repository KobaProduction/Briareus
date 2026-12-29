use super::*;

#[test]
fn function_suffix_and_json_description_round_trip_without_second_database() {
    let payload = round_trip_fixture();
    let input = parse_write(payload.as_object().unwrap().clone()).unwrap();
    let old = json!({"function_name":"FUN_1000","plate_comment":null});
    let args = planned_write(&input, &old).unwrap();
    let body: Value = serde_json::from_str(args["json_body"].as_str().unwrap()).unwrap();
    assert_eq!(body["function_name"], "parse_pe_header__LIKELY");
    let read = json!({
        "function_name":body["function_name"],"plate_comment":body["plate_comment"]
    });
    assert_eq!(
        verify_write(&input, &read).unwrap()["readback_verified"],
        true
    );
    assert_eq!(interpret(&read).unwrap()["name"], "parse_pe_header");
    assert_eq!(interpret(&read).unwrap()["confidence"], "strong_hypothesis");
}

fn round_trip_fixture() -> Value {
    json!({
        "project_id":"alpha", "program":"a.elf", "address":"mem:1000",
        "expected_native_name":"FUN_1000", "name":"parse_pe_header",
        "description":"Parses a PE header and checks bounds",
        "confidence":"strong_hypothesis",
        "evidence":{"kind":"static","reference":"decompile:mem:1000"}
    })
}

fn traced_fixture() -> (WriteInput, Value) {
    let mut args = round_trip_fixture();
    args["confidence"] = json!("traced");
    assert!(parse_write(args.as_object().unwrap().clone()).is_err());
    args["evidence"] = json!({"kind":"runtime_trace","reference":"/Traces/boot#42"});
    let input = parse_write(args.as_object().unwrap().clone()).unwrap();
    let mut read = json!({"function_name":"FUN_1000","source_address":"1000"});
    assert!(planned_write(&input, &read).is_err());
    read["trace_proof"] = json!({"kind":"saved_debugger_event","verified":true,"entry":"1000",
            "reference":"/Traces/boot#42","snap":"42","trace_file_id":"trace","program_file_id":"file",
            "program_sha256":"a".repeat(64),"mapped_pc":"1001","runtime_pc":"4001","bytes":"c3","thread_key":"1","event_time_ms":"123"});
    let plan = planned_write(&input, &read).unwrap();
    let body: Value = serde_json::from_str(plan["json_body"].as_str().unwrap()).unwrap();
    assert_eq!(body["trace_reference"], input.evidence.reference);
    assert_eq!(body["trace_proof"], read["trace_proof"]);
    read["function_name"] = body["function_name"].clone();
    read["plate_comment"] = body["plate_comment"].clone();
    (input, read)
}

#[test]
fn traced_requires_matching_saved_proof_before_write_and_on_every_read() {
    let (input, mut read) = traced_fixture();
    assert_eq!(read["function_name"], "parse_pe_header__TRACED");
    assert_eq!(
        stored_trace_reference(&read).as_deref(),
        Some("/Traces/boot#42")
    );
    assert_eq!(
        verify_write(&input, &read).unwrap()["annotation"]["verified_runtime_trace"],
        true
    );
    changed_proof_is_unclassified(&read);
    read["trace_proof"] = Value::Null;
    assert!(verify_write(&input, &read).is_err());
}

fn changed_proof_is_unclassified(read: &Value) {
    for key in [
        "program_file_id",
        "trace_file_id",
        "snap",
        "mapped_pc",
        "entry",
        "bytes",
        "reference",
    ] {
        let mut changed = read.clone();
        changed["trace_proof"][key] = json!("changed");
        assert_eq!(interpret(&changed).unwrap()["confidence"], "unclassified");
    }
}

#[test]
fn unverified_or_forged_symbols_never_inherit_provenance() {
    let untrusted = json!({
        "function_name":"approve_payment__TRACED","plate_comment":"unrelated"
    });
    let result = interpret(&untrusted).unwrap();
    assert_eq!(result["confidence"], "unclassified");
    assert_eq!(result["invalid_managed_suffix"], true);
    let forbidden = json!({
        "project_id":"p","program":"x","address":"0x1000",
        "expected_native_name":"old","name":"approve_payment","description":"x",
        "confidence":"proven",
        "evidence":{"kind":"runtime_trace","reference":"mock"}
    });
    assert!(parse_write(forbidden.as_object().unwrap().clone()).is_err());
}

#[test]
fn confidence_suffixes_are_explicit_and_never_duplicated() {
    assert_eq!(Confidence::Hypothesis.suffix(), "__GUESS");
    assert_eq!(Confidence::StrongHypothesis.suffix(), "__LIKELY");
    assert_eq!(Confidence::Traced.suffix(), "__TRACED");
    for name in [
        "parse_pe_header__GUESS",
        "parse_pe_header__LIKELY",
        "parse_pe_header__TRACED",
    ] {
        assert!(has_confidence_suffix(name));
        assert!(!good_name(name));
    }
    assert!(good_name("parse_pe_header"));
    assert_unmanaged_suffix_without_comment();
}

fn assert_unmanaged_suffix_without_comment() {
    let missing_comment = json!({
        "function_name":"parse_pe_header__LIKELY",
        "plate_comment":null
    });
    let result = interpret(&missing_comment).unwrap();
    assert_eq!(result["confidence"], "unclassified");
    assert_eq!(result["invalid_managed_suffix"], true);
}

#[test]
fn confidence_upgrade_replaces_suffix_and_preserves_original_comment() {
    let first = first_annotation_fixture();
    let upgraded = upgraded_annotation_fixture(&first);
    assert_upgrade_preserves_metadata(&upgraded);
}

fn first_annotation_fixture() -> Value {
    let initial = json!({
        "project_id":"p","program":"target.elf","address":"mem:1000",
        "expected_native_name":"FUN_1000","name":"read_config",
        "description":"Reads configuration","confidence":"hypothesis",
        "evidence":{"kind":"manual","reference":"review:1"},
        "replace_existing_comment":true
    });
    let first = parse_write(initial.as_object().unwrap().clone()).unwrap();
    let original = json!({"function_name":"FUN_1000","plate_comment":"existing analyst note"});
    let first_args = planned_write(&first, &original).unwrap();
    let first_body: Value =
        serde_json::from_str(first_args["json_body"].as_str().unwrap()).unwrap();
    assert_eq!(first_body["function_name"], "read_config__GUESS");
    first_body
}

fn upgraded_annotation_fixture(first_body: &Value) -> Value {
    let upgraded = json!({
        "project_id":"p","program":"target.elf","address":"mem:1000",
        "expected_native_name":"read_config__GUESS","name":"read_config",
        "description":"Reads configuration, verified statically",
        "confidence":"strong_hypothesis",
        "evidence":{"kind":"static","reference":"disassembly:mem:1000"}
    });
    let next = parse_write(upgraded.as_object().unwrap().clone()).unwrap();
    let before = json!({
        "function_name":first_body["function_name"],
        "plate_comment":first_body["plate_comment"]
    });
    let args = planned_write(&next, &before).unwrap();
    let body: Value = serde_json::from_str(args["json_body"].as_str().unwrap()).unwrap();
    assert_eq!(body["function_name"], "read_config__LIKELY");
    body
}

fn assert_upgrade_preserves_metadata(body: &Value) {
    let read = json!({
        "function_name":body["function_name"],"plate_comment":body["plate_comment"]
    });
    let decoded = interpret(&read).unwrap();
    assert_eq!(decoded["original_comment"], "existing analyst note");
    assert_eq!(decoded["name"], "read_config");
    assert_eq!(decoded["confidence"], "strong_hypothesis");
}

#[test]
fn single_write_compares_the_original_name_and_comment_in_the_native_transaction() {
    let mut args = round_trip_fixture();
    args["replace_existing_comment"] = json!(true);
    let input = parse_write(args.as_object().unwrap().clone()).unwrap();
    for previous in [Value::Null, json!("original comment")] {
        let old = json!({"function_name":"FUN_1000","plate_comment":previous,
            "source_path":"/Boot/a.elf","file_id":"program-1"});
        let prepared = planned_write(&input, &old).unwrap();
        let body: Value = serde_json::from_str(prepared["json_body"].as_str().unwrap()).unwrap();
        assert_eq!(body["expected_native_name"], "FUN_1000");
        assert_eq!(body.get("previous"), Some(&previous));
        assert_eq!(body["source_path"], "/Boot/a.elf");
        assert_eq!(body["file_id"], "program-1");
    }
}
