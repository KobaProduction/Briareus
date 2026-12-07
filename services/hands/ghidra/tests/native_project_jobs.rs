use axum::{
    Json, Router,
    extract::{Query, State},
    routing::{get, post},
};
use briareus_ghidra::{
    engine::Engine, jobs::Jobs, project_analysis::ProjectAnalysisJob, projects::ProjectPool,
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
    decompile_failure: bool,
    identity_revision: u64,
    recovery_calls: usize,
    recovery_bounded_first: bool,
    recovery_stalled: bool,
    malformed_decompile: bool,
    target_open: Option<String>,
    guid_overlap: bool,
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
    let router=Router::new()
        .route("/get_project_info",get(|State(s):State<Arc<Fixture>>|async move{
            Json(json!({"has_project":s.model.lock().await.active,"project_name":"sample"}))
        }))
        .route("/list_projects",get(||async{Json(json!([{"name":"sample","path":"/projects/sample.gpr"}]))}))
        .route("/open_project",post(|State(s):State<Arc<Fixture>>|async move{
            s.model.lock().await.active=true;Json(json!({"success":true,"project":"sample"}))
        }))
        .route("/list_project_files",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            let folder=&q["folder"];
            let m=s.model.lock().await;
            Json(if folder.starts_with("/firmware/") || folder.starts_with("/legacy") {
                let prefix=format!("{folder}/");
                let mut folders=std::collections::BTreeSet::new();
                let mut files=Vec::new();
                for path in m.firmware_files.keys() {
                    if let Some(relative)=path.strip_prefix(&prefix) {
                        if let Some((sub,_))=relative.split_once('/') { folders.insert(sub); }
                        else { files.push(file(path,false)); }
                    }
                }
                Json(json!({"current_folder":folder,"folders":folders,"files":files})).0
            } else if folder=="/" {json!({"current_folder":"/","folders":["nested"],"files":[file("/a.elf",false),{"name":"note","path":"/note","content_type":"Text"}]})}
                else {json!({"current_folder":"/nested","folders":[],"files":[file("/nested/b.elf",m.readonly)]})})
        }))
        .route("/artifact_stage_begin",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;
            m.firmware_stage_calls+=1;
            m.firmware_stage=args.clone();
            m.firmware_content.clear();
            Json(json!({"stage_id":"aaaaaaaa-1111-2222-3333-444444444444","chunk_bytes":1024,
                "next_offset":0,"expected_size":args["size_bytes"]}))
        }))
        .route("/artifact_stage_write",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move{
            use base64::{Engine as _,engine::general_purpose::STANDARD};
            let mut m=s.model.lock().await;
            assert_eq!(args["offset"],m.firmware_content.len());
            m.firmware_content.extend(STANDARD.decode(args["data_base64"].as_str().unwrap()).unwrap());
            Json(json!({"stage_id":args["stage_id"],"next_offset":m.firmware_content.len()}))
        }))
        .route("/artifact_stage_finish",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move{
            let m=s.model.lock().await;
            let digest=format!("{:x}",sha2::Sha256::digest(&m.firmware_content));
            assert_eq!(m.firmware_stage["sha256"],digest);
            Json(json!({"stage_id":args["stage_id"],"sha256":digest,"next_offset":m.firmware_content.len(),
                "committed":true,"path":"/artifacts/stage/input.fd"}))
        }))
        .route("/artifact_stage_cancel",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move{
            s.model.lock().await.firmware_cleanup_calls+=1;
            Json(json!({"stage_id":args["stage_id"],"cancelled":true}))
        }))
        .route("/inventory_firmware_container",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move{
            let m=s.model.lock().await;
            assert_eq!(args["sha256"],m.firmware_stage["sha256"]);
            assert_eq!(args["file_path"],"/artifacts/stage/input.fd");
            Json(json!({"success":true,"filesystem_type":"fv","container_sha256":args["sha256"],
                "native_traversal_complete":true,"corpus_complete":false,"section_count":3,"sections":[
                {"path":"/ffs/a.pe","sha256":"a".repeat(64),"size_bytes":10,"kind":"native_executable_section_candidate","section_type":"PE32 Image Section"},
                {"path":"/ffs/b.te","sha256":"b".repeat(64),"size_bytes":10,"kind":"native_executable_section_candidate","section_type":if m.firmware_repair_supported {"PE32 Image Section"}else{"TE Image Section"}},
                {"path":"/ffs/depex","sha256":"c".repeat(64),"size_bytes":2,"kind":"dispatch_expression","section_type":"DXE Dependency Section"}
            ]}))
        }))
        .route("/match_firmware_existing",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;
            m.firmware_match_calls+=1;
            assert_eq!(args["folder"],"/legacy");
            assert_eq!(args["sha256"],m.firmware_stage["sha256"]);
            Json(json!({"success":true,"complete":true,"container_sha256":args["sha256"],"count":2,"matches":[
                {"section_path":"/ffs/a.pe","section_sha256":"a".repeat(64),"path":"/legacy/a.elf",
                 "domain_file_id":"/legacy/a.elf","language":"x86:LE:64:default","native_mapping_verified":true},
                {"section_path":"/ffs/b.te","section_sha256":"b".repeat(64),
                 "path":if m.firmware_bad_match {"/other/b.elf"}else{"/legacy/b.elf"},
                 "domain_file_id":"/legacy/b.elf","language":"x86:LE:64:default","native_mapping_verified":!m.firmware_missing_mapping}
            ]}))
        }))
        .route("/bind_firmware_existing_section",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;
            m.firmware_bind_calls+=1;
            let path=args["program_path"].as_str().unwrap().to_owned();
            assert_eq!(args["domain_file_id"],path);
            assert_eq!(m.firmware_files.get(&path).unwrap(),args["section_sha256"].as_str().unwrap());
            let changed=m.firmware_bound.insert(path.clone(),true).is_none();
            let mut repaired=false;
            if path=="/legacy/b.elf" && m.firmware_missing_mapping && args["repair_compact_pe_mappings"]==true && m.firmware_repair_supported {
                m.firmware_missing_mapping=false;
                if !m.firmware_repair_stale_analysis {m.saved.insert(path.clone(),false);}
                repaired=true;
            }
            Json(json!({"success":true,"verified":true,"corpus_complete":false,"path":path,
                "source_sha256":args["section_sha256"],"domain_file_id":path,"language":"x86:LE:64:default",
                "reused":true,"existing_binding":true,"provenance_changed":changed,"native_inventory_reused":true,
                "native_mapping_verified":!m.firmware_missing_mapping || path=="/legacy/a.elf",
                "mapping_repaired":repaired || m.firmware_false_repair,
                "mapping_repair_reason":if m.firmware_missing_mapping && path=="/legacy/b.elf" && args["repair_compact_pe_mappings"]==true {Some("unsupported compact layout")}else{None}}))
        }))
        .route("/import_firmware_section",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;
            assert_eq!(args["file_path"],"/artifacts/stage/input.fd");
            assert_eq!(args["sha256"],m.firmware_stage["sha256"]);
            m.firmware_import_calls+=1;
            let first=args["section_path"]=="/ffs/a.pe";
            let block=first && m.firmware_block_first;
            if first && m.firmware_unknown_first { return Json(json!("incomplete response")); }
            if first && m.firmware_fail_first { return Json(json!({"error":"confirmed loader rejection"})); }
            let digest=args["sha256"].as_str().unwrap();
            let key=format!("{:x}",sha2::Sha256::digest(args["section_path"].as_str().unwrap().as_bytes()));
            let path=format!("/firmware/{}/{}/{}/module-{}",&digest[..32],&digest[32..],&key[..32],&key[32..]);
            let sha=args["section_sha256"].as_str().unwrap().to_owned();
            let reused=m.firmware_files.insert(path.clone(),sha.clone()).is_some();
            drop(m);
            if block { s.started.notify_one(); s.release.notified().await; }
            Json(json!({"success":true,"verified":true,"corpus_complete":false,"path":path,
                "source_sha256":sha,"domain_file_id":path,"language":"x86:LE:64:default","reused":reused}))
        }))
        .route("/list_open_programs",get(|State(s):State<Arc<Fixture>>|async move{
            let m=s.model.lock().await;
            let programs:Vec<_>=m.opened.iter().chain(m.target_open.iter()).map(|p|json!({"path":p,"name":"internal.elf"})).collect();
            Json(json!({"programs":programs}))
        }))
        .route("/open_program",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            let mut m=s.model.lock().await;
            let path=&q["path"];
            assert_eq!(q["auto_analyze"],"false");
            if m.opened.is_some() {
                assert!(m.target_open.is_none());
                m.target_open=Some(path.clone());
                return Json(json!({"success":true,"path":path,"name":"internal.elf"}));
            }
            if m.fail_open && path=="/a.elf" {return Json(json!({"error":"fixture failed to open"}))}
            m.opened=Some(path.clone());
            let saved=m.saved.get(path).copied().unwrap_or(false);
            m.analyzed.insert(path.clone(),saved);
            Json(json!({"success":true,"path":path,"name":"internal.elf"}))
        }))
        .route("/analysis_status",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            assert_eq!(q["program"],"internal.elf");
            let m=s.model.lock().await;
            let analyzed=m.analyzed[m.opened.as_ref().unwrap()];
            Json(json!({"name":"internal.elf","analyzed":analyzed,"analyzing":false,"function_count":if analyzed{3}else{0}}))
        }))
        .route("/run_analysis",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            assert_eq!(q["program"],"internal.elf");
            let block={
                let mut m=s.model.lock().await;
                let path=m.opened.clone().unwrap();
                m.analyze_calls.push(path.clone());
                if m.fail_analysis && path=="/a.elf" {
                    return Json(json!({"error":"fixture analysis rejected"}));
                }
                m.analyzed.insert(path,true);
                m.block_analysis
            };
            s.started.notify_one();
            if block {s.release.notified().await;}
            if s.model.lock().await.malformed_analysis {
                return Json(json!("incomplete response"));
            }
            Json(json!({"success":true,"program":"internal.elf"}))
        }))
        .route("/get_current_program_info",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            assert_eq!(q["program"],"internal.elf");
            let m=s.model.lock().await;
            let path=m.opened.as_ref().unwrap();
            let digest=m.firmware_files.get(path).cloned().unwrap_or_else(||"a".repeat(64));
            let domain_id=if m.firmware_identity_mismatch && m.firmware_files.contains_key(path) {"wrong-native-id"} else {path.as_str()};
            Json(json!({"name":"internal.elf","path":path,"source_sha256":digest,
                "domain_file_id":domain_id,"domain_file_version":1,"domain_file_last_modified_ms":100+m.identity_revision,
                "language":"x86:LE:64:default","compiler":"gcc","image_base":"00100000","function_count":3,
                "engine_build":"fixture:12.1.3:20261205-000000"}))
        }))
        .route("/list_functions_enhanced",get(|Query(q):Query<BTreeMap<String,String>>|async move{
            assert_eq!(q["program"],"internal.elf");
            assert_eq!(q["offset"],"0");
            assert_eq!(q["limit"],"256");
            Json(json!({"functions":[{"name":"first","address":"0010"},{"name":"second","address":"0020"},
                {"name":"third","address":"0030","address_full":"code:0030"}],"offset":0,"limit":256,"count":3}))
        }))
        .route("/decompile_function",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            let mut m=s.model.lock().await;
            m.decompile_calls+=1;
            assert_eq!(q["program"],"internal.elf");
            let (name,address)=match q["address"].as_str(){
                "0x0010"=>("first","0010"),"0x0020"=>("second","0020"),"code:0030"=>("third","0030"),
                other=>panic!("Unexpected selector {other}"),
            };
            let block=m.block_second_decompile && name=="second";
            let malformed=m.malformed_decompile && name=="second";
            let failed=m.decompile_failure && name=="second";
            drop(m);
            if block {s.decompile_started.notify_one();s.decompile_release.notified().await;}
            if malformed {return Json(json!("incomplete response"));}
            Json(if failed {json!({"error":"fixture decompile failed"})}
                else{json!({"name":name,"address":address,"decompiled":format!("int {name}(void) {{ return 42; }}")})})
        }))
        .route("/apply_firmware_uefi_types",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;
            let path=q["program"].clone();
            assert_eq!(m.opened.as_ref(),Some(&path));
            assert!(m.analyzed.get(&path).copied().unwrap_or(false));
            let verify=args["verify_only"].as_bool().unwrap();
            m.typing_calls.push((path.clone(),verify));
            if !verify && path=="/a.elf" && m.typing_unknown_first {return Json(json!("incomplete response"));}
            if path=="/a.elf" && m.typing_unresolved_first {
                return Json(json!({"success":true,"program":"internal.elf","path":path,
                    "verify_only":verify,"complete":false,"changed":false,"state":"unresolved","reason":"protected signature"}));
            }
            let changed=!verify && !m.typed.get(&path).copied().unwrap_or(false);
            if !verify {m.typed.insert(path.clone(),true);}
            let mismatch=verify && m.typing_readback_mismatch;
            Json(json!({"success":true,"program":"internal.elf","path":path,
                "verify_only":verify,"complete":true,"changed":changed,
                "state":if verify {"verified"} else if changed {"applied"} else {"already_typed"},
                "signature_sha256":if mismatch {"b".repeat(64)} else {"a".repeat(64)},
                "entry_abi_verified":true,"service_call_abi_verified":false,"evidence":{"phase":"PEI"}}))
        }))
        .route("/propagate_firmware_table_types",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;
            let path=q["program"].clone();
            assert_eq!(m.opened.as_ref(),Some(&path));
            assert_eq!(m.typed.get(&path),Some(&true));
            let verify=args["verify_only"].as_bool().unwrap();
            m.table_calls.push((path.clone(),verify));
            let created=if !verify && !m.table_applied.get(&path).copied().unwrap_or(false) {1} else {0};
            if !verify {m.table_applied.insert(path.clone(),true);}
            Json(json!({"success":true,"program":"internal.elf","path":path,"verify_only":verify,
                "complete":true,"changed":created>0,"candidate_count":1,"typed_count":1,
                "blocked_count":0,"eligible_count":0,"created_count":created,
                "evidence_sha256":"a".repeat(64),"evidence_kind":"native_entry_ssa_table_pointer",
                "runtime_verified":false,"samples":[]}))
        }))
        .route("/discover_firmware_guids",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;
            let path=q["program"].clone();
            assert_eq!(m.opened.as_ref(),Some(&path));
            assert_eq!(m.typed.get(&path),Some(&true));
            let verify=args["verify_only"].as_bool().unwrap();
            m.guid_discovery_calls.push((path.clone(),verify));
            let created=if !verify && !m.guid_discovered.get(&path).copied().unwrap_or(false) {1} else {0};
            if !verify {m.guid_discovered.insert(path.clone(),true);}
            let blocked=u64::from(m.guid_discovery_blocked_first && path=="/a.elf");
            let mismatch=verify && m.guid_discovery_mismatch;
            Json(json!({"success":true,"program":"internal.elf","path":path,"verify_only":verify,
                "complete":blocked==0,"changed":created>0,"bounded":false,"candidate_count":1+blocked,
                "typed_count":1,"blocked_count":blocked,"eligible_count":0,"created_count":created,
                "database_sha256":"a".repeat(64),"evidence_sha256":if mismatch {"b".repeat(64)} else {"a".repeat(64)},
                "evidence_kind":"known_guid_bytes_with_native_data_reference","resolved_calls":0,"samples":[]}))
        }))
        .route("/recover_direct_call_functions",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>,Json(args):Json<Value>|async move{
            assert_eq!(q["program"],"internal.elf");
            assert_eq!(args["dry_run"],false);
            let mut m=s.model.lock().await;
            m.recovery_calls+=1;
            let first=m.recovery_bounded_first && m.recovery_calls%2==1;
            let bounded=first || m.recovery_stalled;
            let rows=if first {json!([{"state":"created","address":"0030","address_full":"code:0030","caller":"0020"}])} else {json!([])};
            Json(json!({"success":true,"program":"internal.elf","dry_run":false,"created":if first {1} else {0},"converged":!bounded,
                "bounded":bounded,"evidence_kind":"decoded_direct_call","results":rows}))
        }))
        .route("/recover_evidenced_functions",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>,Json(args):Json<Value>|async move{
            assert_eq!(q["program"],"internal.elf");
            assert_eq!(args["dry_run"],false);
            s.model.lock().await.recovery_calls+=1;
            Json(json!({"success":true,"program":"internal.elf","dry_run":false,"created":1,
                "converged":true,"bounded":false,"evidence_kind":"native_function_evidence",
                "results":[{"state":"created","address":"0030","address_full":"code:0030","source":"0020","evidence_kind":"typed_function_pointer"}]}))
        }))
        .route("/collect_firmware_guid_evidence",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            let m=s.model.lock().await;
            let path=&q["program"];
            assert_eq!(m.opened.as_ref(),Some(path));
            let old:Vec<_>=m.guid_links.iter().filter(|((a,_),n)|a==path&&**n>0).map(|((_,b),_)|b).collect();
            let observations=if m.guid_overlap {json!([{"guid":"12345678-1234-1234-1234-123456789abc","evidence_kind":"defined_efi_guid"}])}else{json!([])};
            Json(json!({"success":true,"complete":true,"scope_sha256":q["scope_sha256"],
                "program_identity":guid_identity(path),"observations":observations,
                "evidence_kind":"defined_efi_guid","previous_targets":old,
                "previous_service_targets":m.service_links.iter().filter(|((a,_),n)|a==path&&**n>0).map(|((_,b),_)|b).collect::<Vec<_>>(),
                "bound_targets":[]}))
        }))
        .route("/link_firmware_guid_candidates",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;
            let a=&q["program"]; let b=&q["target_program"];
            assert_eq!(m.opened.as_ref(),Some(a));
            assert_eq!(m.target_open.as_ref(),Some(b));
            assert_eq!(args["dry_run"],false);
            let count=u64::from(m.guid_overlap);
            let old=m.guid_links.insert((a.clone(),b.clone()),count).unwrap_or(0);
            Json(json!({"success":true,"dry_run":false,"changed":old!=count,"kind":"candidate_guid_match",
                "resolved_calls":0,"scope_sha256":args["scope_sha256"],"source_identity":guid_identity(a),
                "target_identity":guid_identity(b),"relation_count":count,"relation_sha256":guid_digest(count)}))
        }))
        .route("/get_firmware_guid_relations",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            let mut m=s.model.lock().await;
            let a=&q["program"];let b=&q["target_path"];
            assert_eq!(m.opened.as_ref(),Some(a));assert!(m.target_open.is_none());
            let count=m.guid_links[&(a.clone(),b.clone())];m.guid_readbacks+=1;
            Json(json!({"success":true,"kind":"candidate_guid_match","source_identity":guid_identity(a),
                "target_path":b,"scope_sha256":q["scope_sha256"],"relation_count":count,"relation_sha256":guid_digest(count)}))
        }))
        .route("/analyze_firmware_services",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>,Json(args):Json<Value>|async move{
            let m=s.model.lock().await;let path=&q["program"];assert_eq!(m.opened.as_ref(),Some(path));
            Json(json!({"success":true,"dry_run":false,"complete":true,"persisted":true,"changed":false,
                "kind":"typed_static_service_call","scope_sha256":args["scope_sha256"],
                "program_identity":guid_identity(path),"observation_count":1,"evidence_sha256":guid_digest(1)}))
        }))
        .route("/get_firmware_service_evidence",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            let m=s.model.lock().await;let path=&q["program"];assert_eq!(m.opened.as_ref(),Some(path));
            Json(json!({"success":true,"scope_sha256":q["scope_sha256"],"program_identity":guid_identity(path),
                "evidence_sha256":q["evidence_sha256"],"records":[{"kind":"typed_static_service_call"}]}))
        }))
        .route("/link_firmware_service_dependencies",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;let a=&q["program"];let b=&q["target_program"];
            assert_eq!(m.opened.as_ref(),Some(a));assert_eq!(m.target_open.as_ref(),Some(b));
            assert_eq!(args["source_evidence_sha256"],guid_digest(1));assert_eq!(args["target_evidence_sha256"],guid_digest(1));
            let count=u64::from(a=="/a.elf" && m.guid_overlap);
            let old=m.service_links.insert((a.clone(),b.clone()),count).unwrap_or(0);
            Json(json!({"success":true,"dry_run":false,"changed":old!=count,"kind":"static_service_dependency",
                "scope_sha256":args["scope_sha256"],"source_identity":guid_identity(a),"target_identity":guid_identity(b),
                "relation_count":count,"relation_sha256":guid_digest(count),"resolved_calls":0}))
        }))
        .route("/get_firmware_service_dependencies",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            let mut m=s.model.lock().await;let a=&q["program"];let b=&q["target_path"];
            assert_eq!(m.opened.as_ref(),Some(a));assert!(m.target_open.is_none());
            let count=m.service_links[&(a.clone(),b.clone())];m.service_readbacks+=1;
            Json(json!({"success":true,"kind":"static_service_dependency","source_identity":guid_identity(a),
                "target_path":b,"scope_sha256":q["scope_sha256"],"relation_count":count,"relation_sha256":guid_digest(count),"resolved_calls":0}))
        }))
        .route("/save_program",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            assert_eq!(q["program"],"internal.elf");
            let mut m=s.model.lock().await;
            m.save_calls+=1;
            if m.fail_save {return Json(json!({"error":"fixture save failure"}))}
            let p=m.opened.clone().unwrap();
            let a=m.analyzed[&p];
            m.saved.insert(p,a);
            Json(json!({"success":true,"program":"internal.elf"}))
        }))
        .route("/close_program",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move{
            let mut m=s.model.lock().await;
            assert_eq!(args["save"],true);
            if m.target_open.as_ref().is_some_and(|p| args["name"]==*p) {
                m.target_open=None;
            } else {
                assert!(m.target_open.is_none());
                assert_eq!(args["name"],m.opened.as_ref().unwrap().as_str());
                m.opened=None;
            }
            m.close_calls+=1;
            Json(json!({"closed_count":1}))
        })).with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = Engine::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "",
        &[],
    )
    .unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let pool = ProjectPool::connect(vec![engine]).await.unwrap();
    let projects = pool.list_projects("", "").await.unwrap();
    let id = projects["projects"][0]["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pool.open_project(&id).await.unwrap();
    (dir, state, pool, id, task)
}
fn spec(id: &str, project: &str) -> ProjectAnalysisJob {
    ProjectAnalysisJob {
        job_id: id.into(),
        project_id: project.into(),
        folder: "/".into(),
        max_programs: 512,
        timeout_seconds: 10,
        export_c: false,
        recover_direct_calls: false,
        recover_functions: false,
        apply_uefi_types: false,
        discover_uefi_guids: false,
        propagate_uefi_tables: false,
        link_guid_candidates: false,
        link_service_evidence: false,
        reanalyze: false,
        program_paths: Vec::new(),
        dependency_job_id: None,
        dependency_roots: Vec::new(),
        include_conditional_dependencies: false,
        resume_from: None,
        firmware_workspace_path: None,
        firmware_sha256: None,
        firmware_existing_folder: None,
        repair_compact_pe_mappings: false,
    }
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
#[tokio::test]
async fn project_sweep_preserves_ready_program_and_verifies_durable_reopen() {
    let (dir, state, pool, project, server) = setup(Model {
        saved: BTreeMap::from([("/nested/b.elf".into(), true)]),
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let first = jobs
        .start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    assert_eq!(first["state"], "accepted");
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["total"], 2);
    assert_eq!(status["project_progress"]["verified"], 2);
    assert_eq!(status["project_progress"]["non_program_files"], 1);
    let list = events(&jobs, &id);
    assert_eq!(
        list.iter()
            .filter(|v| v["event"] == "program_verified")
            .count(),
        2
    );
    assert_eq!(list.last().unwrap()["event"], "summary");
    let persisted: Value = serde_json::from_slice(
        &std::fs::read(dir.path().join("analyzer-jobs").join(format!("{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(persisted["project_progress"]["verified"], 2);
    assert_eq!(
        jobs.start_project_analysis(&pool, spec(&id, &project))
            .await
            .unwrap()["state"],
        "succeeded"
    );
    let mut changed = spec(&id, &project);
    changed.folder = "/nested".into();
    assert!(jobs.start_project_analysis(&pool, changed).await.is_err());
    let model = state.model.lock().await;
    assert_eq!(model.analyze_calls, ["/a.elf"]);
    assert_eq!(model.close_calls, 4);
    assert_eq!(model.save_calls, 4);
    assert!(model.opened.is_none());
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
    jobs.start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["verified"], 0);
    assert!(status["error"].as_str().unwrap().contains("save failure"));
    let model = state.model.lock().await;
    assert_eq!(model.opened.as_deref(), Some("/a.elf"));
    assert_eq!(model.close_calls, 0);
    assert_eq!(model.analyze_calls, ["/a.elf"]);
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
    tokio::time::timeout(Duration::from_secs(5), state.started.notified())
        .await
        .unwrap_or_else(|e| {
            panic!(
                "Analysis did not start: {e}; status={}; events={:?}",
                jobs.status(&id).unwrap(),
                events(&jobs, &id)
            )
        });
    let prefix = jobs.read(&id, 0, 65536).unwrap();
    assert_eq!(prefix["eof"], false);
    assert!(jobs.ensure_project_available(&project).is_err());
    assert_eq!(jobs.cancel(&id).unwrap()["cancel_requested"], true);
    state.release.notify_one();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "cancelled", "{status}");
    assert_eq!(status["native_termination_confirmed"], true);
    assert_eq!(status["project_progress"]["verified"], 1);
    let complete = jobs.read(&id, 0, 65536).unwrap();
    assert!(
        complete["output"]
            .as_str()
            .unwrap()
            .starts_with(prefix["output"].as_str().unwrap())
    );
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
    jobs.start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["failed"], 1);
    assert_eq!(status["project_progress"]["skipped"], 1);
    assert!(state.model.lock().await.analyze_calls.is_empty());
    server.abort();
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
    jobs.start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["failed"], 1);
    assert_eq!(status["project_progress"]["verified"], 1);
    let list = events(&jobs, &id);
    let failed = list
        .iter()
        .find(|e| e["event"] == "program_failed")
        .unwrap();
    assert_eq!(failed["path"], "/a.elf");
    assert_eq!(failed["partial_state_saved_verified"], true);
    assert_eq!(failed["analysis_complete"], false);
    let model = state.model.lock().await;
    assert_eq!(model.analyze_calls, ["/a.elf", "/nested/b.elf"]);
    assert!(!model.saved["/a.elf"]);
    assert!(model.saved["/nested/b.elf"]);
    assert!(model.opened.is_none());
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
    jobs.start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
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
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let status = terminal(&jobs, &id).await;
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
    jobs.start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "outcome_unknown", "{status}");
    assert_eq!(status["native_termination_confirmed"], false);
    assert_eq!(status["project_progress"]["verified"], 0);
    assert!(jobs.ensure_project_available(&project).is_err());
    let m = state.model.lock().await;
    assert_eq!(m.analyze_calls, ["/a.elf"]);
    assert_eq!(m.close_calls, 0);
    server.abort();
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
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "outcome_unknown", "{status}");
    assert_eq!(
        jobs.start_project_analysis(&pool, args).await.unwrap()["state"],
        "outcome_unknown"
    );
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
    jobs.start_project_analysis(&pool, spec(&id, &project))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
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

#[tokio::test]
async fn project_c_export_has_per_function_records_and_resume_reuses_verified_artifacts() {
    let (dir, state, pool, project, server) = setup(Model::default()).await;
    let transfers = exports(&dir);
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.export_c = true;
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["export_complete"], 2);
    assert_eq!(status["project_progress"]["functions_succeeded"], 6);
    let report = jobs
        .verify_project_analysis(&project, &id, &transfers)
        .await
        .unwrap();
    assert_eq!(report["complete_requested_scope"], true, "{report}");
    assert_eq!(report["artifacts_verified"], 2);
    assert_eq!(report["functions_verified"], 6);
    assert_eq!(report["current_native_state_verified"], false);
    assert!(
        jobs.verify_project_analysis("different-project", &id, &transfers)
            .await
            .is_err()
    );
    let list = events(&jobs, &id);
    let manifest = list
        .iter()
        .find(|e| e["event"] == "program_verified")
        .unwrap();
    let artifact = &manifest["export"]["artifact"];
    assert_eq!(artifact["readback_verified"], true);
    let artifact_path = dir
        .path()
        .join("workspace")
        .join(artifact["workspace_path"].as_str().unwrap());
    let bytes = std::fs::read(&artifact_path).unwrap();
    assert_eq!(
        artifact["sha256"],
        format!("{:x}", sha2::Sha256::digest(&bytes))
    );
    let rows: Vec<Value> = std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.iter().filter(|v| v["event"] == "function").count(), 3);
    assert!(
        rows.iter()
            .any(|v| v["address"] == "code:0030" && v["status"] == "succeeded")
    );
    assert_eq!(state.model.lock().await.decompile_calls, 6);
    let next = Uuid::new_v4().to_string();
    args.job_id = next.clone();
    args.resume_from = Some(id.clone());
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    let status = terminal(&jobs, &next).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["reused"], 2);
    assert_eq!(state.model.lock().await.decompile_calls, 6);
    // Changed output is not credited; only the affected program regenerates.
    std::fs::write(&artifact_path, b"modified evidence").unwrap();
    let report = jobs
        .verify_project_analysis(&project, &id, &transfers)
        .await
        .unwrap();
    assert_eq!(report["complete_requested_scope"], false);
    assert_eq!(report["complete_c_coverage"], false);
    assert_eq!(report["artifacts_verified"], 1);
    assert_eq!(report["artifacts_unverified"], 1);
    let third = Uuid::new_v4().to_string();
    args.job_id = third.clone();
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    let status = terminal(&jobs, &third).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["reused"], 1);
    assert_eq!(state.model.lock().await.decompile_calls, 9);
    // Changed persistent identity invalidates both cached results.
    state.model.lock().await.identity_revision = 1;
    let fourth = Uuid::new_v4().to_string();
    args.job_id = fourth.clone();
    args.resume_from = Some(third);
    jobs.start_project_analysis_with_export(&pool, args, Some(transfers))
        .await
        .unwrap();
    let status = terminal(&jobs, &fourth).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["reused"], 0);
    assert_eq!(state.model.lock().await.decompile_calls, 15);
    server.abort();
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
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["verified"], 2);
    assert_eq!(status["project_progress"]["export_incomplete"], 2);
    let report = jobs
        .verify_project_analysis(&project, &id, &transfers)
        .await
        .unwrap();
    assert_eq!(report["complete_requested_scope"], false);
    assert_eq!(report["artifacts_verified"], 0);
    assert_eq!(report["artifacts_unverified"], 2);
    assert_eq!(status["project_progress"]["functions_succeeded"], 4);
    assert_eq!(status["project_progress"]["functions_failed"], 2);
    assert_eq!(state.model.lock().await.decompile_calls, 6);
    assert!(state.model.lock().await.opened.is_none());
    server.abort();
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
    let list = events(&jobs, &id);
    assert_eq!(
        list.iter()
            .filter(|e| e["event"] == "recovery_started")
            .count(),
        2
    );
    assert_eq!(
        list.iter()
            .filter(|e| e["event"] == "program_verified"
                && e["direct_call_recovery"]["converged"] == true)
            .count(),
        2
    );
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
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let status = terminal(&jobs, &id).await;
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
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(state.model.lock().await.recovery_calls, 2);
    assert_eq!(status["project_progress"]["recovery_incomplete"], 2);
    server.abort();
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
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    assert_eq!(terminal(&jobs, &first).await["state"], "failed");
    state.model.lock().await.decompile_failure = false;
    let next = Uuid::new_v4().to_string();
    args.job_id = next.clone();
    args.resume_from = Some(first);
    jobs.start_project_analysis_with_export(&pool, args, Some(transfers))
        .await
        .unwrap();
    let status = terminal(&jobs, &next).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["functions_reused"], 4);
    assert_eq!(status["project_progress"]["functions_succeeded"], 6);
    assert_eq!(state.model.lock().await.decompile_calls, 8);
    server.abort();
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
    let status = terminal(&jobs, &first).await;
    assert_eq!(status["state"], "outcome_unknown", "{status}");
    assert_eq!(status["native_termination_confirmed"], false);
    let list = events(&jobs, &first);
    let event = list
        .iter()
        .find(|e| e["event"] == "program_export_checkpoint")
        .unwrap();
    let artifact = &event["export"]["artifact"];
    assert_eq!(artifact["coverage"]["succeeded"], 1);
    assert_eq!(artifact["coverage"]["unknown"], 1);
    assert_eq!(artifact["coverage"]["not_attempted"], 1);
    let path = dir
        .path()
        .join("workspace")
        .join(artifact["workspace_path"].as_str().unwrap());
    assert_eq!(
        artifact["sha256"],
        format!("{:x}", sha2::Sha256::digest(std::fs::read(path).unwrap()))
    );
    args.job_id = Uuid::new_v4().to_string();
    args.resume_from = Some(first);
    assert!(
        jobs.start_project_analysis_with_export(&pool, args, Some(transfers))
            .await
            .is_err()
    );
    assert_eq!(state.model.lock().await.decompile_calls, 2);
    server.abort();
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
    let mut args = spec(&id, &project);
    args.program_paths = vec!["/nested/b.elf".into()];
    args.max_programs = 1;
    args.reanalyze = true;
    args.recover_functions = true;
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["total"], 1);
    assert_eq!(status["project_progress"]["recovered_functions"], 1);
    assert_eq!(
        state.model.lock().await.analyze_calls,
        vec!["/nested/b.elf"]
    );
    let list = events(&jobs, &id);
    assert!(list.iter().any(|e| e["event"] == "program_verified"
        && e["direct_call_recovery"]["created_entries"][0]["entry"] == "code:0030"));
    server.abort();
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
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    let status = terminal(&jobs, &first).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["guid_candidate_pairs"], 2);
    assert_eq!(status["project_progress"]["guid_candidate_relations"], 2);
    let closure = jobs
        .firmware_dependency_closure(&project, &first, &["/a.elf".into()])
        .unwrap();
    assert_eq!(closure["dependency_paths"], json!(["/a.elf"]));
    assert_eq!(closure["guid_candidates_excluded"], 2);
    assert_eq!(closure["semantic_complete"], false);
    let list = events(&jobs, &first);
    let last_link = list
        .iter()
        .rposition(|e| e["event"] == "guid_candidate_pair_verified")
        .unwrap();
    let first_export = list
        .iter()
        .position(|e| e["event"] == "decompile_started")
        .unwrap();
    assert!(last_link < first_export);
    state.model.lock().await.guid_overlap = false;
    let next = Uuid::new_v4().to_string();
    args.job_id = next.clone();
    jobs.start_project_analysis_with_export(&pool, args, Some(transfers))
        .await
        .unwrap();
    let status = terminal(&jobs, &next).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["guid_candidate_pairs"], 2);
    assert_eq!(status["project_progress"]["guid_candidate_relations"], 0);
    let m = state.model.lock().await;
    assert_eq!(m.guid_readbacks, 4);
    assert!(m.opened.is_none() && m.target_open.is_none());
    server.abort();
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
    let mut args = spec(&id, &project);
    args.export_c = true;
    args.link_guid_candidates = true;
    args.link_service_evidence = true;
    jobs.start_project_analysis_with_export(&pool, args, Some(transfers))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["static_service_observations"], 2);
    assert_eq!(status["project_progress"]["static_service_dependencies"], 1);
    let closure = jobs
        .firmware_dependency_closure(&project, &id, &["/a.elf".into()])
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
    let reverse = jobs
        .firmware_dependency_closure(&project, &id, &["/nested/b.elf".into()])
        .unwrap();
    assert_eq!(reverse["dependency_paths"], json!(["/nested/b.elf"]));
    assert!(
        jobs.firmware_dependency_closure(&project, &id, &["/missing.elf".into()])
            .is_err()
    );
    assert!(
        jobs.firmware_dependency_closure("different-project", &id, &["/a.elf".into()])
            .is_err()
    );
    let list = events(&jobs, &id);
    assert!(
        list.iter()
            .rposition(|e| e["event"] == "service_dependency_pair_verified")
            .unwrap()
            < list
                .iter()
                .position(|e| e["event"] == "decompile_started")
                .unwrap()
    );
    assert_eq!(state.model.lock().await.service_readbacks, 2);
    server.abort();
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
    let source = Uuid::new_v4().to_string();
    let mut relation = spec(&source, &project);
    relation.link_guid_candidates = true;
    relation.link_service_evidence = true;
    jobs.start_project_analysis(&pool, relation).await.unwrap();
    assert_eq!(terminal(&jobs, &source).await["state"], "succeeded");

    // Explicit native imports alone do not include the conditional PPI
    // consumer; the stored graph and root produce a one-program scope.
    let explicit = Uuid::new_v4().to_string();
    let mut selected = spec(&explicit, &project);
    selected.dependency_job_id = Some(source.clone());
    selected.dependency_roots = vec!["/a.elf".into()];
    let accepted = jobs.start_project_analysis(&pool, selected).await.unwrap();
    let paths = &accepted["dependency_selection"]["program_paths"];
    assert_eq!(paths, &json!(["/a.elf"]));
    assert_eq!(accepted["dependency_selection"]["source_job_id"], source);
    let status = terminal(&jobs, &explicit).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["total"], 1);
    assert_eq!(status["project_progress"]["verified"], 1);

    // Caller explicitly includes conditionally evidenced edges.
    let derived = Uuid::new_v4().to_string();
    let mut selected = spec(&derived, &project);
    selected.dependency_job_id = Some(source.clone());
    selected.dependency_roots = vec!["/a.elf".into()];
    selected.include_conditional_dependencies = true;
    selected.export_c = true;
    let accepted = jobs
        .start_project_analysis_with_export(&pool, selected.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    assert_eq!(
        accepted["dependency_selection"]["program_paths"],
        json!(["/a.elf", "/nested/b.elf"])
    );
    assert_eq!(
        accepted["dependency_selection"]["include_conditional_dependencies"],
        true
    );
    assert_eq!(
        accepted["dependency_selection"]["source_scope_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(
        accepted["dependency_selection"]["source_journal_sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert_eq!(
        terminal(&jobs, &derived).await["project_progress"]["export_complete"],
        2
    );
    let calls = state.model.lock().await.decompile_calls;

    // Original relation journal is now deliberately unavailable. Identical
    // UUID retries and derived resume must use saved snapshot, not recompute.
    let digest = jobs.status(&source).unwrap()["output_sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        jobs.discard_output(&source, &digest).unwrap()["output_discarded"],
        true
    );
    assert!(
        jobs.firmware_dependency_closure(&project, &source, &["/a.elf".into()])
            .is_err()
    );
    let identical = jobs
        .start_project_analysis_with_export(&pool, selected.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    assert_eq!(identical["job_id"], derived);
    assert_eq!(
        identical["dependency_selection"]["program_paths"],
        json!(["/a.elf", "/nested/b.elf"])
    );
    let resume = Uuid::new_v4().to_string();
    selected.job_id = resume.clone();
    selected.resume_from = Some(derived.clone());
    let accepted = jobs
        .start_project_analysis_with_export(&pool, selected.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    assert_eq!(
        accepted["dependency_selection"]["program_paths"],
        json!(["/a.elf", "/nested/b.elf"])
    );
    let resumed = terminal(&jobs, &resume).await;
    assert_eq!(resumed["state"], "succeeded", "{resumed}");
    assert_eq!(resumed["project_progress"]["reused"], 2);
    assert_eq!(state.model.lock().await.decompile_calls, calls);
    let persisted = std::fs::read_to_string(
        dir.path()
            .join("analyzer-jobs")
            .join(format!("{resume}.json")),
    )
    .unwrap();
    let persisted: Value = serde_json::from_str(&persisted).unwrap();
    assert_eq!(
        persisted["dependency_selection"]["program_paths"],
        json!(["/a.elf", "/nested/b.elf"])
    );
    assert_eq!(persisted["dependency_selection"]["source_job_id"], source);

    // Mutated selection cannot be applied to a verified resume.
    let mut wrong = selected;
    wrong.job_id = Uuid::new_v4().to_string();
    wrong.dependency_roots = vec!["/nested/b.elf".into()];
    assert!(
        jobs.start_project_analysis_with_export(&pool, wrong, Some(transfers))
            .await
            .is_err()
    );
    server.abort();
    drop(jobs);
    let reopened = Jobs::open(dir.path(), None, false).unwrap();
    assert_eq!(
        reopened.status(&resume).unwrap()["dependency_selection"]["program_paths"],
        json!(["/a.elf", "/nested/b.elf"])
    );
}

#[tokio::test]
async fn dependency_closure_selection_rejects_unverified_scope_before_dispatch() {
    let (dir, state, pool, project, server) = setup(Model {
        guid_overlap: true,
        ..Default::default()
    })
    .await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let source = Uuid::new_v4().to_string();
    let mut original = spec(&source, &project);
    original.link_guid_candidates = true;
    original.link_service_evidence = true;
    jobs.start_project_analysis(&pool, original).await.unwrap();
    assert_eq!(terminal(&jobs, &source).await["state"], "succeeded");

    let mut candidate = spec(&Uuid::new_v4().to_string(), &project);
    candidate.dependency_job_id = Some(source.clone());
    candidate.dependency_roots = vec!["/a.elf".into()];
    candidate.include_conditional_dependencies = true;
    candidate.max_programs = 1;
    assert!(
        jobs.start_project_analysis(&pool, candidate.clone())
            .await
            .is_err()
    );

    candidate.max_programs = 4;
    candidate.project_id = "unrelated-project".into();
    assert!(
        jobs.start_project_analysis(&pool, candidate.clone())
            .await
            .is_err()
    );
    candidate.project_id = project.clone();
    candidate.dependency_roots = vec!["/missing.elf".into()];
    assert!(
        jobs.start_project_analysis(&pool, candidate.clone())
            .await
            .is_err()
    );
    candidate.dependency_roots = vec!["/a.elf".into()];
    candidate.folder = "/nested".into();
    assert!(
        jobs.start_project_analysis(&pool, candidate.clone())
            .await
            .is_err()
    );
    candidate.folder = "/".into();
    candidate.program_paths = vec!["/a.elf".into()];
    assert!(
        jobs.start_project_analysis(&pool, candidate.clone())
            .await
            .is_err()
    );
    candidate.program_paths.clear();
    candidate.dependency_roots.push("/a.elf".into());
    assert!(
        jobs.start_project_analysis(&pool, candidate.clone())
            .await
            .is_err()
    );
    candidate.dependency_roots = vec!["/a.elf".into()];
    candidate.dependency_job_id = Some(Uuid::new_v4().to_string());
    assert!(
        jobs.start_project_analysis(&pool, candidate.clone())
            .await
            .is_err()
    );
    candidate.dependency_job_id = Some(source);
    candidate.firmware_existing_folder = Some("/firmware".into());
    assert!(jobs.start_project_analysis(&pool, candidate).await.is_err());
    // No negative selection may acquire an analysis lease or rewrite modules.
    let m = state.model.lock().await;
    assert!(m.opened.is_none() && m.target_open.is_none());
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn crash_snapshot_resumes_only_durable_prefix_after_generation_proof() {
    use briareus_ghidra::supervisor::Supervisor;
    let (dir, state, pool, project, server) = setup(Model {
        block_second_decompile: true,
        ..Default::default()
    })
    .await;
    let transfers = exports(&dir);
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
    let supervisor = Supervisor::new(dir.path()).unwrap();
    let jobs = Jobs::open(dir.path(), Some(supervisor.clone()), false).unwrap();
    let first = Uuid::new_v4().to_string();
    let mut args = spec(&first, &project);
    args.export_c = true;
    args.program_paths = vec!["/a.elf".into()];
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfers.clone()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(8), state.decompile_started.notified())
        .await
        .unwrap();
    let path = dir
        .path()
        .join("analyzer-jobs")
        .join(format!("{first}.json"));
    let crash = std::fs::read(&path).unwrap();
    let saved: Value = serde_json::from_slice(&crash).unwrap();
    let prefix = &saved["durable_export"]["export"]["artifact"];
    assert_eq!(prefix["durable_prefix"], true);
    assert_eq!(prefix["coverage"]["succeeded"], 1);
    let artifact = dir
        .path()
        .join("workspace")
        .join(prefix["workspace_path"].as_str().unwrap());
    let size = prefix["size_bytes"].as_u64().unwrap() as usize;
    let bytes = std::fs::read(&artifact).unwrap();
    assert_eq!(bytes.len(), size);
    assert_eq!(
        prefix["sha256"],
        format!("{:x}", sha2::Sha256::digest(&bytes))
    );
    // Simulate process death at this precise durable snapshot, with a later
    // uncommitted file tail. Let the original fixture finish first; no live
    // journal is overwritten, and the next generation is explicitly proven.
    state.model.lock().await.block_second_decompile = false;
    state.decompile_release.notify_one();
    assert_eq!(terminal(&jobs, &first).await["state"], "succeeded");
    drop(jobs);
    let mut reopened = None;
    for _ in 0..50 {
        if let Ok(j) = Jobs::open(dir.path(), Some(supervisor.clone()), false) {
            reopened = Some(j);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    drop(reopened.expect("journal lock released"));
    assert!(std::fs::metadata(&artifact).unwrap().len() > size as u64);
    std::fs::write(&path, crash).unwrap();
    let reopened = Jobs::open(dir.path(), Some(supervisor), false).unwrap();
    let status = reopened.status(&first).unwrap();
    assert_eq!(status["state"], "outcome_unknown");
    assert_eq!(status["native_termination_confirmed"], false);
    let next = Uuid::new_v4().to_string();
    args.job_id = next.clone();
    args.resume_from = Some(first.clone());
    assert!(
        reopened
            .start_project_analysis_with_export(&pool, args.clone(), Some(transfers.clone()))
            .await
            .is_err()
    );
    std::fs::write(pid_path, "101\n").unwrap();
    reopened.reconcile_restart().unwrap();
    reopened
        .start_project_analysis_with_export(&pool, args, Some(transfers))
        .await
        .unwrap();
    let status = terminal(&reopened, &next).await;
    assert_eq!(status["state"], "succeeded", "{status}");
    assert_eq!(status["project_progress"]["functions_reused"], 1);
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

#[tokio::test]
async fn firmware_job_stages_once_scopes_analysis_and_revalidates_reuse() {
    let (dir, fixture, pool, project, _task) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let (mut args, transfer) = firmware_spec(&dir, &id, &project);
    args.export_c = true;
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer.clone()))
        .await
        .unwrap();
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "succeeded", "{result}");
    assert_eq!(result["project_progress"]["firmware_imported"], 2);
    assert_eq!(result["project_progress"]["verified"], 2);
    let proof = jobs
        .verify_project_analysis(&project, &id, &transfer)
        .await
        .unwrap();
    assert_eq!(proof["firmware_source_scope_verified"], true, "{proof}");
    assert_eq!(proof["complete_requested_scope"], true, "{proof}");
    assert_eq!(proof["artifacts_verified"], 2);
    let output = events(&jobs, &id);
    assert_eq!(
        output
            .iter()
            .filter(|e| e["event"] == "firmware_section_verified")
            .count(),
        2
    );
    assert_eq!(output.last().unwrap()["corpus_complete"], false);
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer.clone()))
        .await
        .unwrap();
    {
        let m = fixture.model.lock().await;
        assert_eq!(m.firmware_stage_calls, 1);
        assert_eq!(m.firmware_cleanup_calls, 1);
        assert_eq!(m.firmware_import_calls, 2);
        assert_eq!(m.analyze_calls.len(), 2);
        assert!(m.analyze_calls.iter().all(|p| p.starts_with("/firmware/")));
    }
    args.job_id = Uuid::new_v4().to_string();
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer))
        .await
        .unwrap();
    let result = terminal(&jobs, &args.job_id).await;
    assert_eq!(result["state"], "succeeded", "{result}");
    assert_eq!(result["project_progress"]["firmware_reused"], 2);
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_stage_calls, 2);
    assert_eq!(m.firmware_cleanup_calls, 2);
    assert_eq!(m.analyze_calls.len(), 2);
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
    jobs.start_project_analysis_with_export(&pool, args, Some(transfer))
        .await
        .unwrap();
    let result = terminal(&jobs, &id).await;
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
    jobs.start_project_analysis_with_export(&pool, args, Some(transfer))
        .await
        .unwrap();
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "outcome_unknown", "{result}");
    assert_eq!(result["native_termination_confirmed"], false);
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_import_calls, 1);
    assert_eq!(m.firmware_cleanup_calls, 0);
    assert!(m.analyze_calls.is_empty());
}

#[tokio::test]
async fn firmware_job_rejects_digest_and_overlimit_before_import() {
    let (dir, fixture, pool, project, _task) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let (mut args, transfer) = firmware_spec(&dir, &id, &project);
    let original = args.firmware_sha256.clone();
    args.firmware_sha256 = Some("0".repeat(64));
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer.clone()))
        .await
        .unwrap();
    assert_eq!(terminal(&jobs, &id).await["state"], "failed");
    assert_eq!(fixture.model.lock().await.firmware_stage_calls, 0);
    args.job_id = Uuid::new_v4().to_string();
    args.firmware_sha256 = original;
    args.max_programs = 1;
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer))
        .await
        .unwrap();
    assert_eq!(terminal(&jobs, &args.job_id).await["state"], "failed");
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_stage_calls, 1);
    assert_eq!(m.firmware_cleanup_calls, 1);
    assert_eq!(m.firmware_import_calls, 0);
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
    tokio::time::timeout(Duration::from_secs(10), fixture.started.notified())
        .await
        .unwrap();
    jobs.cancel(&id).unwrap();
    fixture.release.notify_one();
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "cancelled", "{result}");
    assert_eq!(result["project_progress"]["firmware_imported"], 1);
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_import_calls, 1);
    assert_eq!(m.firmware_cleanup_calls, 1);
    assert!(m.analyze_calls.is_empty());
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
    jobs.start_project_analysis_with_export(&pool, args, Some(transfer))
        .await
        .unwrap();
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "failed", "{result}");
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("identity differs")
    );
    assert_eq!(result["project_progress"]["firmware_imported"], 2);
    let m = fixture.model.lock().await;
    assert!(m.analyze_calls.is_empty());
    assert!(m.opened.is_some());
}

#[tokio::test]
async fn uefi_typing_is_verified_after_save_and_before_recovery_export() {
    let (dir, fixture, pool, project, _task) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.apply_uefi_types = true;
    args.recover_direct_calls = true;
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "succeeded", "{result}");
    assert_eq!(result["project_progress"]["uefi_typing_verified"], 2);
    assert_eq!(result["project_progress"]["uefi_typing_changed"], 2);
    let output = events(&jobs, &id);
    assert_eq!(
        output
            .iter()
            .filter(|v| v["event"] == "program_verified" && v["uefi_typing"]["complete"] == true)
            .count(),
        2
    );
    let m = fixture.model.lock().await;
    assert_eq!(
        m.typing_calls,
        [
            ("/a.elf".into(), false),
            ("/a.elf".into(), true),
            ("/nested/b.elf".into(), false),
            ("/nested/b.elf".into(), true)
        ]
    );
    assert_eq!(m.recovery_calls, 2);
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
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "failed", "{result}");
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
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "outcome_unknown", "{result}");
    assert_eq!(result["native_termination_confirmed"], false);
    let m = fixture.model.lock().await;
    assert_eq!(m.typing_calls.len(), 1);
    assert_eq!(m.analyze_calls.len(), 1);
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
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "failed", "{result}");
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("signature changed")
    );
    assert_eq!(result["project_progress"]["uefi_typing_verified"], 0);
    let m = fixture.model.lock().await;
    assert_eq!(m.typing_calls.len(), 2);
    assert_eq!(m.analyze_calls.len(), 1);
    assert!(m.opened.is_some());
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
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "failed", "{result}");
    assert_eq!(result["project_progress"]["verified"], 2);
    assert_eq!(result["project_progress"]["guid_discovery_verified"], 1);
    assert_eq!(result["project_progress"]["guid_discovery_incomplete"], 1);
    assert_eq!(result["project_progress"]["guid_discovery_created"], 2);
    assert_eq!(result["project_progress"]["guid_discovery_blocked"], 1);
    let m = fixture.model.lock().await;
    assert_eq!(
        m.guid_discovery_calls,
        [
            ("/a.elf".into(), false),
            ("/a.elf".into(), true),
            ("/nested/b.elf".into(), false),
            ("/nested/b.elf".into(), true)
        ]
    );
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
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "failed", "{result}");
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("GUID evidence changed")
    );
    assert_eq!(result["project_progress"]["guid_discovery_created"], 0);
    let m = fixture.model.lock().await;
    assert_eq!(m.guid_discovery_calls.len(), 2);
    assert!(m.opened.is_some());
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
async fn integrated_uefi_stages_run_under_one_job() {
    let (dir, state, pool, project, server) = setup(Model::default()).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    let mut args = spec(&id, &project);
    args.apply_uefi_types = true;
    args.propagate_uefi_tables = true;
    args.discover_uefi_guids = true;
    args.recover_direct_calls = true;
    jobs.start_project_analysis(&pool, args).await.unwrap();
    let status = terminal(&jobs, &id).await;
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

#[tokio::test]
async fn existing_firmware_job_never_imports_and_rebinds_idempotently() {
    let (dir, fixture, pool, project, _task) = setup(existing_firmware_model(false)).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let (mut args, transfer) = firmware_spec(&dir, &Uuid::new_v4().to_string(), &project);
    args.firmware_existing_folder = Some("/legacy".into());
    for repeat in [false, true] {
        jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer.clone()))
            .await
            .unwrap();
        let result = terminal(&jobs, &args.job_id).await;
        assert_eq!(result["state"], "succeeded", "{result}");
        assert_eq!(result["project_progress"]["firmware_bound_existing"], 2);
        assert_eq!(
            result["project_progress"]["firmware_provenance_changed"],
            if repeat { 0 } else { 2 }
        );
        assert_eq!(result["project_progress"]["verified"], 2);
        assert!(
            events(&jobs, &args.job_id)
                .iter()
                .any(|e| e["event"] == "firmware_existing_preflight" && e["matched_programs"] == 2)
        );
        args.job_id = Uuid::new_v4().to_string();
    }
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
    jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer))
        .await
        .unwrap();
    let result = terminal(&jobs, &args.job_id).await;
    assert_eq!(result["state"], "failed", "{result}");
    assert_eq!(result["project_progress"]["firmware_bound_existing"], 2);
    assert_eq!(
        result["project_progress"]["firmware_mapping_unavailable"],
        1
    );
    assert_eq!(result["project_progress"]["verified"], 1);
    assert!(
        events(&jobs, &args.job_id)
            .iter()
            .any(|e| e["event"] == "program_skipped"
                && e["reason"] == "no_initialized_executable_mapping")
    );
    let m = fixture.model.lock().await;
    assert_eq!(m.firmware_import_calls, 0);
    assert!(m.analyze_calls.is_empty());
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
    for repeat in [false, true] {
        jobs.start_project_analysis_with_export(&pool, args.clone(), Some(transfer.clone()))
            .await
            .unwrap();
        let result = terminal(&jobs, &args.job_id).await;
        assert_eq!(result["state"], "succeeded", "{result}");
        assert_eq!(
            result["project_progress"]["firmware_mapping_repaired"],
            if repeat { 0 } else { 1 }
        );
        assert_eq!(
            result["project_progress"]["firmware_mapping_unavailable"],
            0
        );
        assert_eq!(result["project_progress"]["verified"], 2);
        assert_eq!(
            events(&jobs, &args.job_id)
                .iter()
                .filter(
                    |e| e["event"] == "firmware_section_verified" && e["mapping_repaired"] == true
                )
                .count(),
            if repeat { 0 } else { 1 }
        );
        args.job_id = Uuid::new_v4().to_string();
    }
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
