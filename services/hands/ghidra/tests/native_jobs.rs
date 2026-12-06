use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use briareus_ghidra::{
    engine::{Engine, EngineError},
    jobs::{BehaviorJob, Jobs, ScriptJob},
    projects::ProjectPool,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::sync::{Mutex, Notify};
use uuid::Uuid;

struct Fixture {
    active: Mutex<bool>,
    calls: AtomicUsize,
    started: Notify,
    release: Notify,
    fail: bool,
    block: bool,
}
async fn setup(
    fail: bool,
    block: bool,
) -> (
    TempDir,
    Arc<Fixture>,
    ProjectPool,
    String,
    tokio::task::JoinHandle<()>,
) {
    let directory = tempfile::tempdir().unwrap();
    let state = Arc::new(Fixture {
        active: Mutex::new(false),
        calls: AtomicUsize::new(0),
        started: Notify::new(),
        release: Notify::new(),
        fail,
        block,
    });
    let router=Router::new()
        .route("/get_project_info",get(|State(s):State<Arc<Fixture>>|async move{
            Json(json!({"has_project":*s.active.lock().await,"project_name":"sample"}))
        }))
        .route("/list_projects",get(||async{Json(json!([{"name":"sample","path":"/projects/sample.gpr"}]))}))
        .route("/open_project",post(|State(s):State<Arc<Fixture>>|async move{
            *s.active.lock().await=true;Json(json!({"success":true,"project":"sample"}))
        }))
        .route("/list_open_programs",get(||async{Json(json!({"programs":[{"name":"sample.elf","path":"/sample.elf"}]}))}))
        .route("/run_script_inline",post(|State(s):State<Arc<Fixture>>|async move{
            s.calls.fetch_add(1,Ordering::SeqCst);s.started.notify_one();
            if s.block{s.release.notified().await;}
            Json(json!({"success":!s.fail,"console_output":if s.fail{"compile failed: тест"}else{"completed: тест"}}))
        }))
        .route("/decompile_function",get(|State(s):State<Arc<Fixture>>|async move{
            s.calls.fetch_add(1,Ordering::SeqCst);s.started.notify_one();
            if s.block{s.release.notified().await;}
            Json(json!({"functions":[{"name":"main","decompiled_code":"return 0;"}]}))
        })).with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = Engine::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        "",
        &[],
    )
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let pool = ProjectPool::connect(vec![engine]).await.unwrap();
    let projects = pool.list_projects("", "").await.unwrap();
    let id = projects["projects"][0]["project_id"]
        .as_str()
        .unwrap()
        .to_owned();
    pool.open_project(&id).await.unwrap();
    (directory, state, pool, id, server)
}
fn script(id: &str, project: &str, code: &str) -> ScriptJob {
    ScriptJob {
        job_id: id.into(),
        project_id: project.into(),
        program: "sample.elf".into(),
        code: code.into(),
        args: String::new(),
        timeout_seconds: 10,
    }
}
async fn terminal(jobs: &Jobs, id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let value = jobs.status(id).unwrap();
            if value["terminal"] == true {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap()
}
// Terminal status is persisted before the detached executor releases its
// last Jobs reference. Wait for the actual OS lock, not a scheduler delay.
// Retain the acquired guard when simulating a crash record on disk.
async fn released_journal(jobs: Jobs, root: &std::path::Path) -> std::fs::File {
    drop(jobs);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join("analyzer-jobs/.lock"))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
                Ok(()) => break,
                Err(rustix::io::Errno::WOULDBLOCK) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(error) => panic!("Unexpected journal lock error: {error}"),
            }
        }
    })
    .await
    .expect("Previous journal owner did not release its lock");
    lock
}

#[tokio::test]
async fn journal_release_waits_for_last_owner() {
    let dir = tempfile::tempdir().unwrap();
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    let outstanding_owner = jobs.clone();
    let release = released_journal(jobs, dir.path());
    tokio::pin!(release);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut release)
            .await
            .is_err(),
        "A live journal owner must prevent reacquisition"
    );
    drop(outstanding_owner);
    let guard = release.await;
    assert!(Jobs::open(dir.path(), None, true).is_err());
    drop(guard);
    assert!(Jobs::open(dir.path(), None, true).is_ok());
}

#[tokio::test]
async fn durable_script_failure_retains_output_and_deduplicates() {
    let (dir, state, pool, project, server) = setup(true, false).await;
    let id = Uuid::new_v4().to_string();
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    assert!(
        Jobs::open(dir.path(), None, true).is_err(),
        "exclusive journal lock"
    );
    assert_eq!(
        jobs.start_script(&pool, script(&id, &project, "println(1);"))
            .await
            .unwrap()["state"],
        "accepted"
    );
    let result = terminal(&jobs, &id).await;
    assert_eq!(result["state"], "failed");
    assert_eq!(result["native_termination_confirmed"], true);
    let read = jobs.read(&id, 0, 65536).unwrap();
    assert!(
        read["output"]
            .as_str()
            .unwrap()
            .contains("compile failed: тест")
    );
    assert_eq!(read["eof"], true);
    assert_eq!(
        jobs.start_script(&pool, script(&id, &project, "println(1);"))
            .await
            .unwrap()["state"],
        "failed"
    );
    assert!(
        jobs.start_script(&pool, script(&id, &project, "println(2);"))
            .await
            .is_err()
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    drop(released_journal(jobs, dir.path()).await);
    let reopened = Jobs::open(dir.path(), None, true).unwrap();
    reopened.reconcile_restart().unwrap();
    assert_eq!(reopened.status(&id).unwrap()["state"], "failed");
    assert_eq!(reopened.read(&id, 0, 65536).unwrap(), read);
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn cancel_after_dispatch_quarantines_worker_and_blocks_restart_replay() {
    let (dir, state, pool, project, server) = setup(false, true).await;
    let id = Uuid::new_v4().to_string();
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    jobs.start_script(&pool, script(&id, &project, "println(1);"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), state.started.notified())
        .await
        .unwrap();
    assert_eq!(jobs.status(&id).unwrap()["state"], "running");
    assert!(
        jobs.start_script(
            &pool,
            script(&Uuid::new_v4().to_string(), &project, "println(2);")
        )
        .await
        .is_err()
    );
    assert_eq!(
        jobs.cancel(&id).unwrap()["native_termination_confirmed"],
        false
    );
    let final_state = terminal(&jobs, &id).await;
    assert_eq!(final_state["state"], "outcome_unknown");
    assert_eq!(final_state["native_termination_confirmed"], false);
    assert!(jobs.discard_output(&id, "").is_err());
    assert_eq!(
        pool.session_info(&project).await.unwrap()["session"],
        "uncertain"
    );
    assert!(jobs.ensure_project_available(&project).is_err());
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    drop(released_journal(jobs, dir.path()).await);
    let reopened = Jobs::open(dir.path(), None, true).unwrap();
    assert!(reopened.reconcile_restart().is_err());
    assert_eq!(reopened.status(&id).unwrap()["state"], "outcome_unknown");
    state.release.notify_one();
    server.abort();
}

#[tokio::test]
async fn behavior_job_works_without_script_permission() {
    let (dir, state, pool, project, server) = setup(false, false).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    assert!(matches!(
        jobs.start_script(&pool, script(&id, &project, "println(1);"))
            .await,
        Err(EngineError::Invalid(_))
    ));
    jobs.start_behavior(
        &pool,
        BehaviorJob {
            job_id: id.clone(),
            project_id: project,
            program: "sample.elf".into(),
            actions: "main".into(),
            timeout_seconds: 10,
        },
    )
    .await
    .unwrap();
    assert_eq!(terminal(&jobs, &id).await["state"], "succeeded");
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    let result = jobs.read(&id, 0, 65536).unwrap();
    assert!(result["output"].as_str().unwrap().contains("return 0;"));
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn restart_marks_running_record_unknown_until_worker_generation_changes() {
    use briareus_ghidra::supervisor::Supervisor;
    let (dir, state, pool, project, server) = setup(false, false).await;
    std::fs::create_dir(dir.path().join("workers")).unwrap();
    let fifo = dir.path().join("worker-control.fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let pid_path = dir.path().join("workers/worker-0.pid");
    std::fs::write(&pid_path, "100\n").unwrap();
    let supervisor = Supervisor::new(dir.path()).unwrap();
    let id = Uuid::new_v4().to_string();
    let jobs = Jobs::open(dir.path(), Some(supervisor.clone()), true).unwrap();
    jobs.start_script(&pool, script(&id, &project, "println(1);"))
        .await
        .unwrap();
    assert_eq!(terminal(&jobs, &id).await["state"], "succeeded");
    let guard = released_journal(jobs, dir.path()).await;
    // Reproduce the exact durable pre-dispatch record left by process death.
    // The test changes only its own disposable journal, never a live job.
    let path = dir.path().join("analyzer-jobs").join(format!("{id}.json"));
    let mut record: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    record["state"] = json!("running");
    record["native_termination_confirmed"] = json!(false);
    record["output"] = json!("");
    record["output_bytes"] = json!(0);
    record["output_sha256"] = json!("");
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    drop(guard);
    let reopened = Jobs::open(dir.path(), Some(supervisor), true).unwrap();
    assert_eq!(reopened.status(&id).unwrap()["state"], "outcome_unknown");
    assert!(reopened.reconcile_restart().is_err());
    std::fs::write(pid_path, "101\n").unwrap();
    reopened.reconcile_restart().unwrap();
    let status = reopened.status(&id).unwrap();
    assert_eq!(status["state"], "outcome_unknown");
    assert_eq!(status["native_termination_confirmed"], true);
    assert_eq!(
        reopened
            .start_script(&pool, script(&id, &project, "println(1);"))
            .await
            .unwrap()["state"],
        "outcome_unknown"
    );
    assert_eq!(
        state.calls.load(Ordering::SeqCst),
        1,
        "never replay a persisted running job"
    );
    server.abort();
}

#[tokio::test]
async fn discard_output_preserves_uuid_and_digest_across_restart() {
    let (dir, state, pool, project, server) = setup(false, false).await;
    let id = Uuid::new_v4().to_string();
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    jobs.start_script(&pool, script(&id, &project, "println(1);"))
        .await
        .unwrap();
    let status = terminal(&jobs, &id).await;
    let digest = status["output_sha256"].as_str().unwrap();
    assert!(jobs.discard_output(&id, "wrong").is_err());
    let discarded = jobs.discard_output(&id, digest).unwrap();
    assert_eq!(discarded["state"], "succeeded");
    assert_eq!(discarded["output_sha256"], digest);
    assert_eq!(discarded["retained_bytes"], 0);
    assert_eq!(discarded["output_discarded"], true);
    let read = jobs.read(&id, 0, 65536).unwrap();
    assert_eq!(read["output"], "");
    assert_eq!(read["output_discarded"], true);
    assert_eq!(
        jobs.list(&project, 0, 10).unwrap()["retained_record_count"],
        0
    );
    drop(released_journal(jobs, dir.path()).await);
    let reopened = Jobs::open(dir.path(), None, true).unwrap();
    assert_eq!(
        reopened
            .start_script(&pool, script(&id, &project, "println(1);"))
            .await
            .unwrap()["output_discarded"],
        true
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn stored_source_requires_exact_digest_and_project_scope() {
    use briareus_ghidra::{jobs::StoredScriptJob, transfer::Transfers};
    let (dir, state, pool, project, server) = setup(false, false).await;
    let workspace = dir.path().join("workspace");
    let source_dir = workspace.join("analysis-scripts").join(&project);
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::write(source_dir.join("Review.java"), "println(1);").unwrap();
    let transfers = Transfers::new(&workspace, 1024 * 1024).unwrap();
    let source = transfers.read_script(&project, "Review.java").unwrap();
    assert_eq!(source.code, "println(1);");
    assert_eq!(
        transfers.list_scripts(&project, "review").unwrap()["count"],
        1
    );
    assert!(transfers.read_script(&project, "../Review.java").is_err());
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    let job = Uuid::new_v4().to_string();
    let args = |sha: &str| StoredScriptJob {
        job_id: job.clone(),
        project_id: project.clone(),
        program: "sample.elf".into(),
        script_name: "Review.java".into(),
        source_sha256: sha.into(),
        args: String::new(),
        timeout_seconds: 10,
    };
    assert!(
        jobs.start_stored_script(&pool, args("wrong"), &transfers)
            .await
            .is_err()
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 0);
    jobs.start_stored_script(&pool, args(&source.identity.source_sha256), &transfers)
        .await
        .unwrap();
    let status = terminal(&jobs, &job).await;
    assert_eq!(status["state"], "succeeded");
    assert_eq!(status["script_source"]["script_name"], "Review.java");
    assert_eq!(
        status["script_source"]["source_sha256"],
        source.identity.source_sha256
    );
    assert_eq!(
        jobs.start_stored_script(&pool, args(&source.identity.source_sha256), &transfers)
            .await
            .unwrap()["state"],
        "succeeded"
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    std::fs::write(source_dir.join("Review.java"), "println(2);").unwrap();
    assert_eq!(
        jobs.start_stored_script(&pool, args(&source.identity.source_sha256), &transfers)
            .await
            .unwrap()["state"],
        "succeeded"
    );
    let mut new_job = args(&source.identity.source_sha256);
    new_job.job_id = Uuid::new_v4().to_string();
    assert!(
        jobs.start_stored_script(&pool, new_job, &transfers)
            .await
            .is_err()
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    #[cfg(unix)]
    {
        let other = "ghp_000000000000000000000001";
        let other_dir = workspace.join("analysis-scripts").join(other);
        std::fs::create_dir(&other_dir).unwrap();
        std::fs::write(other_dir.join("Other.java"), "println(3);").unwrap();
        std::os::unix::fs::symlink(other_dir.join("Other.java"), source_dir.join("Escape.java"))
            .unwrap();
        assert!(transfers.read_script(&project, "Escape.java").is_err());
        assert_eq!(transfers.list_scripts(&project, "").unwrap()["count"], 1);
        let alias = "ghp_000000000000000000000002";
        std::os::unix::fs::symlink(&other_dir, workspace.join("analysis-scripts").join(alias))
            .unwrap();
        assert!(transfers.list_scripts(alias, "").is_err());
    }
    server.abort();
}

#[test]
fn install_reviewed_source_is_project_scoped_and_no_clobber() {
    use briareus_ghidra::transfer::Transfers;
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let project = "ghp_000000000000000000000001";
    let other = "ghp_000000000000000000000002";
    let imports = root.join("analysis-script-imports").join(project);
    std::fs::create_dir_all(&imports).unwrap();
    let source = b"// reviewed test source\n";
    std::fs::write(imports.join("Review.java"), source).unwrap();
    let digest = format!("{:x}", Sha256::digest(source));
    let transfers = Transfers::new(root, 1024 * 1024).unwrap();
    assert!(
        transfers
            .install_script(other, "Review.java", &digest)
            .is_err()
    );
    assert!(
        transfers
            .install_script(project, "../Review.java", &digest)
            .is_err()
    );
    assert!(
        transfers
            .install_script(project, "Review.java", "wrong")
            .is_err()
    );
    assert_eq!(transfers.list_scripts(project, "").unwrap()["count"], 0);
    let first = transfers
        .install_script(project, "Review.java", &digest)
        .unwrap();
    assert_eq!(first["changed"], true);
    assert_eq!(first["executed"], false);
    assert_eq!(
        transfers
            .read_script(project, "Review.java")
            .unwrap()
            .identity
            .source_sha256,
        digest
    );
    assert_eq!(
        transfers
            .install_script(project, "Review.java", &digest)
            .unwrap()["changed"],
        false
    );
    assert_eq!(transfers.list_scripts(other, "").unwrap()["count"], 0);
    let changed = b"// changed source\n";
    std::fs::write(imports.join("Review.java"), changed).unwrap();
    assert!(
        transfers
            .install_script(
                project,
                "Review.java",
                &format!("{:x}", Sha256::digest(changed))
            )
            .is_err()
    );
    assert_eq!(
        transfers
            .read_script(project, "Review.java")
            .unwrap()
            .identity
            .source_sha256,
        digest
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(imports.join("Review.java"), imports.join("Escape.java"))
            .unwrap();
        assert!(
            transfers
                .install_script(
                    project,
                    "Escape.java",
                    &format!("{:x}", Sha256::digest(changed))
                )
                .is_err()
        );
    }
    assert_eq!(transfers.list_scripts(project, "").unwrap()["count"], 1);
    assert_eq!(std::fs::read(imports.join("Review.java")).unwrap(), changed);
}
