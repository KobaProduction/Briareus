//! Fault injection for native staging and workspace publication.
use axum::{
    Json, Router,
    extract::State,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use briareus_ghidra::{
    engine::{Engine, EngineError},
    projects::{Project, ProjectPool},
    transfer::{ExportProgram, ImportFile, ImportFirmwareSection, InventoryFirmware, Transfers},
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tempfile::TempDir;
use tokio::sync::Mutex;

const STAGE: &str = "bbbbbbbb-1111-2222-3333-444444444444";
#[derive(Clone, Copy)]
enum Fault {
    Offset,
    UnknownImport,
    UnknownStageWrite,
    DownloadOffset,
    Success,
}
struct Fixture {
    fault: Fault,
    opened: AtomicBool,
    stage: Mutex<Value>,
    cancelled: AtomicUsize,
    imported: AtomicUsize,
    deleted: AtomicUsize,
    output: Mutex<String>,
    content: Mutex<Vec<u8>>,
}

async fn setup(
    fault: Fault,
) -> (
    Arc<Fixture>,
    ProjectPool,
    String,
    tokio::task::JoinHandle<()>,
) {
    let state = Arc::new(Fixture {
        fault,
        opened: AtomicBool::new(false),
        stage: Mutex::new(Value::Null),
        cancelled: AtomicUsize::new(0),
        imported: AtomicUsize::new(0),
        deleted: AtomicUsize::new(0),
        output: Mutex::new(String::new()),
        content: Mutex::new(Vec::new()),
    });
    let router=Router::new()
        .route("/list_projects",get(||async {Json(json!([{"name":"fixture","path":"/projects/fixture.gpr"}]))}))
        .route("/get_project_info",get(|State(s):State<Arc<Fixture>>|async move {Json(json!({"has_project":s.opened.load(Ordering::SeqCst),"project_name":"fixture"}))}))
        .route("/open_project",post(|State(s):State<Arc<Fixture>>|async move {s.opened.store(true,Ordering::SeqCst);Json(json!({"success":true,"project":"fixture"}))}))
        .route("/artifact_stage_begin",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move {
            *s.stage.lock().await=args.clone();
            Json(json!({"stage_id":STAGE,"chunk_bytes":1024,"next_offset":0,"expected_size":args["size_bytes"]}))
        }))
        .route("/artifact_stage_write",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move {
            use base64::{Engine as _,engine::general_purpose::STANDARD};
            let bytes=STANDARD.decode(args["data_base64"].as_str().unwrap()).unwrap();
            let len=bytes.len() as u64;
            s.content.lock().await.extend_from_slice(&bytes);
            if matches!(s.fault,Fault::UnknownStageWrite) {return Json(json!("incomplete response"));}
            let next=args["offset"].as_u64().unwrap()+len;
            Json(json!({"stage_id":STAGE,"next_offset":if matches!(s.fault,Fault::Offset){next+1}else{next}}))
        }))
        .route("/artifact_stage_finish",post(|State(s):State<Arc<Fixture>>|async move {
            let args=s.stage.lock().await;
            Json(json!({"stage_id":STAGE,"next_offset":args["size_bytes"],"sha256":args["sha256"],
                "committed":true,"path":format!("/artifacts/.koba-stage/{STAGE}/input.bin")}))
        }))
        .route("/artifact_stage_cancel",post(|State(s):State<Arc<Fixture>>|async move {
            s.cancelled.fetch_add(1,Ordering::SeqCst);Json(json!({"stage_id":STAGE,"cancelled":true}))
        }))
        .route("/inventory_firmware_container",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move {
            let stage=s.stage.lock().await;
            assert_eq!(args["sha256"],stage["sha256"]);
            assert_eq!(args["file_path"],format!("/artifacts/.koba-stage/{STAGE}/input.bin"));
            Json(json!({"success":true,"container_sha256":stage["sha256"],"filesystem_type":"fv",
                "native_traversal_complete":true,"corpus_complete":false,"section_count":0,"sections":[]}))
        }))
        .route("/import_firmware_section",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move {
            use sha2::{Digest,Sha256};
            let stage=s.stage.lock().await;
            assert_eq!(args["sha256"],stage["sha256"]);
            let digest=args["sha256"].as_str().unwrap();
            let key=format!("{:x}",Sha256::digest(args["section_path"].as_str().unwrap().as_bytes()));
            s.imported.fetch_add(1,Ordering::SeqCst);
            Json(json!({"success":true,"verified":true,"corpus_complete":false,"reused":false,
                "source_sha256":args["section_sha256"],"domain_file_id":"fixture-module","language":"x86:LE:64:default",
                "path":format!("/firmware/{}/{}/{}/module-{}", &digest[..32], &digest[32..], &key[..32], &key[32..])}))
        }))
        .route("/import_file",post(|State(s):State<Arc<Fixture>>|async move {
            s.imported.fetch_add(1,Ordering::SeqCst);
            let result:Response=if matches!(s.fault,Fault::UnknownImport) {
                (axum::http::StatusCode::INTERNAL_SERVER_ERROR,"outcome unknown").into_response()
            }else{Json(json!({"success":true})).into_response()};result
        }))
        .route("/get_storage_info",get(||async {Json(json!({"file_root":{"path":"/artifacts"}}))}))
        .route("/export_program",post(|State(s):State<Arc<Fixture>>,Json(args):Json<Value>|async move {
            let path=format!("{}/{}",args["output_dir"].as_str().unwrap(),args["output_name"].as_str().unwrap());
            *s.output.lock().await=path.clone();
            Json(json!({"success":true,"path":path,"size_bytes":3}))
        }))
        .route("/artifact_file_read",post(||async {
            Json(json!({"offset":0,"bytes_read":3,"next_offset":4,"size_bytes":3,"eof":true,"data_base64":"YWJj"}))
        }))
        .route("/artifact_file_delete",post(|State(s):State<Arc<Fixture>>|async move {
            s.deleted.fetch_add(1,Ordering::SeqCst);Json(json!({"deleted":true}))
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
    let id = Project {
        name: "fixture".into(),
        path: "/projects/fixture.gpr".into(),
    }
    .id()
    .unwrap();
    pool.open_project(&id).await.unwrap();
    (state, pool, id, task)
}

fn input(id: &str, path: &str) -> ImportFile {
    ImportFile {
        project_id: id.into(),
        workspace_path: path.into(),
        project_folder: "/".into(),
        language: String::new(),
        compiler_spec: String::new(),
        auto_analyze: false,
    }
}
fn workspace() -> (TempDir, Transfers) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("input.bin"), b"abc").unwrap();
    let transfers = Transfers::new(dir.path(), 1024 * 1024).unwrap();
    (dir, transfers)
}

#[tokio::test]
async fn firmware_import_requires_inventory_digest_before_staging() {
    let (state, pool, id, task) = setup(Fault::Success).await;
    let (_dir, transfer) = workspace();
    let args = ImportFirmwareSection {
        project_id: id,
        workspace_path: "input.bin".into(),
        container_sha256: "0".repeat(64),
        section_path: "/volume/module/PE32".into(),
        section_sha256: "1".repeat(64),
    };
    assert!(matches!(
        transfer.import_firmware_section(&pool, args).await,
        Err(EngineError::Invalid(_))
    ));
    assert!(state.stage.lock().await.is_null());
    assert_eq!(state.imported.load(Ordering::SeqCst), 0);
    task.abort();
}

#[tokio::test]
async fn firmware_import_verifies_identity_and_cleans_stage() {
    let (state, pool, id, task) = setup(Fault::Success).await;
    let (_dir, transfer) = workspace();
    let inventory = transfer
        .inventory_firmware(
            &pool,
            InventoryFirmware {
                project_id: id.clone(),
                workspace_path: "input.bin".into(),
            },
        )
        .await
        .unwrap();
    let digest = inventory["sha256"].as_str().unwrap().to_owned();
    let args = ImportFirmwareSection {
        project_id: id,
        workspace_path: "input.bin".into(),
        container_sha256: digest,
        section_path: "/volume/module/PE32".into(),
        section_sha256: "1".repeat(64),
    };
    let result = transfer.import_firmware_section(&pool, args).await.unwrap();
    assert_eq!(result["result"]["verified"], true);
    assert_eq!(state.imported.load(Ordering::SeqCst), 1);
    assert_eq!(state.cancelled.load(Ordering::SeqCst), 2);
    task.abort();
}

#[tokio::test]
async fn firmware_inventory_uses_verified_workspace_stage_and_cleans_up() {
    let (state, pool, id, task) = setup(Fault::Success).await;
    let (_dir, transfer) = workspace();
    let result = transfer
        .inventory_firmware(
            &pool,
            InventoryFirmware {
                project_id: id,
                workspace_path: "input.bin".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(result["sha256"], result["result"]["container_sha256"]);
    assert_eq!(result["result"]["corpus_complete"], false);
    assert_eq!(state.cancelled.load(Ordering::SeqCst), 1);
    assert_eq!(state.imported.load(Ordering::SeqCst), 0);
    task.abort();
}

#[tokio::test]
async fn rejected_chunk_is_cleaned_without_importing() {
    let (state, pool, id, task) = setup(Fault::Offset).await;
    let (_dir, transfer) = workspace();
    assert!(matches!(
        transfer.import_file(&pool, input(&id, "input.bin")).await,
        Err(EngineError::InvalidResponse)
    ));
    assert_eq!(state.imported.load(Ordering::SeqCst), 0);
    assert_eq!(state.cancelled.load(Ordering::SeqCst), 1);
    assert_eq!(pool.session_info(&id).await.unwrap()["session"], "active");
    task.abort();
}

#[tokio::test]
async fn ambiguous_import_retains_stage_and_quarantines_worker() {
    let (state, pool, id, task) = setup(Fault::UnknownImport).await;
    let (_dir, transfer) = workspace();
    let error = transfer
        .import_file(&pool, input(&id, "input.bin"))
        .await
        .unwrap_err();
    assert!(matches!(&error, EngineError::TransferIncomplete(_)));
    assert!(error.to_string().contains(STAGE));
    assert_eq!(state.imported.load(Ordering::SeqCst), 1);
    assert_eq!(state.cancelled.load(Ordering::SeqCst), 0);
    assert_eq!(
        pool.session_info(&id).await.unwrap()["session"],
        "uncertain"
    );
    task.abort();
}

#[tokio::test]
async fn malformed_download_never_publishes_or_deletes_export() {
    let (state, pool, id, task) = setup(Fault::DownloadOffset).await;
    let (dir, transfer) = workspace();
    let error = transfer
        .export_program(
            &pool,
            ExportProgram {
                project_id: id,
                program_name: "fixture".into(),
                workspace_path: "output.gzf".into(),
                overwrite: false,
            },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("native export retained"));
    assert_eq!(state.deleted.load(Ordering::SeqCst), 0);
    assert!(!dir.path().join("output.gzf").exists());
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        1,
        "temporary output must be removed"
    );
    task.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_symlink_cannot_escape_mount() {
    let (state, pool, id, task) = setup(Fault::Offset).await;
    let (dir, transfer) = workspace();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("outside.bin");
    std::fs::write(&secret, b"outside").unwrap();
    std::os::unix::fs::symlink(&secret, dir.path().join("escape.bin")).unwrap();
    assert!(
        transfer
            .import_file(&pool, input(&id, "escape.bin"))
            .await
            .is_err()
    );
    assert!(
        transfer
            .import_file(&pool, input(&id, "../outside.bin"))
            .await
            .is_err()
    );
    assert!(state.stage.lock().await.is_null());
    assert_eq!(std::fs::read(&secret).unwrap(), b"outside");
    task.abort();
}

#[tokio::test]
async fn successful_native_import_preserves_bytes_and_source_and_cleans_stage() {
    use sha2::{Digest, Sha256};
    let (state, pool, id, task) = setup(Fault::Success).await;
    let (dir, transfer) = workspace();
    let original = vec![42u8; 3073];
    std::fs::write(dir.path().join("input.bin"), &original).unwrap();
    let result = transfer
        .import_file(&pool, input(&id, "input.bin"))
        .await
        .unwrap();
    assert_eq!(*state.content.lock().await, original);
    assert_eq!(result["sha256"], format!("{:x}", Sha256::digest(&original)));
    assert_eq!(state.stage.lock().await["size_bytes"], original.len());
    assert_eq!(state.stage.lock().await["sha256"], result["sha256"]);
    assert_eq!(state.imported.load(Ordering::SeqCst), 1);
    assert_eq!(state.cancelled.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read(dir.path().join("input.bin")).unwrap(),
        original
    );
    assert_eq!(pool.session_info(&id).await.unwrap()["session"], "active");
    task.abort();
}

#[tokio::test]
async fn unconfirmed_stage_write_is_not_replayed_or_cancelled() {
    let (state, pool, id, task) = setup(Fault::UnknownStageWrite).await;
    let (_dir, transfer) = workspace();
    let err = transfer
        .import_file(&pool, input(&id, "input.bin"))
        .await
        .unwrap_err();
    assert!(matches!(err, EngineError::TransferIncomplete(_)));
    assert_eq!(state.imported.load(Ordering::SeqCst), 0);
    assert_eq!(state.cancelled.load(Ordering::SeqCst), 0);
    assert_eq!(&*state.content.lock().await, b"abc");
    assert_eq!(
        pool.session_info(&id).await.unwrap()["session"],
        "uncertain"
    );
    task.abort();
}
