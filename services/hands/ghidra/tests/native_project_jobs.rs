use axum::{
    Json, Router,
    extract::{Query, State},
    routing::{get, post},
};
use briareus_ghidra::{
    engine::Engine, jobs::Jobs, project_analysis::ProjectAnalysisJob, projects::ProjectPool,
    transfer::Transfers,
};
use serde_json::{Value, json};
use sha2::Digest;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tempfile::TempDir;
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

#[derive(Default)]
struct Model {
    active: bool,
    opened: Option<String>,
    analyzed: BTreeMap<String, bool>,
    saved: BTreeMap<String, bool>,
    analyze_calls: Vec<String>,
    save_calls: usize,
    close_calls: usize,
    fail_save: bool,
    fail_open: bool,
    fail_analysis: bool,
    block_analysis: bool,
    malformed_analysis: bool,
    readonly: bool,
    decompile_calls: usize,
    structured: bool,
    parallel_checks: usize,
    batches: usize,
    decompile_failure: bool,
    identity_revision: u64,
    recovery_calls: usize,
    recovery_bounded_first: bool,
    recovery_stalled: bool,
    malformed_decompile: bool,
    target_open: Option<String>,
    guid_overlap: bool,
    incomplete_guid_inventory: bool,
    inventory_reads: usize,
    guid_links: BTreeMap<(String, String), u64>,
    guid_readbacks: usize,
    block_second_decompile: bool,
    service_links: BTreeMap<(String, String), u64>,
    service_readbacks: usize,
    firmware_stage_calls: usize,
    firmware_cleanup_calls: usize,
    firmware_import_calls: usize,
    firmware_match_calls: usize,
    firmware_bind_calls: usize,
    firmware_bound: BTreeMap<String, bool>,
    firmware_bad_match: bool,
    firmware_missing_mapping: bool,
    firmware_repair_supported: bool,
    firmware_false_repair: bool,
    firmware_repair_stale_analysis: bool,
    firmware_stage: Value,
    firmware_content: Vec<u8>,
    firmware_files: BTreeMap<String, String>,
    firmware_fail_first: bool,
    firmware_unknown_first: bool,
    firmware_block_first: bool,
    firmware_identity_mismatch: bool,
    auto_uefi: bool,
    typing_calls: Vec<(String, bool)>,
    typed: BTreeMap<String, bool>,
    typing_unresolved_first: bool,
    typing_unknown_first: bool,
    typing_readback_mismatch: bool,
    guid_discovery_calls: Vec<(String, bool)>,
    table_calls: Vec<(String, bool)>,
    table_applied: BTreeMap<String, bool>,
    guid_discovered: BTreeMap<String, bool>,
    guid_discovery_blocked_first: bool,
    guid_discovery_mismatch: bool,
}
#[derive(Default)]
struct Fixture {
    model: Mutex<Model>,
    started: Notify,
    release: Notify,
    decompile_started: Notify,
    decompile_release: Notify,
}
fn file(path: &str, read_only: bool) -> Value {
    json!({"name":path.rsplit('/').next().unwrap(),"path":path,"content_type":"Program","version":1,"is_read_only":read_only})
}
fn guid_identity(path: &str) -> Value {
    json!({"path":path,"source_sha256":"a".repeat(64),"domain_file_id":path,
        "language":"x86:LE:64:default","image_base":"00100000","image_base_space":"ram"})
}
fn guid_digest(count: u64) -> String {
    if count == 0 {
        "b".repeat(64)
    } else {
        "a".repeat(64)
    }
}
async fn fixture_get_project_info(State(s): State<Arc<Fixture>>) -> Json<Value> {
    Json(json!({"has_project":s.model.lock().await.active,"project_name":"sample"}))
}

async fn fixture_list_projects() -> Json<Value> {
    Json(json!([{"name":"sample","path":"/projects/sample.gpr"}]))
}

async fn fixture_close_project(State(s): State<Arc<Fixture>>) -> Json<Value> {
    let mut m = s.model.lock().await;
    assert!(m.opened.is_none());
    m.active = false;
    Json(json!({"success":true}))
}

async fn fixture_save_all(State(s): State<Arc<Fixture>>) -> Json<Value> {
    let m = s.model.lock().await;
    assert!(m.opened.is_none());
    Json(json!({"success":true,"saved_count":0,"errors":[]}))
}

async fn fixture_open_project(State(s): State<Arc<Fixture>>) -> Json<Value> {
    s.model.lock().await.active = true;
    Json(json!({"success":true,"project":"sample"}))
}

fn firmware_directory_listing(model: &Model, folder: &str) -> Value {
    let prefix = format!("{folder}/");
    let mut folders = std::collections::BTreeSet::new();
    let mut files = Vec::new();
    for path in model.firmware_files.keys() {
        if let Some(relative) = path.strip_prefix(&prefix) {
            if let Some((child, _)) = relative.split_once('/') {
                folders.insert(child);
            } else {
                files.push(file(path, false));
            }
        }
    }
    json!({"current_folder":folder,"folders":folders,"files":files})
}

fn project_directory_listing(model: &Model, folder: &str) -> Value {
    if folder.starts_with("/firmware/") || folder.starts_with("/legacy") {
        return firmware_directory_listing(model, folder);
    }
    if folder == "/" {
        return json!({"current_folder":"/","folders":["nested"],"files":[
            file("/a.elf", false),{"name":"note","path":"/note","content_type":"Text"}]});
    }
    json!({"current_folder":"/nested","folders":[],"files":[
        file("/nested/b.elf", model.readonly)]})
}

async fn fixture_list_project_files(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let model = s.model.lock().await;
    Json(project_directory_listing(&model, &q["folder"]))
}

async fn fixture_artifact_stage_begin(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let mut m = s.model.lock().await;
    m.firmware_stage_calls += 1;
    m.firmware_stage = args.clone();
    m.firmware_content.clear();
    Json(
        json!({"stage_id":"aaaaaaaa-1111-2222-3333-444444444444","chunk_bytes":1024,
                "next_offset":0,"expected_size":args["size_bytes"]}),
    )
}

async fn fixture_artifact_stage_write(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let mut m = s.model.lock().await;
    assert_eq!(args["offset"], m.firmware_content.len());
    m.firmware_content.extend(
        STANDARD
            .decode(args["data_base64"].as_str().unwrap())
            .unwrap(),
    );
    Json(json!({"stage_id":args["stage_id"],"next_offset":m.firmware_content.len()}))
}

async fn fixture_artifact_stage_finish(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let m = s.model.lock().await;
    let digest = format!("{:x}", sha2::Sha256::digest(&m.firmware_content));
    assert_eq!(m.firmware_stage["sha256"], digest);
    Json(
        json!({"stage_id":args["stage_id"],"sha256":digest,"next_offset":m.firmware_content.len(),
                "committed":true,"path":"/artifacts/stage/input.fd"}),
    )
}

async fn fixture_artifact_stage_cancel(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    s.model.lock().await.firmware_cleanup_calls += 1;
    Json(json!({"stage_id":args["stage_id"],"cancelled":true}))
}

async fn fixture_inventory_firmware_container(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let m = s.model.lock().await;
    assert_eq!(args["sha256"], m.firmware_stage["sha256"]);
    assert_eq!(args["file_path"], "/artifacts/stage/input.fd");
    Json(
        json!({"success":true,"filesystem_type":"fv","container_sha256":args["sha256"],
            "native_traversal_complete":true,"corpus_complete":false,"section_count":3,"sections":[
            {"path":"/ffs/a.pe","sha256":"a".repeat(64),"size_bytes":10,"kind":"native_executable_section_candidate","section_type":"PE32 Image Section"},
            {"path":"/ffs/b.te","sha256":"b".repeat(64),"size_bytes":10,"kind":"native_executable_section_candidate","section_type":if m.firmware_repair_supported {"PE32 Image Section"}else{"TE Image Section"}},
            {"path":"/ffs/depex","sha256":"c".repeat(64),"size_bytes":2,"kind":"dispatch_expression","section_type":"DXE Dependency Section"}
        ]}),
    )
}

async fn fixture_match_firmware_existing(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let mut m = s.model.lock().await;
    m.firmware_match_calls += 1;
    assert_eq!(args["folder"], "/legacy");
    assert_eq!(args["sha256"], m.firmware_stage["sha256"]);
    Json(
        json!({"success":true,"complete":true,"container_sha256":args["sha256"],"count":2,"matches":[
            {"section_path":"/ffs/a.pe","section_sha256":"a".repeat(64),"path":"/legacy/a.elf",
             "domain_file_id":"/legacy/a.elf","language":"x86:LE:64:default","native_mapping_verified":true},
            {"section_path":"/ffs/b.te","section_sha256":"b".repeat(64),
             "path":if m.firmware_bad_match {"/other/b.elf"}else{"/legacy/b.elf"},
             "domain_file_id":"/legacy/b.elf","language":"x86:LE:64:default","native_mapping_verified":!m.firmware_missing_mapping}
        ]}),
    )
}

#[derive(Clone, Copy)]
struct BoundSection {
    changed: bool,
    repaired: bool,
}

fn repair_existing_mapping(model: &mut Model, args: &Value, path: &str) -> bool {
    if path != "/legacy/b.elf"
        || !model.firmware_missing_mapping
        || args["repair_compact_pe_mappings"] != true
        || !model.firmware_repair_supported
    {
        return false;
    }
    model.firmware_missing_mapping = false;
    if !model.firmware_repair_stale_analysis {
        model.saved.insert(path.into(), false);
    }
    true
}

fn binding_response(model: &Model, args: &Value, path: &str, state: BoundSection) -> Value {
    json!({"success":true,"verified":true,"corpus_complete":false,"path":path,
        "source_sha256":args["section_sha256"],"domain_file_id":path,
        "language":"x86:LE:64:default","reused":true,"existing_binding":true,
        "provenance_changed":state.changed,"native_inventory_reused":true,
        "native_mapping_verified":!model.firmware_missing_mapping || path=="/legacy/a.elf",
        "mapping_repaired":state.repaired || model.firmware_false_repair,
        "mapping_repair_reason":if model.firmware_missing_mapping && path=="/legacy/b.elf"
            && args["repair_compact_pe_mappings"]==true {
            Some("unsupported compact layout")
        } else {None}})
}

fn bind_existing_section(model: &mut Model, args: &Value) -> Value {
    model.firmware_bind_calls += 1;
    let path = args["program_path"].as_str().unwrap();
    assert_eq!(args["domain_file_id"], path);
    assert_eq!(
        model.firmware_files.get(path).unwrap(),
        args["section_sha256"].as_str().unwrap()
    );
    let changed = model.firmware_bound.insert(path.into(), true).is_none();
    let repaired = repair_existing_mapping(model, args, path);
    binding_response(model, args, path, BoundSection { changed, repaired })
}

async fn fixture_bind_firmware_existing_section(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    Json(bind_existing_section(&mut *s.model.lock().await, &args))
}

fn imported_section_path(args: &Value) -> String {
    let digest = args["sha256"].as_str().unwrap();
    let key = format!(
        "{:x}",
        sha2::Sha256::digest(args["section_path"].as_str().unwrap().as_bytes())
    );
    format!(
        "/firmware/{}/{}/{}/module-{}",
        &digest[..32],
        &digest[32..],
        &key[..32],
        &key[32..]
    )
}

fn import_section_failure(model: &Model, first: bool) -> Option<Value> {
    if first && model.firmware_unknown_first {
        return Some(json!("incomplete response"));
    }
    if first && model.firmware_fail_first {
        return Some(json!({"error":"confirmed loader rejection"}));
    }
    None
}

fn verify_firmware_stage_source(model: &Model, args: &Value) {
    assert_eq!(args["file_path"], "/artifacts/stage/input.fd");
    assert_eq!(args["sha256"], model.firmware_stage["sha256"]);
}

fn accept_firmware_section(model: &mut Model, args: &Value) -> (Value, bool) {
    verify_firmware_stage_source(model, args);
    model.firmware_import_calls += 1;
    let first = args["section_path"] == "/ffs/a.pe";
    if let Some(failure) = import_section_failure(model, first) {
        return (failure, false);
    }
    let path = imported_section_path(args);
    let sha = args["section_sha256"].as_str().unwrap().to_owned();
    let reused = model
        .firmware_files
        .insert(path.clone(), sha.clone())
        .is_some();
    (
        json!({"success":true,"verified":true,"corpus_complete":false,"path":path,
        "source_sha256":sha,"domain_file_id":path,"language":"x86:LE:64:default",
        "reused":reused}),
        first && model.firmware_block_first,
    )
}

async fn fixture_import_firmware_section(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let (response, block) = accept_firmware_section(&mut *s.model.lock().await, &args);
    if block {
        s.started.notify_one();
        s.release.notified().await;
    }
    Json(response)
}

async fn fixture_list_open_programs(State(s): State<Arc<Fixture>>) -> Json<Value> {
    let m = s.model.lock().await;
    let programs: Vec<_> = m
        .opened
        .iter()
        .chain(m.target_open.iter())
        .map(|p| json!({"path":p,"name":"internal.elf"}))
        .collect();
    Json(json!({"programs":programs}))
}

async fn fixture_open_program(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let mut m = s.model.lock().await;
    let path = &q["path"];
    assert_eq!(q["auto_analyze"], "false");
    if m.opened.is_some() {
        assert!(m.target_open.is_none());
        m.target_open = Some(path.clone());
        return Json(json!({"success":true,"path":path,"name":"internal.elf"}));
    }
    if m.fail_open && path == "/a.elf" {
        return Json(json!({"error":"fixture failed to open"}));
    }
    m.opened = Some(path.clone());
    let saved = m.saved.get(path).copied().unwrap_or(false);
    m.analyzed.insert(path.clone(), saved);
    Json(json!({"success":true,"path":path,"name":"internal.elf"}))
}

async fn fixture_analysis_status(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    assert_eq!(q["program"], "internal.elf");
    let m = s.model.lock().await;
    let analyzed = m.analyzed[m.opened.as_ref().unwrap()];
    Json(
        json!({"name":"internal.elf","analyzed":analyzed,"analyzing":false,"function_count":if analyzed{3}else{0}}),
    )
}

fn attempt_analysis(model: &mut Model) -> Result<bool, Value> {
    let path = model.opened.clone().unwrap();
    model.analyze_calls.push(path.clone());
    if model.fail_analysis && path == "/a.elf" {
        return Err(json!({"error":"fixture analysis rejected"}));
    }
    model.analyzed.insert(path, true);
    Ok(model.block_analysis)
}

async fn fixture_run_analysis(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    assert_eq!(q["program"], "internal.elf");
    let block = match attempt_analysis(&mut *s.model.lock().await) {
        Ok(block) => block,
        Err(error) => return Json(error),
    };
    s.started.notify_one();
    if block {
        s.release.notified().await;
    }
    let mut model = s.model.lock().await;
    if model.malformed_analysis {
        return Json(json!("incomplete response"));
    }
    if model.auto_uefi {
        let path = model.opened.clone().unwrap();
        let typing = firmware_type_receipt(&mut model, &path, false);
        let tables = propagate_table_type(&mut model, &path, false);
        let guids = firmware_guid_receipt(&mut model, &path, false);
        return Json(json!({"success":true,"program":"internal.elf",
            "firmware":{"typing":typing,"tables":tables,"guids":guids,"complete":true}}));
    }
    Json(json!({"success":true,"program":"internal.elf"}))
}

fn program_info(model: &Model) -> Value {
    let path = model.opened.as_ref().unwrap();
    let digest = model
        .firmware_files
        .get(path)
        .cloned()
        .unwrap_or_else(|| "a".repeat(64));
    let domain_id = if model.firmware_identity_mismatch && model.firmware_files.contains_key(path) {
        "wrong-native-id"
    } else {
        path.as_str()
    };
    json!({"name":"internal.elf","path":path,"source_sha256":digest,
        "domain_file_id":domain_id,"domain_file_version":1,
        "domain_file_last_modified_ms":100+model.identity_revision,
        "language":"x86:LE:64:default","compiler":"gcc","image_base":"00100000",
        "function_count":3,"engine_build":"fixture:12.1.3:20261205-000000"})
}

async fn fixture_get_current_program_info(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    assert_eq!(q["program"], "internal.elf");
    Json(program_info(&*s.model.lock().await))
}

async fn fixture_list_functions_enhanced(Query(q): Query<BTreeMap<String, String>>) -> Json<Value> {
    assert_eq!(q["program"], "internal.elf");
    assert_eq!(q["offset"], "0");
    assert_eq!(q["limit"], "256");
    Json(
        json!({"functions":[{"name":"first","address":"0010"},{"name":"second","address":"0020"},
                {"name":"third","address":"0030","address_full":"code:0030"}],"offset":0,"limit":256,"count":3}),
    )
}

struct DecompilePlan {
    name: &'static str,
    address: &'static str,
    blocked: bool,
    malformed: bool,
    failed: bool,
}

fn plan_decompile(model: &mut Model, selector: &str) -> DecompilePlan {
    model.decompile_calls += 1;
    let (name, address) = match selector {
        "0x0010" => ("first", "0010"),
        "0x0020" => ("second", "0020"),
        "code:0030" => ("third", "0030"),
        other => panic!("Unexpected selector {other}"),
    };
    DecompilePlan {
        name,
        address,
        blocked: model.block_second_decompile && name == "second",
        malformed: model.malformed_decompile && name == "second",
        failed: model.decompile_failure && name == "second",
    }
}

fn decompile_response(plan: &DecompilePlan) -> Value {
    if plan.malformed {
        return json!("incomplete response");
    }
    if plan.failed {
        return json!({"error":"fixture decompile failed"});
    }
    json!({"name":plan.name,"address":plan.address,
        "decompiled":format!("int {}(void) {{ return 42; }}",plan.name)})
}

async fn fixture_schema(State(s): State<Arc<Fixture>>) -> Json<Value> {
    let mut params = vec![json!({"name":"functions","type":"string","source":"query"})];
    if s.model.lock().await.structured {
        params.push(json!({"name":"structured","type":"boolean","source":"query"}));
    }
    let mut tools = vec![json!({"path":"/decompile_function","method":"GET","params":params})];
    if s.model.lock().await.structured {
        tools.push(json!({"path":"/verify_firmware_evidence","method":"GET",
            "params":[{"name":"program","type":"string","source":"query"}]}));
    }
    Json(json!({"tools":tools}))
}

async fn fixture_bulk(s: &Fixture, refs: &str) -> Json<Value> {
    let mut model = s.model.lock().await;
    assert!(model.structured);
    model.batches += 1;
    let mut rows = json!({});
    for selector in refs.split(',').rev() {
        let plan = plan_decompile(&mut model, selector);
        rows[selector] = if plan.failed {
            json!("Error: Decompilation failed")
        } else {
            decompile_response(&plan)
        };
    }
    Json(rows)
}

async fn fixture_decompile_function(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    assert_eq!(q["program"], "internal.elf");
    if let Some(refs) = q.get("functions") {
        assert_eq!(q["structured"], "true");
        assert_eq!(refs, "0x0010,0x0020,code:0030");
        return fixture_bulk(&s, refs).await;
    }
    let plan = plan_decompile(&mut *s.model.lock().await, &q["address"]);
    if plan.blocked {
        s.decompile_started.notify_one();
        s.decompile_release.notified().await;
    }
    Json(decompile_response(&plan))
}

fn confirmed_typing_receipt(model: &mut Model, path: &str, verify: bool) -> Value {
    let changed = !verify && !model.typed.get(path).copied().unwrap_or(false);
    if !verify {
        model.typed.insert(path.into(), true);
    }
    let mismatch = verify && model.typing_readback_mismatch;
    json!({"success":true,"program":"internal.elf","path":path,
        "verify_only":verify,"complete":true,"changed":changed,
        "state":if verify {"verified"} else if changed {"applied"} else {"already_typed"},
        "signature_sha256":if mismatch {"b".repeat(64)} else {"a".repeat(64)},
        "entry_abi_verified":true,"service_call_abi_verified":false,
        "evidence":{"phase":"PEI"}})
}

fn firmware_type_receipt(model: &mut Model, path: &str, verify: bool) -> Value {
    model.typing_calls.push((path.into(), verify));
    if !verify && path == "/a.elf" && model.typing_unknown_first {
        return json!("incomplete response");
    }
    if path == "/a.elf" && model.typing_unresolved_first {
        return json!({"success":true,"program":"internal.elf","path":path,
            "verify_only":verify,"complete":false,"changed":false,
            "state":"unresolved","reason":"protected signature"});
    }
    confirmed_typing_receipt(model, path, verify)
}

async fn fixture_apply_firmware_uefi_types(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let mut model = s.model.lock().await;
    let path = &q["program"];
    assert_eq!(model.opened.as_ref(), Some(path));
    assert!(model.analyzed.get(path).copied().unwrap_or(false));
    Json(firmware_type_receipt(
        &mut model,
        path,
        args["verify_only"].as_bool().unwrap(),
    ))
}

fn propagate_table_type(model: &mut Model, path: &str, verify: bool) -> Value {
    model.table_calls.push((path.into(), verify));
    let created = u64::from(!verify && !model.table_applied.get(path).copied().unwrap_or(false));
    if !verify {
        model.table_applied.insert(path.into(), true);
    }
    json!({"success":true,"program":"internal.elf","path":path,"verify_only":verify,
        "complete":true,"changed":created>0,"candidate_count":1,"typed_count":1,
        "blocked_count":0,"eligible_count":0,"created_count":created,
        "evidence_sha256":"a".repeat(64),"evidence_kind":"native_entry_ssa_table_pointer",
        "runtime_verified":false,"samples":[]})
}

async fn fixture_propagate_firmware_table_types(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let mut model = s.model.lock().await;
    let path = &q["program"];
    assert_eq!(model.opened.as_ref(), Some(path));
    assert_eq!(model.typed.get(path), Some(&true));
    Json(propagate_table_type(
        &mut model,
        path,
        args["verify_only"].as_bool().unwrap(),
    ))
}

fn firmware_guid_receipt(model: &mut Model, path: &str, verify: bool) -> Value {
    model.guid_discovery_calls.push((path.into(), verify));
    let created = !verify && !model.guid_discovered.get(path).copied().unwrap_or(false);
    if !verify {
        model.guid_discovered.insert(path.into(), true);
    }
    let blocked = u64::from(model.guid_discovery_blocked_first && path == "/a.elf");
    let mismatch = verify && model.guid_discovery_mismatch;
    json!({"success":true,"program":"internal.elf","path":path,
        "verify_only":verify,"complete":blocked==0,"changed":created,
        "bounded":false,"candidate_count":1+blocked,"typed_count":1,
        "blocked_count":blocked,"eligible_count":0,"created_count":u64::from(created),
        "database_sha256":"a".repeat(64),
        "evidence_sha256":if mismatch {"b".repeat(64)} else {"a".repeat(64)},
        "evidence_kind":"known_guid_bytes_with_native_data_reference",
        "resolved_calls":0,"samples":[]})
}

async fn fixture_parallel_readback(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let mut model = s.model.lock().await;
    let path = &q["program"];
    assert_eq!(model.opened.as_ref(), Some(path));
    model.parallel_checks += 1;
    let typing = firmware_type_receipt(&mut model, path, true);
    let guids = firmware_guid_receipt(&mut model, path, true);
    let tables = propagate_table_type(&mut model, path, true);
    Json(json!({"typing":typing,"guids":guids,"tables":tables}))
}

async fn fixture_discover_firmware_guids(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let mut model = s.model.lock().await;
    let path = &q["program"];
    assert_eq!(model.opened.as_ref(), Some(path));
    assert_eq!(model.typed.get(path), Some(&true));
    Json(firmware_guid_receipt(
        &mut model,
        path,
        args["verify_only"].as_bool().unwrap(),
    ))
}

async fn fixture_recover_direct_call_functions(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    assert_eq!(q["program"], "internal.elf");
    assert_eq!(args["dry_run"], false);
    let mut m = s.model.lock().await;
    m.recovery_calls += 1;
    let first = m.recovery_bounded_first && m.recovery_calls % 2 == 1;
    let bounded = first || m.recovery_stalled;
    let rows = if first {
        json!([{"state":"created","address":"0030","address_full":"code:0030","caller":"0020"}])
    } else {
        json!([])
    };
    Json(
        json!({"success":true,"program":"internal.elf","dry_run":false,"created":if first {1} else {0},"converged":!bounded,
                "bounded":bounded,"evidence_kind":"decoded_direct_call","results":rows}),
    )
}

async fn fixture_recover_evidenced_functions(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    assert_eq!(q["program"], "internal.elf");
    assert_eq!(args["dry_run"], false);
    s.model.lock().await.recovery_calls += 1;
    Json(
        json!({"success":true,"program":"internal.elf","dry_run":false,"created":1,
                "converged":true,"bounded":false,"evidence_kind":"native_function_evidence",
                "results":[{"state":"created","address":"0030","address_full":"code:0030","source":"0020","evidence_kind":"typed_function_pointer"}]}),
    )
}

fn prior_relation_targets<'a>(
    links: &'a BTreeMap<(String, String), u64>,
    path: &str,
) -> Vec<&'a String> {
    links
        .iter()
        .filter(|((source, _), n)| source == path && **n > 0)
        .map(|((_, target), _)| target)
        .collect()
}

async fn fixture_collect_firmware_guid_evidence(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let mut model = s.model.lock().await;
    model.inventory_reads += 1;
    let path = &q["program"];
    assert_eq!(model.opened.as_ref(), Some(path));
    let observations = if model.guid_overlap {
        json!([{"guid":"12345678-1234-1234-1234-123456789abc","evidence_kind":"defined_efi_guid"}])
    } else {
        json!([])
    };
    Json(
        json!({"success":true,"complete":!(model.incomplete_guid_inventory && model.inventory_reads==1),"scope_sha256":q["scope_sha256"],
        "program_identity":guid_identity(path),"observations":observations,
        "evidence_kind":"defined_efi_guid",
        "previous_targets":prior_relation_targets(&model.guid_links, path),
        "previous_service_targets":prior_relation_targets(&model.service_links, path),
        "bound_targets":[]}),
    )
}

async fn fixture_link_firmware_guid_candidates(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let mut m = s.model.lock().await;
    let a = &q["program"];
    let b = &q["target_program"];
    assert_eq!(m.opened.as_ref(), Some(a));
    assert_eq!(m.target_open.as_ref(), Some(b));
    assert_eq!(args["dry_run"], false);
    let count = u64::from(m.guid_overlap);
    let old = m
        .guid_links
        .insert((a.clone(), b.clone()), count)
        .unwrap_or(0);
    Json(
        json!({"success":true,"dry_run":false,"changed":old!=count,"kind":"candidate_guid_match",
                "resolved_calls":0,"scope_sha256":args["scope_sha256"],"source_identity":guid_identity(a),
                "target_identity":guid_identity(b),"relation_count":count,"relation_sha256":guid_digest(count)}),
    )
}

async fn fixture_get_firmware_guid_relations(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let mut m = s.model.lock().await;
    let a = &q["program"];
    let b = &q["target_path"];
    assert_eq!(m.opened.as_ref(), Some(a));
    assert!(m.target_open.is_none());
    let count = m.guid_links[&(a.clone(), b.clone())];
    m.guid_readbacks += 1;
    Json(
        json!({"success":true,"kind":"candidate_guid_match","source_identity":guid_identity(a),
                "target_path":b,"scope_sha256":q["scope_sha256"],"relation_count":count,"relation_sha256":guid_digest(count)}),
    )
}

async fn fixture_analyze_firmware_services(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let m = s.model.lock().await;
    let path = &q["program"];
    assert_eq!(m.opened.as_ref(), Some(path));
    Json(
        json!({"success":true,"dry_run":false,"complete":true,"persisted":true,"changed":false,
                "kind":"typed_static_service_call","scope_sha256":args["scope_sha256"],
                "program_identity":guid_identity(path),"observation_count":1,"evidence_sha256":guid_digest(1)}),
    )
}

async fn fixture_get_firmware_service_evidence(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let m = s.model.lock().await;
    let path = &q["program"];
    assert_eq!(m.opened.as_ref(), Some(path));
    Json(
        json!({"success":true,"scope_sha256":q["scope_sha256"],"program_identity":guid_identity(path),
                "evidence_sha256":q["evidence_sha256"],"records":[{"kind":"typed_static_service_call"}]}),
    )
}

async fn fixture_link_firmware_service_dependencies(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let mut m = s.model.lock().await;
    let a = &q["program"];
    let b = &q["target_program"];
    assert_eq!(m.opened.as_ref(), Some(a));
    assert_eq!(m.target_open.as_ref(), Some(b));
    assert_eq!(args["source_evidence_sha256"], guid_digest(1));
    assert_eq!(args["target_evidence_sha256"], guid_digest(1));
    let count = u64::from((a == "/a.elf" || (m.auto_uefi && a < b)) && m.guid_overlap);
    let old = m
        .service_links
        .insert((a.clone(), b.clone()), count)
        .unwrap_or(0);
    Json(
        json!({"success":true,"dry_run":false,"changed":old!=count,"kind":"static_service_dependency",
                "scope_sha256":args["scope_sha256"],"source_identity":guid_identity(a),"target_identity":guid_identity(b),
                "relation_count":count,"relation_sha256":guid_digest(count),"resolved_calls":0}),
    )
}

async fn fixture_get_firmware_service_dependencies(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let mut m = s.model.lock().await;
    let a = &q["program"];
    let b = &q["target_path"];
    assert_eq!(m.opened.as_ref(), Some(a));
    assert!(m.target_open.is_none());
    let count = m.service_links[&(a.clone(), b.clone())];
    m.service_readbacks += 1;
    Json(
        json!({"success":true,"kind":"static_service_dependency","source_identity":guid_identity(a),
                "target_path":b,"scope_sha256":q["scope_sha256"],"relation_count":count,"relation_sha256":guid_digest(count),"resolved_calls":0}),
    )
}

async fn fixture_save_program(
    State(s): State<Arc<Fixture>>,
    Query(q): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    assert_eq!(q["program"], "internal.elf");
    let mut m = s.model.lock().await;
    m.save_calls += 1;
    if m.fail_save {
        return Json(json!({"error":"fixture save failure"}));
    }
    let p = m.opened.clone().unwrap();
    let a = m.analyzed[&p];
    m.saved.insert(p, a);
    Json(json!({"success":true,"program":"internal.elf"}))
}

async fn fixture_close_program(
    State(s): State<Arc<Fixture>>,
    Json(args): Json<Value>,
) -> Json<Value> {
    let mut m = s.model.lock().await;
    assert_eq!(args["save"], true);
    if m.target_open.as_ref().is_some_and(|p| args["name"] == *p) {
        m.target_open = None;
    } else {
        assert!(m.target_open.is_none());
        assert_eq!(args["name"], m.opened.as_ref().unwrap().as_str());
        m.opened = None;
    }
    m.close_calls += 1;
    Json(json!({"closed_count":1}))
}

fn project_admission_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    router
        .route("/get_project_info", get(fixture_get_project_info))
        .route("/list_projects", get(fixture_list_projects))
        .route("/open_project", post(fixture_open_project))
        .route("/close_project", post(fixture_close_project))
        .route("/save_all_programs", get(fixture_save_all))
        .route("/list_project_files", get(fixture_list_project_files))
}

fn firmware_upload_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    router
        .route("/artifact_stage_begin", post(fixture_artifact_stage_begin))
        .route("/artifact_stage_write", post(fixture_artifact_stage_write))
        .route(
            "/artifact_stage_finish",
            post(fixture_artifact_stage_finish),
        )
        .route(
            "/artifact_stage_cancel",
            post(fixture_artifact_stage_cancel),
        )
}

fn firmware_inventory_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    router
        .route(
            "/inventory_firmware_container",
            post(fixture_inventory_firmware_container),
        )
        .route(
            "/match_firmware_existing",
            post(fixture_match_firmware_existing),
        )
        .route(
            "/bind_firmware_existing_section",
            post(fixture_bind_firmware_existing_section),
        )
        .route(
            "/import_firmware_section",
            post(fixture_import_firmware_section),
        )
}

fn firmware_stage_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    firmware_inventory_routes(firmware_upload_routes(router))
}

fn program_analysis_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    router
        .route("/list_open_programs", get(fixture_list_open_programs))
        .route("/open_program", get(fixture_open_program))
        .route("/analysis_status", get(fixture_analysis_status))
        .route("/run_analysis", post(fixture_run_analysis))
        .route(
            "/get_current_program_info",
            get(fixture_get_current_program_info),
        )
        .route(
            "/list_functions_enhanced",
            get(fixture_list_functions_enhanced),
        )
        .route("/decompile_function", get(fixture_decompile_function))
}

fn firmware_abi_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    router
        .route(
            "/apply_firmware_uefi_types",
            post(fixture_apply_firmware_uefi_types),
        )
        .route(
            "/propagate_firmware_table_types",
            post(fixture_propagate_firmware_table_types),
        )
        .route(
            "/discover_firmware_guids",
            post(fixture_discover_firmware_guids),
        )
}

fn firmware_recovery_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    router
        .route(
            "/recover_direct_call_functions",
            post(fixture_recover_direct_call_functions),
        )
        .route(
            "/recover_evidenced_functions",
            post(fixture_recover_evidenced_functions),
        )
}

fn firmware_typing_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    firmware_recovery_routes(firmware_abi_routes(router))
}

fn guid_evidence_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    router
        .route(
            "/collect_firmware_guid_evidence",
            get(fixture_collect_firmware_guid_evidence),
        )
        .route(
            "/link_firmware_guid_candidates",
            post(fixture_link_firmware_guid_candidates),
        )
        .route(
            "/get_firmware_guid_relations",
            get(fixture_get_firmware_guid_relations),
        )
}

fn service_evidence_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    router
        .route(
            "/analyze_firmware_services",
            post(fixture_analyze_firmware_services),
        )
        .route(
            "/get_firmware_service_evidence",
            get(fixture_get_firmware_service_evidence),
        )
        .route(
            "/link_firmware_service_dependencies",
            post(fixture_link_firmware_service_dependencies),
        )
        .route(
            "/get_firmware_service_dependencies",
            get(fixture_get_firmware_service_dependencies),
        )
}

fn relation_evidence_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    service_evidence_routes(guid_evidence_routes(router))
}

fn program_persistence_routes(router: Router<Arc<Fixture>>) -> Router<Arc<Fixture>> {
    router
        .route("/save_program", get(fixture_save_program))
        .route("/close_program", post(fixture_close_program))
}

fn job_router(state: Arc<Fixture>) -> Router {
    let router = project_admission_routes(Router::new().route("/mcp/schema", get(fixture_schema)));
    let router = router.route("/verify_firmware_evidence", get(fixture_parallel_readback));
    let router = firmware_stage_routes(router);
    let router = program_analysis_routes(router);
    let router = firmware_typing_routes(router);
    let router = relation_evidence_routes(router);
    program_persistence_routes(router).with_state(state)
}

async fn serving_job_pool(
    state: Arc<Fixture>,
) -> (ProjectPool, String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = Engine::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "",
        &[],
    )
    .unwrap();
    let router = job_router(state);
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let pool = ProjectPool::connect(vec![engine]).await.unwrap();
    let projects = pool.list_projects("", "").await.unwrap();
    let id = projects["projects"][0]["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pool.open_project(&id).await.unwrap();
    (pool, id, task)
}

async fn setup(
    model: Model,
) -> (
    TempDir,
    Arc<Fixture>,
    ProjectPool,
    String,
    tokio::task::JoinHandle<()>,
) {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(Fixture {
        model: Mutex::new(model),
        ..Default::default()
    });
    let (pool, id, task) = serving_job_pool(state.clone()).await;
    (dir, state, pool, id, task)
}

fn spec(id: &str, project: &str) -> ProjectAnalysisJob {
    // Unspecified flags intentionally exercise the public serde defaults.
    serde_json::from_value(json!({
        "job_id":id,"project_id":project,"folder":"/",
        "max_programs":512,"timeout_seconds":10
    }))
    .unwrap()
}

async fn terminal(jobs: &Jobs, id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let s = jobs.status(id).unwrap();
            if s["terminal"] == true {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|e| {
        panic!(
            "Job did not reach terminal state: {e}; status={:?}",
            jobs.status(id)
        )
    })
}
fn events(jobs: &Jobs, id: &str) -> Vec<Value> {
    let mut cursor = 0;
    let mut result = String::new();
    loop {
        let read = jobs.read(id, cursor, 65536).unwrap();
        result.push_str(read["output"].as_str().unwrap());
        let next = read["next_cursor"].as_u64().unwrap() as usize;
        if read["eof"] == true || next == cursor {
            break;
        }
        cursor = next;
    }
    result
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}
fn assert_verified_sweep_progress(status: &Value) {
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["total"], 2);
    assert_eq!(status["project_progress"]["verified"], 2);
    assert_eq!(status["project_progress"]["non_program_files"], 1);
}

fn assert_sweep_journal_verified(jobs: &Jobs, dir: &TempDir, id: &str) {
    let list = events(jobs, id);
    assert_eq!(
        list.iter()
            .filter(|v| v["event"] == "program_verified")
            .count(),
        2
    );
    assert_eq!(list.last().unwrap()["event"], "summary");
    let path = dir.path().join("analyzer-jobs").join(format!("{id}.json"));
    let persisted: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(persisted["project_progress"]["verified"], 2);
}

async fn assert_sweep_replay_scope_is_immutable(
    jobs: &Jobs,
    pool: &ProjectPool,
    id: &str,
    project: &str,
) {
    let repeated = jobs
        .start_project_analysis(pool, spec(id, project))
        .await
        .unwrap();
    assert_eq!(repeated["state"], "succeeded");
    let mut changed = spec(id, project);
    changed.folder = "/nested".into();
    assert!(jobs.start_project_analysis(pool, changed).await.is_err());
}

fn assert_sweep_owned_programs_preserved(model: &Model) {
    assert_eq!(model.analyze_calls, ["/a.elf"]);
    assert_eq!(model.close_calls, 4);
    assert_eq!(model.save_calls, 4);
    assert!(model.opened.is_none());
}

// Preserve the same request/terminal ordering for synchronous acceptance
// scenarios; cancelled and blocked jobs retain independent phases.
async fn finished_analysis(jobs: &Jobs, pool: &ProjectPool, args: ProjectAnalysisJob) -> Value {
    let id = args.job_id.clone();
    jobs.start_project_analysis(pool, args).await.unwrap();
    terminal(jobs, &id).await
}

async fn finished_export(
    jobs: &Jobs,
    pool: &ProjectPool,
    args: ProjectAnalysisJob,
    transfer: Transfers,
) -> Value {
    let id = args.job_id.clone();
    jobs.start_project_analysis_with_export(pool, args, Some(transfer))
        .await
        .unwrap();
    terminal(jobs, &id).await
}

#[tokio::test]
async fn project_sweep_preserves_ready_program_and_verifies_durable_reopen() {
    let (dir, state, pool, project, server) = setup(Model {
        saved: BTreeMap::from([("/nested/b.elf".into(), true)]),
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let accepted = jobs
        .start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    assert_eq!(accepted["state"], "accepted");
    assert_verified_sweep_progress(&terminal(&jobs, &id).await);
    assert_sweep_journal_verified(&jobs, &dir, &id);
    assert_sweep_replay_scope_is_immutable(&jobs, &pool, &id, &project).await;
    assert_sweep_owned_programs_preserved(&*state.model.lock().await);
    server.abort();
}

#[tokio::test]
async fn project_sweep_retains_handle_after_save_failure() {
    let (dir, state, pool, project, server) = setup(Model {
        fail_save: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let status = finished_analysis(&jobs, &pool, spec(&id, &project)).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["verified"], 0);
    assert!(status["error"].as_str().unwrap().contains("save failure"));
    let model = state.model.lock().await;
    assert_eq!(model.opened.as_deref(), Some("/a.elf"));
    assert_eq!(model.close_calls, 0);
    assert_eq!(model.analyze_calls, ["/a.elf"]);
    server.abort();
}
async fn await_analysis_dispatch(jobs: &Jobs, id: &str, state: &Fixture) {
    tokio::time::timeout(Duration::from_secs(5), state.started.notified())
        .await
        .unwrap_or_else(|error| {
            panic!(
                "Analysis did not start: {error}; status={}; events={:?}",
                jobs.status(id).unwrap(),
                events(jobs, id),
            )
        });
}

fn assert_cancelled_analysis_preserves_prefix(jobs: &Jobs, id: &str, prefix: &Value) {
    let complete = jobs.read(id, 0, 65536).unwrap();
    assert!(
        complete["output"]
            .as_str()
            .unwrap()
            .starts_with(prefix["output"].as_str().unwrap())
    );
}

fn assert_cancelled_analysis_receipt(status: &Value) {
    assert_eq!(status["state"], "cancelled", "{status}");
    assert_eq!(status["native_termination_confirmed"], true);
    assert_eq!(status["project_progress"]["verified"], 1);
}

async fn request_analysis_cancellation(
    jobs: &Jobs,
    state: &Fixture,
    project: &str,
    id: &str,
) -> Value {
    await_analysis_dispatch(jobs, id, state).await;
    let prefix = jobs.read(id, 0, 65536).unwrap();
    assert_eq!(prefix["eof"], false);
    assert!(jobs.ensure_project_available(project).is_err());
    assert_eq!(jobs.cancel(id).unwrap()["cancel_requested"], true);
    state.release.notify_one();
    prefix
}

async fn check_shutdown_admission(jobs: &Jobs, pool: &ProjectPool, project: &str, id: &str) {
    jobs.begin_shutdown().unwrap();
    jobs.start_project_analysis(pool, spec(id, project))
        .await
        .unwrap();
    let fresh = spec(&Uuid::new_v4().to_string(), project);
    let error = jobs.start_project_analysis(pool, fresh).await.unwrap_err();
    assert!(error.to_string().contains("shutting down"));
}

async fn check_stalled_shutdown(jobs: &Jobs, state: &Fixture, id: &str) {
    let error = jobs
        .drain_for_shutdown(Duration::from_millis(10))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("deadline exceeded"));
    assert_eq!(jobs.status(id).unwrap()["state"], "running");
    assert!(state.model.lock().await.opened.is_some());
    let drain = jobs.drain_for_shutdown(Duration::from_secs(5));
    let release = async {
        tokio::task::yield_now().await;
        state.release.notify_one();
    };
    let (result, ()) = tokio::join!(biased; drain, release);
    result.unwrap();
    assert_cancelled_analysis_receipt(&jobs.status(id).unwrap());
}

#[tokio::test]
async fn shutdown_waits_for_checkpoint_before_session_close_and_restart() {
    let model = Model {
        block_analysis: true,
        ..Default::default()
    };
    let (dir, state, pool, project, server) = setup(model).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    jobs.start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    await_analysis_dispatch(&jobs, &id, &state).await;
    check_shutdown_admission(&jobs, &pool, &project, &id).await;
    check_stalled_shutdown(&jobs, &state, &id).await;
    assert_eq!(pool.shutdown_sessions().await["complete"], true);
    assert!(!state.model.lock().await.active);
    drop(jobs);
    let reopened = Jobs::open(dir.path(), None, false).unwrap();
    reopened.reconcile_restart().unwrap();
    assert_cancelled_analysis_receipt(&reopened.status(&id).unwrap());
    server.abort();
}

#[tokio::test]
async fn cancellation_finishes_current_program_and_keeps_append_only_checkpoint() {
    let (dir, state, pool, project, server) = setup(Model {
        block_analysis: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    jobs.start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    let prefix = request_analysis_cancellation(&jobs, &state, &project, &id).await;
    assert_cancelled_analysis_receipt(&terminal(&jobs, &id).await);
    assert_cancelled_analysis_preserves_prefix(&jobs, &id, &prefix);
    assert_eq!(state.model.lock().await.analyze_calls, ["/a.elf"]);
    server.abort();
}

#[tokio::test]
async fn definite_open_failure_and_readonly_are_counted_not_success() {
    let (dir, state, pool, project, server) = setup(Model {
        fail_open: true,
        readonly: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let status = finished_analysis(&jobs, &pool, spec(&id, &project)).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["failed"], 1);
    assert_eq!(status["project_progress"]["skipped"], 1);
    assert!(state.model.lock().await.analyze_calls.is_empty());
    server.abort();
}
fn assert_confirmed_analysis_failure_journal(jobs: &Jobs, id: &str) {
    let rows = events(jobs, id);
    let failed = rows
        .iter()
        .find(|row| row["event"] == "program_failed")
        .unwrap();
    assert_eq!(failed["path"], "/a.elf");
    assert_eq!(failed["partial_state_saved_verified"], true);
    assert_eq!(failed["analysis_complete"], false);
}

fn assert_confirmed_analysis_failure_state(model: &Model) {
    assert_eq!(model.analyze_calls, ["/a.elf", "/nested/b.elf"]);
    assert!(!model.saved["/a.elf"]);
    assert!(model.saved["/nested/b.elf"]);
    assert!(model.opened.is_none());
}

#[tokio::test]
async fn confirmed_analysis_failure_preserves_partial_state_and_continues() {
    let (dir, state, pool, project, server) = setup(Model {
        fail_analysis: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let status = finished_analysis(&jobs, &pool, spec(&id, &project)).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["failed"], 1);
    assert_eq!(status["project_progress"]["verified"], 1);
    assert_confirmed_analysis_failure_journal(&jobs, &id);
    assert_confirmed_analysis_failure_state(&*state.model.lock().await);
    server.abort();
}

#[tokio::test]
async fn confirmed_analysis_failure_with_failed_save_retains_handle() {
    let (dir, state, pool, project, server) = setup(Model {
        fail_analysis: true,
        fail_save: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let status = finished_analysis(&jobs, &pool, spec(&id, &project)).await;
    assert_eq!(status["state"], "failed", "{status}");
    let model = state.model.lock().await;
    assert_eq!(model.analyze_calls, ["/a.elf"]);
    assert_eq!(model.opened.as_deref(), Some("/a.elf"));
    assert_eq!(model.close_calls, 0);
    server.abort();
}

#[tokio::test]
async fn program_limit_rejects_before_any_open() {
    let (dir, state, pool, project, server) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.max_programs = 1;
    let status = finished_analysis(&jobs, &pool, args).await;
    assert_eq!(status["state"], "failed", "{status}");
    let m = state.model.lock().await;
    assert!(m.opened.is_none() && m.analyze_calls.is_empty() && m.save_calls == 0);
    server.abort();
}

#[tokio::test]
async fn malformed_native_analysis_response_keeps_outcome_unknown() {
    let (dir, state, pool, project, server) = setup(Model {
        malformed_analysis: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let status = finished_analysis(&jobs, &pool, spec(&id, &project)).await;
    assert_eq!(status["state"], "outcome_unknown", "{status}");
    assert_eq!(status["native_termination_confirmed"], false);
    assert_eq!(status["project_progress"]["verified"], 0);
    assert!(jobs.ensure_project_available(&project).is_err());
    let m = state.model.lock().await;
    assert_eq!(m.analyze_calls, ["/a.elf"]);
    assert_eq!(m.close_calls, 0);
    server.abort();
}

async fn assert_timed_out_job_not_replayed(
    jobs: &Jobs,
    pool: &ProjectPool,
    args: ProjectAnalysisJob,
) {
    let id = args.job_id.clone();
    assert_eq!(terminal(jobs, &id).await["state"], "outcome_unknown");
    let again = jobs.start_project_analysis(pool, args).await.unwrap();
    assert_eq!(again["state"], "outcome_unknown");
}

#[tokio::test]
async fn native_analysis_timeout_is_not_replayed() {
    let (dir, state, pool, project, server) = setup(Model {
        block_analysis: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.timeout_seconds = 1;
    jobs.start_project_analysis(&pool, args.clone())
        .await
        .unwrap();
    assert_timed_out_job_not_replayed(&jobs, &pool, args).await;
    assert_eq!(state.model.lock().await.analyze_calls, ["/a.elf"]);
    assert!(jobs.ensure_project_available(&project).is_err());
    state.release.notify_one();
    server.abort();
}

#[tokio::test]
async fn preexisting_open_handle_is_never_closed_by_project_job() {
    let (dir, state, pool, project, server) = setup(Model {
        opened: Some("/user.elf".into()),
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let status = finished_analysis(&jobs, &pool, spec(&id, &project)).await;
    assert_eq!(status["state"], "failed", "{status}");
    let m = state.model.lock().await;
    assert_eq!(m.opened.as_deref(), Some("/user.elf"));
    assert_eq!(m.close_calls, 0);
    assert_eq!(m.save_calls, 0);
    server.abort();
}

fn exports(dir: &TempDir) -> briareus_ghidra::transfer::Transfers {
    let path = dir.path().join("workspace");
    std::fs::create_dir(&path).unwrap();
    briareus_ghidra::transfer::Transfers::new(&path, 1024 * 1024).unwrap()
}

// The same source journal drives immutable C-output verification, reuse,
// corruption rejection and native identity invalidation.
struct CExportCase<'a> {
    dir: &'a TempDir,
    state: &'a Arc<Fixture>,
    pool: &'a ProjectPool,
    project: &'a str,
    jobs: &'a Jobs,
    transfers: &'a Transfers,
}

impl CExportCase<'_> {
    async fn run(&self, args: ProjectAnalysisJob) -> Value {
        let id = args.job_id.clone();
        self.jobs
            .start_project_analysis_with_export(self.pool, args, Some(self.transfers.clone()))
            .await
            .unwrap();
        let status = terminal(self.jobs, &id).await;
        assert_eq!(status["state"], "succeeded", "{status}");
        status
    }

    async fn verify_initial_scope(&self, id: &str) {
        let report = self
            .jobs
            .verify_project_analysis(self.project, id, self.transfers)
            .await
            .unwrap();
        assert_eq!(report["complete_requested_scope"], true, "{report}");
        assert_eq!(report["artifacts_verified"], 2);
        assert_eq!(report["functions_verified"], 6);
        assert_eq!(report["current_native_state_verified"], false);
        assert!(
            self.jobs
                .verify_project_analysis("different-project", id, self.transfers,)
                .await
                .is_err()
        );
    }

    fn verified_artifact(&self, id: &str) -> std::path::PathBuf {
        let list = events(self.jobs, id);
        let manifest = list
            .iter()
            .find(|row| row["event"] == "program_verified")
            .unwrap();
        let artifact = &manifest["export"]["artifact"];
        assert_eq!(artifact["readback_verified"], true);
        let path = self
            .dir
            .path()
            .join("workspace")
            .join(artifact["workspace_path"].as_str().unwrap());
        assert_c_rows(artifact, &std::fs::read(&path).unwrap());
        path
    }

    async fn verify_corrupted_artifact(&self, id: &str) {
        let report = self
            .jobs
            .verify_project_analysis(self.project, id, self.transfers)
            .await
            .unwrap();
        assert_eq!(report["complete_requested_scope"], false);
        assert_eq!(report["complete_c_coverage"], false);
        assert_eq!(report["artifacts_verified"], 1);
        assert_eq!(report["artifacts_unverified"], 1);
    }

    async fn assert_decompile_calls(&self, expected: usize) {
        assert_eq!(self.state.model.lock().await.decompile_calls, expected);
    }
}

fn assert_c_rows(artifact: &Value, bytes: &[u8]) {
    assert_eq!(
        artifact["sha256"],
        format!("{:x}", sha2::Sha256::digest(bytes))
    );
    let rows = std::str::from_utf8(bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        rows.iter().filter(|row| row["event"] == "function").count(),
        3
    );
    assert!(
        rows.iter()
            .any(|row| { row["address"] == "code:0030" && row["status"] == "succeeded" })
    );
}

async fn verify_c_export_reuse(case: &CExportCase<'_>, args: &mut ProjectAnalysisJob) {
    let source = args.job_id.clone();
    args.job_id = Uuid::new_v4().to_string();
    args.resume_from = Some(source);
    let resumed = case.run(args.clone()).await;
    assert_eq!(resumed["project_progress"]["reused"], 2);
    case.assert_decompile_calls(6).await;
}

async fn verify_corrupted_c_export(
    case: &CExportCase<'_>,
    args: &mut ProjectAnalysisJob,
    artifact: &std::path::Path,
) {
    std::fs::write(artifact, b"modified evidence").unwrap();
    case.verify_corrupted_artifact(args.resume_from.as_ref().unwrap())
        .await;
    let third = Uuid::new_v4().to_string();
    args.job_id = third.clone();
    let resumed = case.run(args.clone()).await;
    assert_eq!(resumed["project_progress"]["reused"], 1);
    case.assert_decompile_calls(9).await;
    // The following resume must be pinned to the regenerated source.
    args.resume_from = Some(third);
}

async fn verify_changed_native_identity(case: &CExportCase<'_>, args: &mut ProjectAnalysisJob) {
    case.state.model.lock().await.identity_revision = 1;
    args.job_id = Uuid::new_v4().to_string();
    let resumed = case.run(args.clone()).await;
    assert_eq!(resumed["project_progress"]["reused"], 0);
    case.assert_decompile_calls(15).await;
}

impl CExportCase<'_> {
    async fn assert_artifacts_and_resume(&self, args: &mut ProjectAnalysisJob) {
        let status = self.run(args.clone()).await;
        assert_eq!(status["project_progress"]["export_complete"], 2);
        assert_eq!(status["project_progress"]["functions_succeeded"], 6);
        self.verify_initial_scope(&args.job_id).await;
        let artifact = self.verified_artifact(&args.job_id);
        self.assert_decompile_calls(6).await;
        verify_c_export_reuse(self, args).await;
        verify_corrupted_c_export(self, args, &artifact).await;
        verify_changed_native_identity(self, args).await;
    }
}

#[tokio::test]
async fn project_c_export_has_per_function_records_and_resume_reuses_verified_artifacts() {
    let (dir, state, pool, project, server) = setup(Model::default()).await;
    let transfers = exports(&dir);
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let case = CExportCase {
        dir: &dir,
        state: &state,
        pool: &pool,
        project: &project,
        jobs: &jobs,
        transfers: &transfers,
    };
    let mut args = spec(&Uuid::new_v4().to_string(), &project);
    args.export_c = true;
    case.assert_artifacts_and_resume(&mut args).await;
    server.abort();
}

async fn run_bulk_case(failure: bool, malformed: bool) -> Value {
    let model = Model {
        structured: true,
        decompile_failure: failure,
        malformed_decompile: malformed,
        ..Default::default()
    };
    let (dir, state, pool, project, server) = setup(model).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.export_c = true;
    jobs.start_project_analysis_with_export(&pool, args, Some(exports(&dir)))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(state.model.lock().await.batches, 2);
    server.abort();
    status
}

#[tokio::test]
async fn bulk_export_checks_each_identity_and_keeps_neighbors_of_errors() {
    for (failure, malformed) in [(false, false), (true, false), (false, true)] {
        let status = run_bulk_case(failure, malformed).await;
        if failure || malformed {
            assert_definite_function_failure_receipt(&status);
        } else {
            assert_eq!(
                status["project_progress"]["functions_succeeded"], 6,
                "{status}"
            );
        }
    }
}

fn assert_definite_function_failure_receipt(status: &Value) {
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["verified"], 2);
    assert_eq!(status["project_progress"]["export_incomplete"], 2);
    assert_eq!(status["project_progress"]["functions_succeeded"], 4);
    assert_eq!(status["project_progress"]["functions_failed"], 2);
}

async fn assert_failed_c_coverage(jobs: &Jobs, project: &str, id: &str, transfers: &Transfers) {
    let report = jobs
        .verify_project_analysis(project, id, transfers)
        .await
        .unwrap();
    assert_eq!(report["complete_requested_scope"], false);
    assert_eq!(report["artifacts_verified"], 0);
    assert_eq!(report["artifacts_unverified"], 2);
}

#[tokio::test]
async fn project_c_export_records_definite_function_errors_without_losing_other_results() {
    let (dir, state, pool, project, server) = setup(Model {
        decompile_failure: true,
        ..Default::default()
    })
    .await;
    let transfers = exports(&dir);
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.export_c = true;
    jobs.start_project_analysis_with_export(&pool, args, Some(transfers.clone()))
        .await
        .unwrap();
    assert_definite_function_failure_receipt(&terminal(&jobs, &id).await);
    assert_failed_c_coverage(&jobs, &project, &id, &transfers).await;
    assert_eq!(state.model.lock().await.decompile_calls, 6);
    assert!(state.model.lock().await.opened.is_none());
    server.abort();
}

fn assert_recovery_precedes_verified_save(jobs: &Jobs, id: &str) {
    let rows = events(jobs, id);
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "recovery_started")
            .count(),
        2
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "program_verified"
                && row["direct_call_recovery"]["converged"] == true)
            .count(),
        2
    );
}

#[tokio::test]
async fn project_recovery_runs_before_verified_save_and_export() {
    let (dir, state, pool, project, server) = setup(Model::default()).await;
    let transfers = exports(&dir);
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.export_c = true;
    args.recover_direct_calls = true;
    jobs.start_project_analysis_with_export(&pool, args, Some(transfers))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(state.model.lock().await.recovery_calls, 2);
    assert_eq!(status["project_progress"]["recovery_incomplete"], 0);
    assert_recovery_precedes_verified_save(&jobs, &id);
    server.abort();
}

#[tokio::test]
async fn project_recovery_continues_only_after_confirmed_progress() {
    let (dir, state, pool, project, server) = setup(Model {
        recovery_bounded_first: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.recover_direct_calls = true;
    let status = finished_analysis(&jobs, &pool, args).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(state.model.lock().await.recovery_calls, 4);
    assert_eq!(status["project_progress"]["recovered_functions"], 2);
    assert_eq!(status["project_progress"]["recovery_incomplete"], 0);
    server.abort();
}

#[tokio::test]
async fn project_recovery_stops_when_bounded_pass_makes_no_progress() {
    let (dir, state, pool, project, server) = setup(Model {
        recovery_stalled: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.recover_direct_calls = true;
    let status = finished_analysis(&jobs, &pool, args).await;
    assert_eq!(status["state"], "partial", "{status}");
    assert_eq!(state.model.lock().await.recovery_calls, 2);
    assert_eq!(status["project_progress"]["recovery_incomplete"], 2);
    server.abort();
}

async fn resume_verified_function_rows(
    jobs: &Jobs,
    pool: &ProjectPool,
    transfer: Transfers,
    args: &mut ProjectAnalysisJob,
) -> Value {
    let prior = args.job_id.clone();
    args.job_id = Uuid::new_v4().to_string();
    args.resume_from = Some(prior);
    jobs.start_project_analysis_with_export(pool, args.clone(), Some(transfer))
        .await
        .unwrap();
    terminal(jobs, &args.job_id).await
}

fn assert_partial_function_resume(status: &Value) {
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["functions_reused"], 4);
    assert_eq!(status["project_progress"]["functions_succeeded"], 6);
}

async fn assert_failed_export_then_resume(
    jobs: &Jobs,
    pool: &ProjectPool,
    transfer: Transfers,
    args: &mut ProjectAnalysisJob,
    state: &Fixture,
) {
    let initial = finished_export(jobs, pool, args.clone(), transfer.clone()).await;
    assert_eq!(initial["state"], "failed");
    state.model.lock().await.decompile_failure = false;
    let status = resume_verified_function_rows(jobs, pool, transfer, args).await;
    assert_partial_function_resume(&status);
    assert_eq!(state.model.lock().await.decompile_calls, 8);
}

#[tokio::test]
async fn incomplete_exports_resume_only_verified_successful_rows() {
    let (dir, state, pool, project, server) = setup(Model {
        decompile_failure: true,
        ..Default::default()
    })
    .await;
    let transfers = exports(&dir);
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let first = Uuid::new_v4().to_string();
    let mut args = spec(&first, &project);
    args.export_c = true;
    assert_failed_export_then_resume(&jobs, &pool, transfers, &mut args, &state).await;
    server.abort();
}

fn assert_unknown_export_prefix(jobs: &Jobs, dir: &TempDir, id: &str) {
    let rows = events(jobs, id);
    let event = rows
        .iter()
        .find(|row| row["event"] == "program_export_checkpoint")
        .unwrap();
    let artifact = &event["export"]["artifact"];
    assert_eq!(artifact["coverage"]["succeeded"], 1);
    assert_eq!(artifact["coverage"]["unknown"], 1);
    assert_eq!(artifact["coverage"]["not_attempted"], 1);
    let path = dir
        .path()
        .join("workspace")
        .join(artifact["workspace_path"].as_str().unwrap());
    let hash = format!("{:x}", sha2::Sha256::digest(std::fs::read(path).unwrap()));
    assert_eq!(artifact["sha256"], hash);
}

async fn assert_unknown_export_not_resumable(
    jobs: &Jobs,
    pool: &ProjectPool,
    transfer: Transfers,
    mut args: ProjectAnalysisJob,
    prior: String,
) {
    args.job_id = Uuid::new_v4().to_string();
    args.resume_from = Some(prior);
    assert!(
        jobs.start_project_analysis_with_export(pool, args, Some(transfer))
            .await
            .is_err()
    );
}

async fn assert_unknown_export_quarantined(
    jobs: &Jobs,
    dir: &TempDir,
    pool: &ProjectPool,
    transfer: Transfers,
    args: ProjectAnalysisJob,
) {
    let id = args.job_id.clone();
    let status = terminal(jobs, &id).await;
    assert_eq!(status["state"], "outcome_unknown", "{status}");
    assert_eq!(status["native_termination_confirmed"], false);
    assert_unknown_export_prefix(jobs, dir, &id);
    assert_unknown_export_not_resumable(jobs, pool, transfer, args, id).await;
}

#[tokio::test]
async fn unknown_decompile_preserves_prior_rows_but_rejects_unconfirmed_resume() {
    let (dir, state, pool, project, server) = setup(Model {
        malformed_decompile: true,
        ..Default::default()
    })
    .await;
    let transfers = exports(&dir);
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let first = Uuid::new_v4().to_string();
    let mut args = spec(&first, &project);
    args.export_c = true;
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    assert_unknown_export_quarantined(&jobs, &dir, &pool, transfers, args).await;
    assert_eq!(state.model.lock().await.decompile_calls, 2);
    server.abort();
}

fn selected_recovery_job(id: &str, project: &str) -> ProjectAnalysisJob {
    let mut args = spec(id, project);
    args.program_paths = vec!["/nested/b.elf".into()];
    args.max_programs = 1;
    args.reanalyze = true;
    args.recover_functions = true;
    args
}

fn assert_selected_native_recovery(jobs: &Jobs, id: &str, state: &Model) {
    assert_eq!(state.analyze_calls, vec!["/nested/b.elf"]);
    assert!(
        events(jobs, id)
            .iter()
            .any(|entry| entry["event"] == "program_verified"
                && entry["direct_call_recovery"]["created_entries"][0]["entry"] == "code:0030")
    );
}

#[tokio::test]
async fn selected_path_reanalysis_and_evidenced_entry_readback() {
    let (dir, state, pool, project, server) = setup(Model {
        saved: BTreeMap::from([("/nested/b.elf".into(), true)]),
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let status = finished_analysis(&jobs, &pool, selected_recovery_job(&id, &project)).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["total"], 1);
    assert_eq!(status["project_progress"]["recovered_functions"], 1);
    assert_selected_native_recovery(&jobs, &id, &*state.model.lock().await);
    server.abort();
}

fn assert_candidate_only_closure(jobs: &Jobs, project: &str, id: &str) {
    let closure = jobs
        .firmware_dependency_closure(project, id, &["/a.elf".into()])
        .unwrap();
    assert_eq!(closure["dependency_paths"], json!(["/a.elf"]));
    assert_eq!(closure["guid_candidates_excluded"], 2);
    assert_eq!(closure["semantic_complete"], false);
}

fn assert_candidate_readback_before_export(jobs: &Jobs, id: &str) {
    let rows = events(jobs, id);
    let last_link = rows
        .iter()
        .rposition(|row| row["event"] == "guid_candidate_pair_verified")
        .unwrap();
    let first_export = rows
        .iter()
        .position(|row| row["event"] == "decompile_started")
        .unwrap();
    assert!(last_link < first_export);
}

async fn assert_candidate_refresh_removed_stale_edges(
    jobs: &Jobs,
    pool: &ProjectPool,
    transfer: Transfers,
    args: &mut ProjectAnalysisJob,
) {
    args.job_id = Uuid::new_v4().to_string();
    jobs.start_project_analysis_with_export(pool, args.clone(), Some(transfer))
        .await
        .unwrap();
    let status = terminal(jobs, &args.job_id).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["guid_candidate_pairs"], 2);
    assert_eq!(status["project_progress"]["guid_candidate_relations"], 0);
}

async fn first_verified_guid_candidates(
    jobs: &Jobs,
    pool: &ProjectPool,
    transfer: &Transfers,
    args: &ProjectAnalysisJob,
) {
    jobs.start_project_analysis_with_export(pool, args.clone(), Some(transfer.clone()))
        .await
        .unwrap();
    let status = terminal(jobs, &args.job_id).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["guid_candidate_pairs"], 2);
    assert_eq!(status["project_progress"]["guid_candidate_relations"], 2);
}

async fn assert_guid_candidate_refresh(
    jobs: &Jobs,
    pool: &ProjectPool,
    transfer: Transfers,
    args: &mut ProjectAnalysisJob,
    state: &Fixture,
) {
    state.model.lock().await.guid_overlap = false;
    assert_candidate_refresh_removed_stale_edges(jobs, pool, transfer, args).await;
    let model = state.model.lock().await;
    assert_eq!(model.guid_readbacks, 4);
    assert!(model.opened.is_none() && model.target_open.is_none());
}

#[tokio::test]
async fn incomplete_guid_inventory_continues_reads_but_never_links_partial_graph() {
    let (dir, state, pool, project, _server) = setup(Model {
        guid_overlap: true,
        incomplete_guid_inventory: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.export_c = true;
    args.link_guid_candidates = true;
    let result = finished_export(&jobs, &pool, args, exports(&dir)).await;
    assert_eq!(result["state"], "partial", "{result}");
    assert_eq!(result["project_progress"]["export_complete"], 2);
    assert_eq!(
        result["project_progress"]["guid_candidate_incomplete"],
        true
    );
    let model = state.model.lock().await;
    assert_eq!(model.inventory_reads, 2);
    assert!(model.guid_links.is_empty());
}

#[tokio::test]
async fn candidate_relations_are_verified_before_export_and_stale_pairs_refreshed() {
    let (dir, state, pool, project, server) = setup(Model {
        guid_overlap: true,
        ..Default::default()
    })
    .await;
    let transfers = exports(&dir);
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let first = Uuid::new_v4().to_string();
    let mut args = spec(&first, &project);
    args.export_c = true;
    args.link_guid_candidates = true;
    first_verified_guid_candidates(&jobs, &pool, &transfers, &args).await;
    assert_candidate_only_closure(&jobs, &project, &first);
    assert_candidate_readback_before_export(&jobs, &first);
    assert_guid_candidate_refresh(&jobs, &pool, transfers, &mut args, &state).await;
    server.abort();
}

fn assert_typed_service_closure(jobs: &Jobs, project: &str, id: &str) {
    let closure = jobs
        .firmware_dependency_closure(project, id, &["/a.elf".into()])
        .unwrap();
    assert_eq!(closure["native_import_paths"], json!(["/a.elf"]));
    assert_eq!(
        closure["dependency_paths"],
        json!(["/a.elf", "/nested/b.elf"])
    );
    assert_eq!(
        closure["conditional_service_paths"],
        json!(["/nested/b.elf"])
    );
    assert_eq!(closure["current_native_state_verified"], false);
}

fn assert_service_closure_denials(jobs: &Jobs, project: &str, id: &str) {
    let reverse = jobs
        .firmware_dependency_closure(project, id, &["/nested/b.elf".into()])
        .unwrap();
    assert_eq!(reverse["dependency_paths"], json!(["/nested/b.elf"]));
    assert!(
        jobs.firmware_dependency_closure(project, id, &["/missing.elf".into()],)
            .is_err()
    );
    assert!(
        jobs.firmware_dependency_closure("different-project", id, &["/a.elf".into()],)
            .is_err()
    );
}

fn assert_service_readback_precedes_export(jobs: &Jobs, id: &str) {
    let list = events(jobs, id);
    let linked = list
        .iter()
        .rposition(|e| e["event"] == "service_dependency_pair_verified")
        .unwrap();
    let exported = list
        .iter()
        .position(|e| e["event"] == "decompile_started")
        .unwrap();
    assert!(linked < exported);
}

fn assert_service_dependency_proof(jobs: &Jobs, project: &str, id: &str) {
    assert_typed_service_closure(jobs, project, id);
    assert_service_closure_denials(jobs, project, id);
    assert_service_readback_precedes_export(jobs, id);
}

fn assert_static_service_counts(status: &Value) {
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["static_service_observations"], 2);
    assert_eq!(status["project_progress"]["static_service_dependencies"], 1);
}

fn static_service_job(id: &str, project: &str) -> ProjectAnalysisJob {
    let mut args = spec(id, project);
    args.export_c = true;
    args.link_guid_candidates = true;
    args.link_service_evidence = true;
    args
}

#[tokio::test]
async fn static_service_dependencies_are_independently_verified_before_export() {
    let (dir, state, pool, project, server) = setup(Model {
        guid_overlap: true,
        ..Default::default()
    })
    .await;
    let transfers = exports(&dir);
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let status = finished_export(&jobs, &pool, static_service_job(&id, &project), transfers).await;
    assert_static_service_counts(&status);
    assert_service_dependency_proof(&jobs, &project, &id);
    assert_eq!(state.model.lock().await.service_readbacks, 2);
    server.abort();
}

// Shared fixture for an already-approved relation journal and its frozen
// derived selection; assertions remain attached to their lifecycle phase.
struct ClosureHarness<'a> {
    jobs: &'a Jobs,
    pool: &'a ProjectPool,
    project: &'a str,
    transfers: &'a Transfers,
}

impl<'a> ClosureHarness<'a> {
    fn new(
        jobs: &'a Jobs,
        pool: &'a ProjectPool,
        project: &'a str,
        transfers: &'a Transfers,
    ) -> Self {
        Self {
            jobs,
            pool,
            project,
            transfers,
        }
    }
}

impl ClosureHarness<'_> {
    async fn relation_source(&self) -> String {
        let source = Uuid::new_v4().to_string();
        let mut relation = spec(&source, self.project);
        relation.link_guid_candidates = true;
        relation.link_service_evidence = true;
        self.jobs
            .start_project_analysis(self.pool, relation)
            .await
            .unwrap();
        assert_eq!(terminal(self.jobs, &source).await["state"], "succeeded");
        source
    }

    fn selection(&self, job_id: &str, source: &str) -> ProjectAnalysisJob {
        let mut selected = spec(job_id, self.project);
        selected.dependency_job_id = Some(source.into());
        selected.dependency_roots = vec!["/a.elf".into()];
        selected
    }

    async fn native_only_scope(&self, source: &str) {
        // Explicit native imports alone exclude a conditional PPI consumer.
        let explicit = Uuid::new_v4().to_string();
        let accepted = self
            .jobs
            .start_project_analysis(self.pool, self.selection(&explicit, source))
            .await
            .unwrap();
        assert_eq!(
            accepted["dependency_selection"]["program_paths"],
            json!(["/a.elf"])
        );
        assert_eq!(accepted["dependency_selection"]["source_job_id"], source);
        let status = terminal(self.jobs, &explicit).await;
        assert_eq!(status["state"], "succeeded", "{status}");
        assert_eq!(status["project_progress"]["total"], 1);
        assert_eq!(status["project_progress"]["verified"], 1);
    }

    async fn conditional_scope(&self, source: &str) -> (String, ProjectAnalysisJob) {
        let derived = Uuid::new_v4().to_string();
        let mut selected = self.selection(&derived, source);
        selected.include_conditional_dependencies = true;
        selected.export_c = true;
        let accepted = self
            .jobs
            .start_project_analysis_with_export(
                self.pool,
                selected.clone(),
                Some(self.transfers.clone()),
            )
            .await
            .unwrap();
        assert_conditional_selection(&accepted);
        let finished = terminal(self.jobs, &derived).await;
        assert_eq!(finished["project_progress"]["export_complete"], 2);
        (derived, selected)
    }

    fn discard_relation_journal(&self, source: &str) {
        let digest = self.jobs.status(source).unwrap()["output_sha256"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            self.jobs.discard_output(source, &digest).unwrap()["output_discarded"],
            true
        );
        assert!(
            self.jobs
                .firmware_dependency_closure(self.project, source, &["/a.elf".into()])
                .is_err()
        );
    }

    async fn verify_identical_retry(&self, selected: &ProjectAnalysisJob, derived: &str) {
        let identical = self
            .jobs
            .start_project_analysis_with_export(
                self.pool,
                selected.clone(),
                Some(self.transfers.clone()),
            )
            .await
            .unwrap();
        assert_eq!(identical["job_id"], derived);
        assert_eq!(
            identical["dependency_selection"]["program_paths"],
            json!(["/a.elf", "/nested/b.elf"])
        );
    }

    async fn resume_snapshot(&self, mut selected: ProjectAnalysisJob, derived: &str) -> String {
        let resume = Uuid::new_v4().to_string();
        selected.job_id = resume.clone();
        selected.resume_from = Some(derived.into());
        let accepted = self
            .jobs
            .start_project_analysis_with_export(
                self.pool,
                selected.clone(),
                Some(self.transfers.clone()),
            )
            .await
            .unwrap();
        assert_conditional_selection(&accepted);
        let resumed = terminal(self.jobs, &resume).await;
        assert_eq!(resumed["state"], "succeeded", "{resumed}");
        assert_eq!(resumed["project_progress"]["reused"], 2);
        self.reject_changed_roots(selected).await;
        resume
    }

    async fn reject_changed_roots(&self, mut selected: ProjectAnalysisJob) {
        selected.job_id = Uuid::new_v4().to_string();
        selected.dependency_roots = vec!["/nested/b.elf".into()];
        assert!(
            self.jobs
                .start_project_analysis_with_export(
                    self.pool,
                    selected,
                    Some(self.transfers.clone())
                )
                .await
                .is_err()
        );
    }
}

fn assert_conditional_selection(accepted: &Value) {
    let evidence = &accepted["dependency_selection"];
    assert_eq!(
        evidence["program_paths"],
        json!(["/a.elf", "/nested/b.elf"])
    );
    assert_eq!(evidence["include_conditional_dependencies"], true);
    assert_eq!(evidence["source_scope_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(
        evidence["source_journal_sha256"].as_str().unwrap().len(),
        64
    );
}

fn assert_frozen_selection_persisted(dir: &TempDir, resume: &str, source: &str) {
    let bytes = std::fs::read_to_string(
        dir.path()
            .join("analyzer-jobs")
            .join(format!("{resume}.json")),
    )
    .unwrap();
    let persisted: Value = serde_json::from_str(&bytes).unwrap();
    assert_eq!(
        persisted["dependency_selection"]["program_paths"],
        json!(["/a.elf", "/nested/b.elf"])
    );
    assert_eq!(persisted["dependency_selection"]["source_job_id"], source);
}

fn assert_reopened_frozen_closure(dir: &TempDir, resume: &str) {
    let reopened = Jobs::open(dir.path(), None, false).unwrap();
    assert_eq!(
        reopened.status(resume).unwrap()["dependency_selection"]["program_paths"],
        json!(["/a.elf", "/nested/b.elf"])
    );
}

async fn assert_frozen_selection_reuse(
    harness: &ClosureHarness<'_>,
    selected: ProjectAnalysisJob,
    derived: &str,
    state: &Fixture,
) -> String {
    let calls = state.model.lock().await.decompile_calls;
    harness.verify_identical_retry(&selected, derived).await;
    let resume = harness.resume_snapshot(selected, derived).await;
    assert_eq!(state.model.lock().await.decompile_calls, calls);
    resume
}

async fn verify_frozen_closure_journal(
    harness: &ClosureHarness<'_>,
    source: &str,
    state: &Fixture,
) -> String {
    harness.native_only_scope(source).await;
    let (derived, selected) = harness.conditional_scope(source).await;
    harness.discard_relation_journal(source);
    assert_frozen_selection_reuse(harness, selected, &derived, state).await
}

#[tokio::test]
async fn dependency_closure_is_selected_inside_managed_job_and_frozen_for_resume() {
    let (dir, state, pool, project, server) = setup(Model {
        guid_overlap: true,
        ..Default::default()
    })
    .await;
    let transfers = exports(&dir);
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let harness = ClosureHarness::new(&jobs, &pool, &project, &transfers);
    let source = harness.relation_source().await;
    let resume = verify_frozen_closure_journal(&harness, &source, &state).await;
    assert_frozen_selection_persisted(&dir, &resume, &source);
    server.abort();
    drop(jobs);
    assert_reopened_frozen_closure(&dir, &resume);
}

async fn reject_dependency_selection(
    jobs: &Jobs,
    pool: &ProjectPool,
    candidate: &ProjectAnalysisJob,
) {
    assert!(
        jobs.start_project_analysis(pool, candidate.clone())
            .await
            .is_err()
    );
}

async fn reject_invalid_dependency_scope(
    jobs: &Jobs,
    pool: &ProjectPool,
    candidate: &mut ProjectAnalysisJob,
    project: &str,
) {
    candidate.max_programs = 1;
    reject_dependency_selection(jobs, pool, candidate).await;
    candidate.max_programs = 4;
    candidate.project_id = "unrelated-project".into();
    reject_dependency_selection(jobs, pool, candidate).await;
    candidate.project_id = project.into();
    candidate.dependency_roots = vec!["/missing.elf".into()];
    reject_dependency_selection(jobs, pool, candidate).await;
    candidate.dependency_roots = vec!["/a.elf".into()];
    candidate.folder = "/nested".into();
    reject_dependency_selection(jobs, pool, candidate).await;
    candidate.folder = "/".into();
}

async fn reject_conflicting_dependency_selectors(
    jobs: &Jobs,
    pool: &ProjectPool,
    candidate: &mut ProjectAnalysisJob,
) {
    candidate.program_paths = vec!["/a.elf".into()];
    reject_dependency_selection(jobs, pool, candidate).await;
    candidate.program_paths.clear();
    candidate.dependency_roots.push("/a.elf".into());
    reject_dependency_selection(jobs, pool, candidate).await;
    candidate.dependency_roots = vec!["/a.elf".into()];
    candidate.dependency_job_id = Some(Uuid::new_v4().to_string());
    reject_dependency_selection(jobs, pool, candidate).await;
}

async fn assert_unverified_closure_denied(harness: &ClosureHarness<'_>, source: &str) {
    let mut candidate = harness.selection(&Uuid::new_v4().to_string(), source);
    candidate.include_conditional_dependencies = true;
    reject_invalid_dependency_scope(harness.jobs, harness.pool, &mut candidate, harness.project)
        .await;
    reject_conflicting_dependency_selectors(harness.jobs, harness.pool, &mut candidate).await;
    candidate.dependency_job_id = Some(source.into());
    candidate.firmware_existing_folder = Some("/firmware".into());
    reject_dependency_selection(harness.jobs, harness.pool, &candidate).await;
}

#[tokio::test]
async fn dependency_closure_selection_rejects_unverified_scope_before_dispatch() {
    let (dir, state, pool, project, server) = setup(Model {
        guid_overlap: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let transfers = exports(&dir);
    let harness = ClosureHarness::new(&jobs, &pool, &project, &transfers);
    let source = harness.relation_source().await;
    assert_unverified_closure_denied(&harness, &source).await;
    // Rejected selections never acquire a lease or modify native programs.
    let model = state.model.lock().await;
    assert!(model.opened.is_none() && model.target_open.is_none());
    server.abort();
}

#[cfg(unix)]
struct CrashSnapshot {
    journal: std::path::PathBuf,
    bytes: Vec<u8>,
    artifact: std::path::PathBuf,
    size: usize,
}

#[cfg(unix)]
fn fixture_recovery_supervisor(
    dir: &TempDir,
) -> (briareus_ghidra::supervisor::Supervisor, std::path::PathBuf) {
    use briareus_ghidra::supervisor::Supervisor;
    std::fs::create_dir(dir.path().join("workers")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(dir.path().join("worker-control.fifo"))
            .status()
            .unwrap()
            .success()
    );
    let pid_path = dir.path().join("workers/worker-0.pid");
    std::fs::write(&pid_path, "100\n").unwrap();
    (Supervisor::new(dir.path()).unwrap(), pid_path)
}

#[cfg(unix)]
fn checked_prefix_artifact(dir: &TempDir, prefix: &Value) -> (std::path::PathBuf, usize) {
    assert_eq!(prefix["durable_prefix"], true);
    assert_eq!(prefix["coverage"]["succeeded"], 1);
    let artifact = dir
        .path()
        .join("workspace")
        .join(prefix["workspace_path"].as_str().unwrap());
    let size = prefix["size_bytes"].as_u64().unwrap() as usize;
    let content = std::fs::read(&artifact).unwrap();
    assert_eq!(content.len(), size);
    assert_eq!(
        prefix["sha256"],
        format!("{:x}", sha2::Sha256::digest(&content))
    );
    (artifact, size)
}

#[cfg(unix)]
fn confirmed_crash_snapshot(dir: &TempDir, first: &str) -> CrashSnapshot {
    let journal = dir
        .path()
        .join("analyzer-jobs")
        .join(format!("{first}.json"));
    let bytes = std::fs::read(&journal).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    let (artifact, size) =
        checked_prefix_artifact(dir, &saved["durable_export"]["export"]["artifact"]);
    CrashSnapshot {
        journal,
        bytes,
        artifact,
        size,
    }
}

#[cfg(unix)]
async fn released_journal_lock(
    dir: &TempDir,
    supervisor: &briareus_ghidra::supervisor::Supervisor,
) {
    for _ in 0..50 {
        if let Ok(jobs) = Jobs::open(dir.path(), Some(supervisor.clone()), false) {
            drop(jobs);
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("journal lock was not released");
}

#[cfg(unix)]
fn restore_interrupted_snapshot(snapshot: CrashSnapshot) {
    assert!(std::fs::metadata(&snapshot.artifact).unwrap().len() > snapshot.size as u64);
    std::fs::write(&snapshot.journal, snapshot.bytes).unwrap();
}

#[cfg(unix)]
async fn start_blocked_export(
    jobs: &Jobs,
    pool: &ProjectPool,
    project: &str,
    transfers: &Transfers,
) -> (String, ProjectAnalysisJob) {
    let first = Uuid::new_v4().to_string();
    let mut args = spec(&first, project);
    args.export_c = true;
    args.program_paths = vec!["/a.elf".into()];
    jobs.start_project_analysis_with_export(pool, args.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    (first, args)
}

#[cfg(unix)]
struct CrashResume<'a> {
    jobs: &'a Jobs,
    pool: &'a ProjectPool,
    transfers: &'a Transfers,
    prior: &'a str,
    pid_path: &'a std::path::Path,
}

#[cfg(unix)]
impl<'a> CrashResume<'a> {
    fn new(
        jobs: &'a Jobs,
        pool: &'a ProjectPool,
        transfers: &'a Transfers,
        prior: &'a str,
        pid_path: &'a std::path::Path,
    ) -> Self {
        Self {
            jobs,
            pool,
            transfers,
            prior,
            pid_path,
        }
    }
}

#[cfg(unix)]
impl CrashResume<'_> {
    async fn attempt_before_generation(&self, args: &ProjectAnalysisJob) {
        assert!(
            self.jobs
                .start_project_analysis_with_export(
                    self.pool,
                    args.clone(),
                    Some(self.transfers.clone()),
                )
                .await
                .is_err()
        );
    }

    async fn accepted_after_generation(&self, args: ProjectAnalysisJob) {
        std::fs::write(self.pid_path, "101\n").unwrap();
        self.jobs.reconcile_restart().unwrap();
        let id = args.job_id.clone();
        self.jobs
            .start_project_analysis_with_export(self.pool, args, Some(self.transfers.clone()))
            .await
            .unwrap();
        let status = terminal(self.jobs, &id).await;
        assert_eq!(status["state"], "succeeded", "{status}");
        assert_eq!(status["project_progress"]["functions_reused"], 1);
    }

    async fn verify(self, mut args: ProjectAnalysisJob) {
        args.job_id = Uuid::new_v4().to_string();
        args.resume_from = Some(self.prior.into());
        self.attempt_before_generation(&args).await;
        self.accepted_after_generation(args).await;
    }
}

#[cfg(unix)]
async fn finish_interrupted_original(jobs: &Jobs, state: &Fixture, id: &str) {
    state.model.lock().await.block_second_decompile = false;
    state.decompile_release.notify_one();
    assert_eq!(terminal(jobs, id).await["state"], "succeeded");
}

#[cfg(unix)]
fn assert_ambiguous_snapshot_reopened(jobs: &Jobs, id: &str) {
    let status = jobs.status(id).unwrap();
    assert_eq!(status["state"], "outcome_unknown");
    assert_eq!(status["native_termination_confirmed"], false);
}

#[cfg(unix)]
async fn restore_crashed_journal(
    jobs: Jobs,
    dir: &TempDir,
    supervisor: briareus_ghidra::supervisor::Supervisor,
    snapshot: CrashSnapshot,
) -> Jobs {
    drop(jobs);
    released_journal_lock(dir, &supervisor).await;
    restore_interrupted_snapshot(snapshot);
    Jobs::open(dir.path(), Some(supervisor), false).unwrap()
}

#[cfg(unix)]
async fn await_first_decompile(state: &Fixture) {
    tokio::time::timeout(Duration::from_secs(8), state.decompile_started.notified())
        .await
        .unwrap();
}

#[cfg(unix)]
fn blocked_second_decompile_model() -> Model {
    Model {
        block_second_decompile: true,
        ..Default::default()
    }
}

#[cfg(unix)]
#[tokio::test]
async fn crash_snapshot_resumes_only_durable_prefix_after_generation_proof() {
    let (dir, state, pool, project, server) = setup(blocked_second_decompile_model()).await;
    let transfers = exports(&dir);
    let (supervisor, pid_path) = fixture_recovery_supervisor(&dir);
    let jobs = Jobs::open(dir.path(), Some(supervisor.clone()), false).unwrap();
    let (first, args) = start_blocked_export(&jobs, &pool, &project, &transfers).await;
    await_first_decompile(&state).await;
    let snapshot = confirmed_crash_snapshot(&dir, &first);
    finish_interrupted_original(&jobs, &state, &first).await;
    let reopened = restore_crashed_journal(jobs, &dir, supervisor, snapshot).await;
    assert_ambiguous_snapshot_reopened(&reopened, &first);
    CrashResume::new(&reopened, &pool, &transfers, &first, &pid_path)
        .verify(args)
        .await;
    assert_eq!(state.model.lock().await.decompile_calls, 5);
    server.abort();
}

fn firmware_spec(
    dir: &TempDir,
    id: &str,
    project: &str,
) -> (ProjectAnalysisJob, briareus_ghidra::transfer::Transfers) {
    let source = b"synthetic firmware test input";
    std::fs::write(dir.path().join("input.fd"), source).unwrap();
    let mut args = spec(id, project);
    args.firmware_workspace_path = Some("input.fd".into());
    args.firmware_sha256 = Some(format!("{:x}", sha2::Sha256::digest(source)));
    (
        args,
        briareus_ghidra::transfer::Transfers::new(dir.path(), 1024 * 1024).unwrap(),
    )
}

// A single proven firmware digest and native stage are held through
// UUID deduplication and a distinct-UUID idempotency check.
struct FirmwareRunCase<'a> {
    jobs: &'a Jobs,
    pool: &'a ProjectPool,
    transfers: &'a Transfers,
    project: &'a str,
    fixture: &'a Fixture,
}

impl FirmwareRunCase<'_> {
    async fn run(&self, args: ProjectAnalysisJob) -> Value {
        let id = args.job_id.clone();
        self.jobs
            .start_project_analysis_with_export(self.pool, args, Some(self.transfers.clone()))
            .await
            .unwrap();
        let result = terminal(self.jobs, &id).await;
        assert_eq!(result["state"], "succeeded", "{result}");
        result
    }

    async fn first_import(&self, args: &ProjectAnalysisJob) {
        let result = self.run(args.clone()).await;
        assert_eq!(result["project_progress"]["firmware_imported"], 2);
        assert_eq!(result["project_progress"]["verified"], 2);
        let proof = self
            .jobs
            .verify_project_analysis(self.project, &args.job_id, self.transfers)
            .await
            .unwrap();
        assert_eq!(proof["firmware_source_scope_verified"], true, "{proof}");
        assert_eq!(proof["complete_requested_scope"], true, "{proof}");
        assert_eq!(proof["artifacts_verified"], 2);
        assert_initial_firmware_scope_events(self.jobs, &args.job_id);
    }

    async fn repeated_uuid_never_restages(&self, args: &ProjectAnalysisJob) {
        self.run(args.clone()).await;
        let model = self.fixture.model.lock().await;
        assert_eq!(model.firmware_stage_calls, 1);
        assert_eq!(model.firmware_cleanup_calls, 1);
        assert_eq!(model.firmware_import_calls, 2);
        assert_eq!(model.analyze_calls.len(), 2);
        assert!(
            model
                .analyze_calls
                .iter()
                .all(|path| path.starts_with("/firmware/"))
        );
    }

    async fn distinct_uuid_reuses_verified_import(&self, args: &mut ProjectAnalysisJob) {
        args.job_id = Uuid::new_v4().to_string();
        let result = self.run(args.clone()).await;
        assert_eq!(result["project_progress"]["firmware_reused"], 2);
        let model = self.fixture.model.lock().await;
        assert_eq!(model.firmware_stage_calls, 2);
        assert_eq!(model.firmware_cleanup_calls, 2);
        assert_eq!(model.analyze_calls.len(), 2);
    }
}

fn assert_initial_firmware_scope_events(jobs: &Jobs, id: &str) {
    let rows = events(jobs, id);
    assert_eq!(
        rows.iter()
            .filter(|row| row["event"] == "firmware_section_verified")
            .count(),
        2
    );
    assert_eq!(rows.last().unwrap()["corpus_complete"], false);
}

#[tokio::test]
async fn firmware_first_pass_reuses_verified_native_receipts_and_links_before_export() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        auto_uefi: true,
        guid_overlap: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let (mut args, transfer) = firmware_spec(&dir, &id, &project);
    args.export_c = true;
    args.apply_uefi_types = true;
    args.discover_uefi_guids = true;
    args.propagate_uefi_tables = true;
    args.link_guid_candidates = true;
    args.link_service_evidence = true;
    let status = finished_export(&jobs, &pool, args, transfer).await;
    assert_static_service_counts(&status);
    assert_service_readback_precedes_export(&jobs, &id);
    let model = fixture.model.lock().await;
    for calls in [
        &model.typing_calls,
        &model.table_calls,
        &model.guid_discovery_calls,
    ] {
        assert_eq!(calls.iter().filter(|(_, verify)| !verify).count(), 2);
        for path in model.firmware_files.keys() {
            assert!(calls.contains(&(path.clone(), true)));
        }
    }
}

#[tokio::test]
async fn firmware_job_stages_once_scopes_analysis_and_revalidates_reuse() {
    let (dir, fixture, pool, project, _task) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let (mut args, transfer) = firmware_spec(&dir, &id, &project);
    args.export_c = true;
    let case = FirmwareRunCase {
        jobs: &jobs,
        pool: &pool,
        transfers: &transfer,
        project: &project,
        fixture: &fixture,
    };
    case.first_import(&args).await;
    case.repeated_uuid_never_restages(&args).await;
    case.distinct_uuid_reuses_verified_import(&mut args).await;
}

#[tokio::test]
async fn firmware_job_isolates_confirmed_module_rejection() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        firmware_fail_first: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let (args, transfer) = firmware_spec(&dir, &id, &project);
    let result = finished_export(&jobs, &pool, args, transfer).await;
    assert_eq!(result["state"], "failed", "{result}");
    assert_eq!(result["project_progress"]["firmware_failed"], 1);
    assert_eq!(result["project_progress"]["firmware_imported"], 1);
    assert_eq!(result["project_progress"]["verified"], 1);
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_import_calls, 2);
    assert_eq!(m.firmware_cleanup_calls, 1);
    assert_eq!(m.analyze_calls.len(), 1);
}

#[tokio::test]
async fn firmware_job_fences_unknown_import_and_retains_stage() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        firmware_unknown_first: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let (args, transfer) = firmware_spec(&dir, &id, &project);
    let result = finished_export(&jobs, &pool, args, transfer).await;
    assert_eq!(result["state"], "outcome_unknown", "{result}");
    assert_eq!(result["native_termination_confirmed"], false);
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_import_calls, 1);
    assert_eq!(m.firmware_cleanup_calls, 0);
    assert!(m.analyze_calls.is_empty());
}

async fn assert_firmware_preflight_refused(
    jobs: &Jobs,
    pool: &ProjectPool,
    args: ProjectAnalysisJob,
    transfer: Transfers,
) {
    let status = finished_export(jobs, pool, args, transfer).await;
    assert_eq!(status["state"], "failed", "{status}");
}

fn assert_no_unverified_firmware_import(model: &Model) {
    assert_eq!(model.firmware_stage_calls, 1);
    assert_eq!(model.firmware_cleanup_calls, 1);
    assert_eq!(model.firmware_import_calls, 0);
}

#[tokio::test]
async fn firmware_job_rejects_digest_and_overlimit_before_import() {
    let (dir, fixture, pool, project, _task) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let (mut args, transfer) = firmware_spec(&dir, &id, &project);
    let original = args.firmware_sha256.clone();
    args.firmware_sha256 = Some("0".repeat(64));
    assert_firmware_preflight_refused(&jobs, &pool, args.clone(), transfer.clone()).await;
    assert_eq!(fixture.model.lock().await.firmware_stage_calls, 0);
    args.job_id = Uuid::new_v4().to_string();
    args.firmware_sha256 = original;
    args.max_programs = 1;
    assert_firmware_preflight_refused(&jobs, &pool, args, transfer).await;
    assert_no_unverified_firmware_import(&*fixture.model.lock().await);
}

async fn cancel_confirmed_firmware_import(jobs: &Jobs, state: &Fixture, id: &str) {
    tokio::time::timeout(Duration::from_secs(10), state.started.notified())
        .await
        .unwrap();
    jobs.cancel(id).unwrap();
    state.release.notify_one();
}

fn assert_cancelled_firmware_state(result: &Value, model: &Model) {
    assert_eq!(result["state"], "cancelled", "{result}");
    assert_eq!(result["project_progress"]["firmware_imported"], 1);
    assert_eq!(model.firmware_import_calls, 1);
    assert_eq!(model.firmware_cleanup_calls, 1);
    assert!(model.analyze_calls.is_empty());
}

#[tokio::test]
async fn firmware_job_cancellation_keeps_confirmed_import_and_stops_before_analysis() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        firmware_block_first: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let (args, transfer) = firmware_spec(&dir, &id, &project);
    jobs.start_project_analysis_with_export(&pool, args, Some(transfer))
        .await
        .unwrap();
    cancel_confirmed_firmware_import(&jobs, &fixture, &id).await;
    assert_cancelled_firmware_state(&terminal(&jobs, &id).await, &*fixture.model.lock().await);
}

fn assert_unmatched_firmware_identity_preserves_handle(status: &Value, model: &Model) {
    assert_eq!(status["state"], "failed", "{status}");
    assert!(
        status["error"]
            .as_str()
            .unwrap()
            .contains("identity differs")
    );
    assert_eq!(status["project_progress"]["firmware_imported"], 2);
    assert!(model.analyze_calls.is_empty());
    assert!(model.opened.is_some());
}

#[tokio::test]
async fn firmware_job_never_analyzes_unmatched_import_identity() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        firmware_identity_mismatch: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let (args, transfer) = firmware_spec(&dir, &id, &project);
    let result = finished_export(&jobs, &pool, args, transfer).await;
    assert_unmatched_firmware_identity_preserves_handle(&result, &*fixture.model.lock().await);
}

fn assert_native_uefi_typing_sequence(model: &Model) {
    assert_eq!(
        model.typing_calls,
        [
            ("/a.elf".into(), false),
            ("/a.elf".into(), true),
            ("/nested/b.elf".into(), false),
            ("/nested/b.elf".into(), true),
        ]
    );
    assert_eq!(model.recovery_calls, 2);
}

fn assert_uefi_typing_verified_events(jobs: &Jobs, id: &str) {
    let rows = events(jobs, id);
    assert_eq!(
        rows.iter()
            .filter(
                |row| row["event"] == "program_verified" && row["uefi_typing"]["complete"] == true
            )
            .count(),
        2
    );
}

#[tokio::test]
async fn uefi_typing_is_verified_after_save_and_before_recovery_export() {
    let (dir, fixture, pool, project, _task) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.apply_uefi_types = true;
    args.recover_direct_calls = true;
    let result = finished_analysis(&jobs, &pool, args).await;
    assert_eq!(result["state"], "succeeded", "{result}");
    assert_eq!(result["project_progress"]["uefi_typing_verified"], 2);
    assert_eq!(result["project_progress"]["uefi_typing_changed"], 2);
    assert_uefi_typing_verified_events(&jobs, &id);
    assert_native_uefi_typing_sequence(&*fixture.model.lock().await);
}

#[tokio::test]
async fn unresolved_uefi_typing_preserves_independent_analysis_but_fails_stage() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        typing_unresolved_first: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.apply_uefi_types = true;
    let result = finished_analysis(&jobs, &pool, args).await;
    assert_eq!(result["state"], "partial", "{result}");
    assert_eq!(result["project_progress"]["uefi_typing_incomplete"], 1);
    assert_eq!(result["project_progress"]["uefi_typing_verified"], 1);
    assert_eq!(result["project_progress"]["verified"], 2);
    assert_eq!(fixture.model.lock().await.analyze_calls.len(), 2);
}

#[tokio::test]
async fn unknown_uefi_typing_fences_worker_without_replay() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        typing_unknown_first: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.apply_uefi_types = true;
    let result = finished_analysis(&jobs, &pool, args).await;
    assert_eq!(result["state"], "outcome_unknown", "{result}");
    assert_eq!(result["native_termination_confirmed"], false);
    let m = fixture.model.lock().await;
    assert_eq!(m.typing_calls.len(), 1);
    assert_eq!(m.analyze_calls.len(), 1);
}

fn assert_uefi_signature_changed(status: &Value, model: &Model) {
    assert_eq!(status["state"], "failed", "{status}");
    assert!(
        status["error"]
            .as_str()
            .unwrap()
            .contains("signature changed")
    );
    assert_eq!(status["project_progress"]["uefi_typing_verified"], 0);
    assert_eq!(model.typing_calls.len(), 2);
    assert_eq!(model.analyze_calls.len(), 1);
    assert!(model.opened.is_some());
}

#[tokio::test]
async fn uefi_typing_changed_signature_readback_stops_before_next_program() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        typing_readback_mismatch: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.apply_uefi_types = true;
    let result = finished_analysis(&jobs, &pool, args).await;
    assert_uefi_signature_changed(&result, &*fixture.model.lock().await);
}

fn assert_guid_discovery_partial_coverage(status: &Value) {
    assert_eq!(status["state"], "partial", "{status}");
    assert_eq!(status["project_progress"]["verified"], 2);
    assert_eq!(status["project_progress"]["guid_discovery_verified"], 1);
    assert_eq!(status["project_progress"]["guid_discovery_incomplete"], 1);
    assert_eq!(status["project_progress"]["guid_discovery_created"], 2);
    assert_eq!(status["project_progress"]["guid_discovery_blocked"], 1);
}

fn assert_guid_discovery_native_readback(model: &Model) {
    assert_eq!(
        model.guid_discovery_calls,
        [
            ("/a.elf".into(), false),
            ("/a.elf".into(), true),
            ("/nested/b.elf".into(), false),
            ("/nested/b.elf".into(), true),
        ]
    );
}

#[tokio::test]
async fn guid_discovery_counts_saved_results_and_preserves_partial_scope() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        guid_discovery_blocked_first: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.apply_uefi_types = true;
    args.discover_uefi_guids = true;
    jobs.start_project_analysis(&pool, args).await.unwrap();
    assert_guid_discovery_partial_coverage(&terminal(&jobs, &id).await);
    assert_guid_discovery_native_readback(&*fixture.model.lock().await);
}

fn assert_guid_evidence_changed(status: &Value, model: &Model) {
    assert_eq!(status["state"], "failed", "{status}");
    assert!(
        status["error"]
            .as_str()
            .unwrap()
            .contains("GUID evidence changed")
    );
    assert_eq!(status["project_progress"]["guid_discovery_created"], 0);
    assert_eq!(model.guid_discovery_calls.len(), 2);
    assert!(model.opened.is_some());
}

#[tokio::test]
async fn guid_discovery_digest_change_preserves_open_program() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        guid_discovery_mismatch: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.apply_uefi_types = true;
    args.discover_uefi_guids = true;
    let result = finished_analysis(&jobs, &pool, args).await;
    assert_guid_evidence_changed(&result, &*fixture.model.lock().await);
}

#[tokio::test]
async fn guid_discovery_requires_explicit_uefi_typing() {
    let (dir, fixture, pool, project, _task) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.discover_uefi_guids = true;
    assert!(jobs.start_project_analysis(&pool, args).await.is_err());
    let m = fixture.model.lock().await;
    assert!(m.guid_discovery_calls.is_empty());
    assert!(m.analyze_calls.is_empty());
}

#[tokio::test]
async fn parallel_readback_validates_all_three_receipts() {
    for mismatch in [false, true] {
        let model = Model {
            structured: true,
            typing_readback_mismatch: mismatch,
            ..Default::default()
        };
        let (dir, state, pool, project, server) = setup(model).await;
        let jobs = Jobs::open(dir.path(), None, false).unwrap();
        let mut args = spec(&Uuid::new_v4().to_string(), &project);
        args.apply_uefi_types = true;
        args.propagate_uefi_tables = true;
        args.discover_uefi_guids = true;
        let status = finished_analysis(&jobs, &pool, args).await;
        assert_eq!(status["state"] == "succeeded", !mismatch, "{status}");
        assert_eq!(
            state.model.lock().await.parallel_checks,
            if mismatch { 1 } else { 2 }
        );
        server.abort();
    }
}

#[tokio::test]
async fn integrated_uefi_stages_run_under_one_job() {
    let (dir, state, pool, project, server) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.apply_uefi_types = true;
    args.propagate_uefi_tables = true;
    args.discover_uefi_guids = true;
    args.recover_direct_calls = true;
    let status = finished_analysis(&jobs, &pool, args).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["uefi_table_created"], 2);
    assert_eq!(status["project_progress"]["uefi_table_verified"], 2);
    assert_eq!(state.model.lock().await.table_calls.len(), 4);
    server.abort();
}

fn existing_firmware_model(bad_match: bool) -> Model {
    Model {
        firmware_files: BTreeMap::from([
            ("/legacy/a.elf".into(), "a".repeat(64)),
            ("/legacy/b.elf".into(), "b".repeat(64)),
        ]),
        saved: BTreeMap::from([
            ("/legacy/a.elf".into(), true),
            ("/legacy/b.elf".into(), true),
        ]),
        firmware_bad_match: bad_match,
        ..Default::default()
    }
}

async fn run_existing_firmware_job(
    jobs: &Jobs,
    pool: &ProjectPool,
    args: &ProjectAnalysisJob,
    transfer: &Transfers,
) -> Value {
    jobs.start_project_analysis_with_export(pool, args.clone(), Some(transfer.clone()))
        .await
        .unwrap();
    let result = terminal(jobs, &args.job_id).await;
    assert_eq!(result["state"], "succeeded", "{result}");
    result
}

fn assert_existing_preflight(jobs: &Jobs, id: &str) {
    assert!(events(jobs, id).iter().any(|entry| {
        entry["event"] == "firmware_existing_preflight" && entry["matched_programs"] == 2
    }));
}

fn assert_repaired_sections(jobs: &Jobs, id: &str, expected: usize) {
    assert_eq!(
        events(jobs, id)
            .iter()
            .filter(|entry| {
                entry["event"] == "firmware_section_verified" && entry["mapping_repaired"] == true
            })
            .count(),
        expected
    );
}

async fn repeated_existing_binding(
    jobs: &Jobs,
    pool: &ProjectPool,
    args: &mut ProjectAnalysisJob,
    transfer: &Transfers,
) {
    for expected_change in [2, 0] {
        let result = run_existing_firmware_job(jobs, pool, args, transfer).await;
        assert_eq!(result["project_progress"]["firmware_bound_existing"], 2);
        assert_eq!(
            result["project_progress"]["firmware_provenance_changed"],
            expected_change
        );
        assert_eq!(result["project_progress"]["verified"], 2);
        assert_existing_preflight(jobs, &args.job_id);
        args.job_id = Uuid::new_v4().to_string();
    }
}

async fn repeated_mapping_repair(
    jobs: &Jobs,
    pool: &ProjectPool,
    args: &mut ProjectAnalysisJob,
    transfer: &Transfers,
) {
    for expected_repairs in [1, 0] {
        let result = run_existing_firmware_job(jobs, pool, args, transfer).await;
        assert_eq!(
            result["project_progress"]["firmware_mapping_repaired"],
            expected_repairs
        );
        assert_eq!(
            result["project_progress"]["firmware_mapping_unavailable"],
            0
        );
        assert_eq!(result["project_progress"]["verified"], 2);
        assert_repaired_sections(jobs, &args.job_id, expected_repairs);
        args.job_id = Uuid::new_v4().to_string();
    }
}

#[tokio::test]
async fn existing_firmware_job_never_imports_and_rebinds_idempotently() {
    let (dir, fixture, pool, project, _task) = setup(existing_firmware_model(false)).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let (mut args, transfer) = firmware_spec(&dir, &Uuid::new_v4().to_string(), &project);
    args.firmware_existing_folder = Some("/legacy".into());
    repeated_existing_binding(&jobs, &pool, &mut args, &transfer).await;
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_match_calls, 2);
    assert_eq!(m.firmware_bind_calls, 4);
    assert_eq!(m.firmware_import_calls, 0);
    assert_eq!(m.firmware_files.len(), 2);
    assert!(m.analyze_calls.is_empty());
}

#[tokio::test]
async fn existing_firmware_preflight_rejects_out_of_scope_before_binding() {
    let (dir, fixture, pool, project, _task) = setup(existing_firmware_model(true)).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let (mut args, transfer) = firmware_spec(&dir, &Uuid::new_v4().to_string(), &project);
    args.firmware_existing_folder = Some("/legacy".into());
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer))
        .await
        .unwrap();
    let result = terminal(&jobs, &args.job_id).await;
    assert_ne!(result["state"], "succeeded");
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_match_calls, 1);
    assert_eq!(m.firmware_bind_calls, 0);
    assert_eq!(m.firmware_import_calls, 0);
    assert!(m.analyze_calls.is_empty());
}

#[tokio::test]
async fn existing_firmware_folder_without_source_is_rejected() {
    let (dir, _fixture, pool, project, _task) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let mut args = spec(&Uuid::new_v4().to_string(), &project);
    args.firmware_existing_folder = Some("/legacy".into());
    assert!(jobs.start_project_analysis(&pool, args).await.is_err());
}

fn assert_existing_missing_mapping_receipt(jobs: &Jobs, id: &str, status: &Value) {
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["firmware_bound_existing"], 2);
    assert_eq!(
        status["project_progress"]["firmware_mapping_unavailable"],
        1
    );
    assert_eq!(status["project_progress"]["verified"], 1);
    assert!(
        events(jobs, id)
            .iter()
            .any(|row| row["event"] == "program_skipped"
                && row["reason"] == "no_initialized_executable_mapping")
    );
}

fn assert_unmapped_existing_source_not_analyzed(model: &Model) {
    assert_eq!(model.firmware_import_calls, 0);
    assert!(model.analyze_calls.is_empty());
}

async fn assert_existing_mapping_failure(
    jobs: &Jobs,
    pool: &ProjectPool,
    args: ProjectAnalysisJob,
    transfer: Transfers,
) {
    let id = args.job_id.clone();
    let status = finished_export(jobs, pool, args, transfer).await;
    assert_existing_missing_mapping_receipt(jobs, &id, &status);
}

#[tokio::test]
async fn existing_firmware_missing_mapping_is_accounted_without_claiming_analysis() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        firmware_missing_mapping: true,
        ..existing_firmware_model(false)
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let (mut args, transfer) = firmware_spec(&dir, &Uuid::new_v4().to_string(), &project);
    args.firmware_existing_folder = Some("/legacy".into());
    assert_existing_mapping_failure(&jobs, &pool, args, transfer).await;
    assert_unmapped_existing_source_not_analyzed(&*fixture.model.lock().await);
}

#[tokio::test]
async fn existing_firmware_repair_is_explicit_and_runs_analysis_after_verified_mapping() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        firmware_missing_mapping: true,
        firmware_repair_supported: true,
        ..existing_firmware_model(false)
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let (mut args, transfer) = firmware_spec(&dir, &Uuid::new_v4().to_string(), &project);
    args.firmware_existing_folder = Some("/legacy".into());
    args.repair_compact_pe_mappings = true;
    repeated_mapping_repair(&jobs, &pool, &mut args, &transfer).await;
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_import_calls, 0);
    assert_eq!(m.analyze_calls, vec!["/legacy/b.elf"]);
}

#[tokio::test]
async fn existing_firmware_repair_rejects_unrequested_or_false_repair_claims() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        firmware_missing_mapping: true,
        firmware_false_repair: true,
        ..existing_firmware_model(false)
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let (mut args, transfer) = firmware_spec(&dir, &Uuid::new_v4().to_string(), &project);
    args.firmware_existing_folder = Some("/legacy".into());
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer))
        .await
        .unwrap();
    let result = terminal(&jobs, &args.job_id).await;
    assert_ne!(result["state"], "succeeded");
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_import_calls, 0);
    assert!(m.analyze_calls.is_empty());
}

#[tokio::test]
async fn compact_mapping_repair_requires_existing_firmware_scope() {
    let (dir, _fixture, pool, project, _task) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let mut args = spec(&Uuid::new_v4().to_string(), &project);
    args.repair_compact_pe_mappings = true;
    assert!(jobs.start_project_analysis(&pool, args).await.is_err());
}

#[tokio::test]
async fn existing_firmware_repair_refuses_stale_analyzed_claim() {
    let (dir, fixture, pool, project, _task) = setup(Model {
        firmware_missing_mapping: true,
        firmware_repair_supported: true,
        firmware_repair_stale_analysis: true,
        ..existing_firmware_model(false)
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let (mut args, transfer) = firmware_spec(&dir, &Uuid::new_v4().to_string(), &project);
    args.firmware_existing_folder = Some("/legacy".into());
    args.repair_compact_pe_mappings = true;
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer))
        .await
        .unwrap();
    let result = terminal(&jobs, &args.job_id).await;
    assert_ne!(result["state"], "succeeded");
    assert!(fixture.model.lock().await.analyze_calls.is_empty());
}
