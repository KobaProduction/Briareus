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
    block_analysis: bool,
    malformed_analysis: bool,
    readonly: bool,
    decompile_calls: usize,
    decompile_failure: bool,
    identity_revision: u64,
    recovery_calls: usize,
}
#[derive(Default)]
struct Fixture {
    model: Mutex<Model>,
    started: Notify,
    release: Notify,
}
fn file(path: &str, read_only: bool) -> Value {
    json!({"name":path.rsplit('/').next().unwrap(),"path":path,"content_type":"Program","version":1,"is_read_only":read_only})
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
            Json(if folder=="/" {json!({"current_folder":"/","folders":["nested"],"files":[file("/a.elf",false),{"name":"note","path":"/note","content_type":"Text"}]})}
                else {json!({"current_folder":"/nested","folders":[],"files":[file("/nested/b.elf",m.readonly)]})})
        }))
        .route("/list_open_programs",get(|State(s):State<Arc<Fixture>>|async move{
            let m=s.model.lock().await;
            let programs:Vec<_>=m.opened.iter().map(|p|json!({"path":p,"name":"internal.elf"})).collect();
            Json(json!({"programs":programs}))
        }))
        .route("/open_program",get(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>|async move{
            let mut m=s.model.lock().await;
            let path=&q["path"];
            assert_eq!(q["auto_analyze"],"false");
            assert!(m.opened.is_none());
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
            Json(json!({"name":"internal.elf","path":path,"source_sha256":"a".repeat(64),
                "domain_file_id":path,"domain_file_version":1,"domain_file_last_modified_ms":100+m.identity_revision,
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
            Json(if m.decompile_failure && name=="second"{json!({"error":"fixture decompile failed"})}
                else{json!({"name":name,"address":address,"decompiled":format!("int {name}(void) {{ return 42; }}")})})
        }))
        .route("/recover_direct_call_functions",post(|State(s):State<Arc<Fixture>>,Query(q):Query<BTreeMap<String,String>>,Json(args):Json<Value>|async move{
            assert_eq!(q["program"],"internal.elf");
            assert_eq!(args["dry_run"],false);
            s.model.lock().await.recovery_calls+=1;
            Json(json!({"success":true,"program":"internal.elf","dry_run":false,"created":0,"converged":true,
                "bounded":false,"evidence_kind":"decoded_direct_call","results":[]}))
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
            assert_eq!(args["name"],m.opened.as_ref().unwrap().as_str());
            m.opened=None;m.close_calls+=1;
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
        resume_from: None,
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
    .unwrap()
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
        .unwrap();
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
    let list = events(&jobs, &id);
    let manifest = list
        .iter()
        .find(|e| e["event"] == "program_verified")
        .unwrap();
    let artifact = &manifest["export"]["artifact"];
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
    jobs.start_project_analysis_with_export(&pool, args, Some(transfers))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    assert_eq!(status["state"], "failed", "{status}");
    assert_eq!(status["project_progress"]["verified"], 2);
    assert_eq!(status["project_progress"]["export_incomplete"], 2);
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
