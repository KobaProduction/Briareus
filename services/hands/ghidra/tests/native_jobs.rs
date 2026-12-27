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
    pause_check: std::sync::atomic::AtomicBool,
}
async fn fixture_get_project_info(State(s): State<Arc<Fixture>>) -> Json<Value> {
    Json(json!({"has_project":*s.active.lock().await,"project_name":"sample"}))
}

async fn fixture_list_projects() -> Json<Value> {
    Json(json!([{"name":"sample","path":"/projects/sample.gpr"}]))
}

async fn fixture_open_project(State(s): State<Arc<Fixture>>) -> Json<Value> {
    *s.active.lock().await = true;
    Json(json!({"success":true,"project":"sample"}))
}

async fn fixture_list_open_programs(State(s): State<Arc<Fixture>>) -> Json<Value> {
    if s.pause_check.swap(false, Ordering::SeqCst) {
        s.started.notify_one();
        s.release.notified().await;
    }
    Json(json!({"programs":[{"name":"sample.elf","path":"/sample.elf"}]}))
}

async fn fixture_run_script_inline(State(s): State<Arc<Fixture>>) -> Json<Value> {
    s.calls.fetch_add(1, Ordering::SeqCst);
    s.started.notify_one();
    if s.block {
        s.release.notified().await;
    }
    Json(
        json!({"success":!s.fail,"console_output":if s.fail{"compile failed: тест"}else{"completed: тест"}}),
    )
}

async fn fixture_decompile_function(State(s): State<Arc<Fixture>>) -> Json<Value> {
    s.calls.fetch_add(1, Ordering::SeqCst);
    s.started.notify_one();
    if s.block {
        s.release.notified().await;
    }
    Json(json!({"functions":[{"name":"main","decompiled_code":"return 0;"}]}))
}

fn jobs_fixture_router(state: Arc<Fixture>) -> Router {
    Router::new()
        .route("/get_project_info", get(fixture_get_project_info))
        .route("/list_projects", get(fixture_list_projects))
        .route("/open_project", post(fixture_open_project))
        .route("/list_open_programs", get(fixture_list_open_programs))
        .route("/run_script_inline", post(fixture_run_script_inline))
        .route("/decompile_function", get(fixture_decompile_function))
        .with_state(state)
}

async fn listening_job_pool(router: Router) -> (ProjectPool, String, tokio::task::JoinHandle<()>) {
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
    (pool, id, server)
}

#[derive(Clone, Copy)]
enum ScriptScenario {
    Ordinary,
    Failure,
    Blocked,
}

async fn setup(
    scenario: ScriptScenario,
) -> (
    TempDir,
    Arc<Fixture>,
    ProjectPool,
    String,
    tokio::task::JoinHandle<()>,
) {
    let directory = tempfile::tempdir().unwrap();
    let (fail, block) = match scenario {
        ScriptScenario::Ordinary => (false, false),
        ScriptScenario::Failure => (true, false),
        ScriptScenario::Blocked => (false, true),
    };
    let state = Arc::new(Fixture {
        active: Mutex::new(false),
        calls: AtomicUsize::new(0),
        started: Notify::new(),
        release: Notify::new(),
        fail,
        block,
        pause_check: false.into(),
    });
    let (pool, id, server) = listening_job_pool(jobs_fixture_router(state.clone())).await;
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
// last Jobs reference. Wait for the OS lock rather than a scheduler delay.
async fn wait_for_journal_lock(lock: &std::fs::File) {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match rustix::fs::flock(lock, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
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
}

// Keep the acquired guard when simulating a crash record on disk.
async fn released_journal(jobs: Jobs, root: &std::path::Path) -> std::fs::File {
    drop(jobs);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join("analyzer-jobs/.lock"))
        .unwrap();
    wait_for_journal_lock(&lock).await;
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

async fn assert_failed_script_output(jobs: &Jobs, id: &str) -> Value {
    let status = terminal(jobs, id).await;
    assert_eq!(status["state"], "failed");
    assert_eq!(status["native_termination_confirmed"], true);
    let read = jobs.read(id, 0, 65536).unwrap();
    assert!(
        read["output"]
            .as_str()
            .unwrap()
            .contains("compile failed: тест")
    );
    assert_eq!(read["eof"], true);
    read
}

async fn assert_script_uuid_deduplication(
    jobs: &Jobs,
    pool: &ProjectPool,
    id: &str,
    project: &str,
) {
    assert_eq!(
        jobs.start_script(pool, script(id, project, "println(1);"))
            .await
            .unwrap()["state"],
        "failed"
    );
    assert!(
        jobs.start_script(pool, script(id, project, "println(2);"))
            .await
            .is_err()
    );
}

fn assert_failed_script_record_recovered(jobs: &Jobs, id: &str, read: &Value) {
    jobs.reconcile_restart().unwrap();
    assert_eq!(jobs.status(id).unwrap()["state"], "failed");
    assert_eq!(jobs.read(id, 0, 65536).unwrap(), *read);
}

async fn assert_failed_script_admitted(jobs: &Jobs, pool: &ProjectPool, id: &str, project: &str) {
    assert_eq!(
        jobs.start_script(pool, script(id, project, "println(1);"))
            .await
            .unwrap()["state"],
        "accepted"
    );
}

#[tokio::test]
async fn durable_script_failure_retains_output_and_deduplicates() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Failure).await;
    let id = Uuid::new_v4().to_string();
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    assert!(
        Jobs::open(dir.path(), None, true).is_err(),
        "exclusive journal lock"
    );
    assert_failed_script_admitted(&jobs, &pool, &id, &project).await;
    let read = assert_failed_script_output(&jobs, &id).await;
    assert_script_uuid_deduplication(&jobs, &pool, &id, &project).await;
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    drop(released_journal(jobs, dir.path()).await);
    let reopened = Jobs::open(dir.path(), None, true).unwrap();
    assert_failed_script_record_recovered(&reopened, &id, &read);
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    server.abort();
}

async fn assert_dispatched_script_cannot_overlap(
    jobs: &Jobs,
    pool: &ProjectPool,
    project: &str,
    state: &Fixture,
    id: &str,
) {
    tokio::time::timeout(Duration::from_secs(20), state.started.notified())
        .await
        .unwrap();
    let active = jobs.status(id).unwrap();
    assert_eq!(active["state"], "running");
    let operation = active["native_operation_id"].as_str().unwrap();
    assert_ne!(operation, id);
    assert!(Uuid::parse_str(operation).is_ok());
    let second = Uuid::new_v4().to_string();
    let queued = jobs
        .start_script(pool, script(&second, project, "println(2);"))
        .await
        .unwrap();
    assert_eq!(queued["state"], "accepted");
    assert_eq!(jobs.cancel(&second).unwrap()["cancel_requested"], true);
    assert_eq!(terminal(jobs, &second).await["state"], "cancelled");
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
}

async fn assert_cancelled_script_is_uncertain(
    jobs: &Jobs,
    pool: &ProjectPool,
    project: &str,
    id: &str,
) {
    assert_eq!(
        jobs.cancel(id).unwrap()["native_termination_confirmed"],
        false
    );
    let status = terminal(jobs, id).await;
    assert_eq!(status["state"], "outcome_unknown");
    assert_eq!(status["native_termination_confirmed"], false);
    assert!(jobs.discard_output(id, "").is_err());
    assert_eq!(
        pool.session_info(project).await.unwrap()["session"],
        "uncertain"
    );
    assert!(jobs.ensure_project_available(project).is_err());
}

#[tokio::test]
async fn cancel_after_dispatch_quarantines_worker_and_blocks_restart_replay() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Blocked).await;
    let id = Uuid::new_v4().to_string();
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    jobs.start_script(&pool, script(&id, &project, "println(1);"))
        .await
        .unwrap();
    assert_dispatched_script_cannot_overlap(&jobs, &pool, &project, &state, &id).await;
    assert_cancelled_script_is_uncertain(&jobs, &pool, &project, &id).await;
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    drop(released_journal(jobs, dir.path()).await);
    let reopened = Jobs::open(dir.path(), None, true).unwrap();
    assert!(reopened.reconcile_restart().is_err());
    assert_eq!(reopened.status(&id).unwrap()["state"], "outcome_unknown");
    state.release.notify_one();
    server.abort();
}

fn native_behavior_job(id: &str, project: &str) -> BehaviorJob {
    BehaviorJob {
        job_id: id.into(),
        project_id: project.into(),
        program: "sample.elf".into(),
        actions: "main".into(),
        timeout_seconds: 10,
    }
}

async fn assert_native_behavior_result(jobs: &Jobs, id: &str, state: &Fixture) {
    assert_eq!(terminal(jobs, id).await["state"], "succeeded");
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    let read = jobs.read(id, 0, 65536).unwrap();
    assert!(read["output"].as_str().unwrap().contains("return 0;"));
}

#[tokio::test]
async fn behavior_job_works_without_script_permission() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Ordinary).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();
    assert!(matches!(
        jobs.start_script(&pool, script(&id, &project, "println(1);"))
            .await,
        Err(EngineError::Invalid(_))
    ));
    jobs.start_behavior(&pool, native_behavior_job(&id, &project))
        .await
        .unwrap();
    assert_native_behavior_result(&jobs, &id, &state).await;
    server.abort();
}

#[cfg(unix)]
fn fixture_job_supervisor(
    dir: &TempDir,
) -> (briareus_ghidra::supervisor::Supervisor, std::path::PathBuf) {
    use briareus_ghidra::supervisor::Supervisor;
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
    (Supervisor::new(dir.path()).unwrap(), pid_path)
}

#[cfg(unix)]
fn forge_interrupted_running_record(dir: &TempDir, id: &str) {
    let path = dir.path().join("analyzer-jobs").join(format!("{id}.json"));
    let mut record: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    record["state"] = json!("running");
    record["native_termination_confirmed"] = json!(false);
    record["output"] = json!("");
    record["output_bytes"] = json!(0);
    record["output_sha256"] = json!("");
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
}

#[cfg(unix)]
async fn assert_running_job_remains_unknown_after_generation_change(
    jobs: &Jobs,
    pool: &ProjectPool,
    project: &str,
    id: &str,
    pid_path: &std::path::Path,
) {
    assert_eq!(jobs.status(id).unwrap()["state"], "outcome_unknown");
    assert!(jobs.reconcile_restart().is_err());
    std::fs::write(pid_path, "101\n").unwrap();
    jobs.reconcile_restart().unwrap();
    let status = jobs.status(id).unwrap();
    assert_eq!(status["state"], "outcome_unknown");
    assert_eq!(status["native_termination_confirmed"], true);
    let repeated = jobs
        .start_script(pool, script(id, project, "println(1);"))
        .await
        .unwrap();
    assert_eq!(repeated["state"], "outcome_unknown");
}

async fn start_fixture_script(jobs: &Jobs, pool: &ProjectPool, id: &str, project: &str) {
    jobs.start_script(pool, script(id, project, "println(1);"))
        .await
        .unwrap();
    assert_eq!(terminal(jobs, id).await["state"], "succeeded");
}

#[cfg(unix)]
async fn simulate_durable_pre_dispatch_crash(jobs: Jobs, dir: &TempDir, id: &str) {
    let guard = released_journal(jobs, dir.path()).await;
    forge_interrupted_running_record(dir, id);
    drop(guard);
}

#[cfg(unix)]
#[tokio::test]
async fn restart_marks_running_record_unknown_until_worker_generation_changes() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Ordinary).await;
    let (supervisor, pid_path) = fixture_job_supervisor(&dir);
    let id = Uuid::new_v4().to_string();
    let jobs = Jobs::open(dir.path(), Some(supervisor.clone()), true).unwrap();
    start_fixture_script(&jobs, &pool, &id, &project).await;
    simulate_durable_pre_dispatch_crash(jobs, &dir, &id).await;
    let reopened = Jobs::open(dir.path(), Some(supervisor), true).unwrap();
    assert_running_job_remains_unknown_after_generation_change(
        &reopened, &pool, &project, &id, &pid_path,
    )
    .await;
    assert_eq!(
        state.calls.load(Ordering::SeqCst),
        1,
        "never replay a persisted running job"
    );
    server.abort();
}

fn assert_discarded_output_retains_digest(jobs: &Jobs, id: &str, project: &str) {
    let status = jobs.status(id).unwrap();
    let digest = status["output_sha256"].as_str().unwrap();
    assert!(jobs.discard_output(id, "wrong").is_err());
    let discarded = jobs.discard_output(id, digest).unwrap();
    assert_eq!(discarded["state"], "succeeded");
    assert_eq!(discarded["output_sha256"], digest);
    assert_eq!(discarded["retained_bytes"], 0);
    assert_eq!(discarded["output_discarded"], true);
    let read = jobs.read(id, 0, 65536).unwrap();
    assert_eq!(read["output"], "");
    assert_eq!(read["output_discarded"], true);
    assert_eq!(
        jobs.list(project, 0, 10).unwrap()["retained_record_count"],
        0
    );
}

#[tokio::test]
async fn discard_output_preserves_uuid_and_digest_across_restart() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Ordinary).await;
    let id = Uuid::new_v4().to_string();
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    start_fixture_script(&jobs, &pool, &id, &project).await;
    assert_discarded_output_retains_digest(&jobs, &id, &project);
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

// The exact reviewed digest and project scope are held together across
// first admission, UUID retries and the post-review source mutation.
struct StoredSourceCase<'a> {
    jobs: &'a Jobs,
    pool: &'a ProjectPool,
    transfers: &'a briareus_ghidra::transfer::Transfers,
    project: &'a str,
    id: &'a str,
    digest: &'a str,
    state: &'a Fixture,
}

impl StoredSourceCase<'_> {
    fn job(&self, id: &str, digest: &str) -> briareus_ghidra::jobs::StoredScriptJob {
        briareus_ghidra::jobs::StoredScriptJob {
            job_id: id.into(),
            project_id: self.project.into(),
            program: "sample.elf".into(),
            script_name: "Review.java".into(),
            source_sha256: digest.into(),
            args: String::new(),
            timeout_seconds: 10,
        }
    }

    async fn assert_reviewed_admission(&self) {
        assert!(
            self.jobs
                .start_stored_script(self.pool, self.job(self.id, "wrong"), self.transfers)
                .await
                .is_err()
        );
        assert_eq!(self.state.calls.load(Ordering::SeqCst), 0);
        self.jobs
            .start_stored_script(self.pool, self.job(self.id, self.digest), self.transfers)
            .await
            .unwrap();
        let status = terminal(self.jobs, self.id).await;
        assert_eq!(status["state"], "succeeded");
        assert_eq!(status["script_source"]["script_name"], "Review.java");
        assert_eq!(status["script_source"]["source_sha256"], self.digest);
    }

    async fn assert_deduplication(&self) {
        let same = self
            .jobs
            .start_stored_script(self.pool, self.job(self.id, self.digest), self.transfers)
            .await
            .unwrap();
        assert_eq!(same["state"], "succeeded");
        assert_eq!(self.state.calls.load(Ordering::SeqCst), 1);
    }

    async fn assert_mutated_source_fails_new_uuid(&self, source_dir: &std::path::Path) {
        std::fs::write(source_dir.join("Review.java"), "println(2);").unwrap();
        self.assert_deduplication().await;
        let new_id = Uuid::new_v4().to_string();
        assert!(
            self.jobs
                .start_stored_script(self.pool, self.job(&new_id, self.digest), self.transfers)
                .await
                .is_err()
        );
        assert_eq!(self.state.calls.load(Ordering::SeqCst), 1);
    }
}

#[cfg(unix)]
fn assert_reviewed_source_cannot_cross_project(
    workspace: &std::path::Path,
    source_dir: &std::path::Path,
    transfers: &briareus_ghidra::transfer::Transfers,
    project: &str,
) {
    let other = "ghp_000000000000000000000001";
    let other_dir = workspace.join("analysis-scripts").join(other);
    std::fs::create_dir(&other_dir).unwrap();
    std::fs::write(other_dir.join("Other.java"), "println(3);").unwrap();
    std::os::unix::fs::symlink(other_dir.join("Other.java"), source_dir.join("Escape.java"))
        .unwrap();
    assert!(transfers.read_script(project, "Escape.java").is_err());
    assert_eq!(transfers.list_scripts(project, "").unwrap()["count"], 1);
    let alias = "ghp_000000000000000000000002";
    std::os::unix::fs::symlink(&other_dir, workspace.join("analysis-scripts").join(alias)).unwrap();
    assert!(transfers.list_scripts(alias, "").is_err());
}

fn prepare_stored_source(
    workspace: &std::path::Path,
    project: &str,
) -> (
    briareus_ghidra::transfer::Transfers,
    std::path::PathBuf,
    String,
) {
    use briareus_ghidra::transfer::Transfers;
    let source_dir = workspace.join("analysis-scripts").join(project);
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::write(source_dir.join("Review.java"), "println(1);").unwrap();
    let transfers = Transfers::new(workspace, 1024 * 1024).unwrap();
    let source = transfers.read_script(project, "Review.java").unwrap();
    assert_eq!(source.code, "println(1);");
    assert_eq!(
        transfers.list_scripts(project, "review").unwrap()["count"],
        1
    );
    assert!(transfers.read_script(project, "../Review.java").is_err());
    (transfers, source_dir, source.identity.source_sha256)
}

async fn assert_stored_source_continuation(
    case: &StoredSourceCase<'_>,
    source_dir: &std::path::Path,
    workspace: &std::path::Path,
) {
    case.assert_reviewed_admission().await;
    case.assert_deduplication().await;
    case.assert_mutated_source_fails_new_uuid(source_dir).await;
    #[cfg(unix)]
    assert_reviewed_source_cannot_cross_project(
        workspace,
        source_dir,
        case.transfers,
        case.project,
    );
    #[cfg(not(unix))]
    let _ = workspace;
}

#[tokio::test]
async fn stored_source_requires_exact_digest_and_project_scope() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Ordinary).await;
    let workspace = dir.path().join("workspace");
    let (transfers, source_dir, digest) = prepare_stored_source(&workspace, &project);
    let jobs = Jobs::open(dir.path(), None, true).unwrap();
    let id = Uuid::new_v4().to_string();
    let case = StoredSourceCase {
        jobs: &jobs,
        pool: &pool,
        transfers: &transfers,
        project: &project,
        id: &id,
        digest: &digest,
        state: &state,
    };
    assert_stored_source_continuation(&case, &source_dir, &workspace).await;
    server.abort();
}

fn prepare_reviewed_source() -> (TempDir, briareus_ghidra::transfer::Transfers, String) {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    let project = "ghp_000000000000000000000001";
    let imports = temp.path().join("analysis-script-imports").join(project);
    std::fs::create_dir_all(&imports).unwrap();
    let source = b"// reviewed test source\n";
    std::fs::write(imports.join("Review.java"), source).unwrap();
    let digest = format!("{:x}", Sha256::digest(source));
    let transfers = briareus_ghidra::transfer::Transfers::new(temp.path(), 1024 * 1024).unwrap();
    (temp, transfers, digest)
}

fn assert_reviewed_install_scope_rejected(
    transfers: &briareus_ghidra::transfer::Transfers,
    project: &str,
    other: &str,
    digest: &str,
) {
    assert!(
        transfers
            .install_script(other, "Review.java", digest)
            .is_err()
    );
    assert!(
        transfers
            .install_script(project, "../Review.java", digest)
            .is_err()
    );
    assert!(
        transfers
            .install_script(project, "Review.java", "wrong")
            .is_err()
    );
    assert_eq!(transfers.list_scripts(project, "").unwrap()["count"], 0);
}

fn assert_reviewed_install_is_idempotent(
    transfers: &briareus_ghidra::transfer::Transfers,
    project: &str,
    other: &str,
    digest: &str,
) {
    let first = transfers
        .install_script(project, "Review.java", digest)
        .unwrap();
    assert_eq!(first["changed"], true);
    assert_eq!(first["executed"], false);
    let reviewed = transfers.read_script(project, "Review.java").unwrap();
    assert_eq!(reviewed.identity.source_sha256, digest);
    let again = transfers
        .install_script(project, "Review.java", digest)
        .unwrap();
    assert_eq!(again["changed"], false);
    assert_eq!(transfers.list_scripts(other, "").unwrap()["count"], 0);
}

fn assert_reviewed_source_change_denied(
    transfers: &briareus_ghidra::transfer::Transfers,
    imports: &std::path::Path,
    project: &str,
    digest: &str,
) {
    use sha2::{Digest, Sha256};
    let changed = b"// changed source\n";
    std::fs::write(imports.join("Review.java"), changed).unwrap();
    let new_digest = format!("{:x}", Sha256::digest(changed));
    assert!(
        transfers
            .install_script(project, "Review.java", &new_digest)
            .is_err()
    );
    let reviewed = transfers.read_script(project, "Review.java").unwrap();
    assert_eq!(reviewed.identity.source_sha256, digest);
    assert_eq!(transfers.list_scripts(project, "").unwrap()["count"], 1);
    assert_eq!(std::fs::read(imports.join("Review.java")).unwrap(), changed);
}

#[cfg(unix)]
fn assert_reviewed_install_symlink_refused(
    transfers: &briareus_ghidra::transfer::Transfers,
    imports: &std::path::Path,
    project: &str,
) {
    use sha2::{Digest, Sha256};
    std::os::unix::fs::symlink(imports.join("Review.java"), imports.join("Escape.java")).unwrap();
    assert!(
        transfers
            .install_script(
                project,
                "Escape.java",
                &format!("{:x}", Sha256::digest(b"// changed source\n"))
            )
            .is_err()
    );
}

#[test]
fn install_reviewed_source_is_project_scoped_and_no_clobber() {
    let (temp, transfers, digest) = prepare_reviewed_source();
    let project = "ghp_000000000000000000000001";
    let other = "ghp_000000000000000000000002";
    let imports = temp.path().join("analysis-script-imports").join(project);
    assert_reviewed_install_scope_rejected(&transfers, project, other, &digest);
    assert_reviewed_install_is_idempotent(&transfers, project, other, &digest);
    assert_reviewed_source_change_denied(&transfers, &imports, project, &digest);
    #[cfg(unix)]
    assert_reviewed_install_symlink_refused(&transfers, &imports, project);
}

#[tokio::test]
async fn managed_jobs_dispatch_in_admission_order() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Blocked).await;
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let ids = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()].map(|id| id.to_string());
    for id in &ids {
        jobs.start_behavior(&pool, native_behavior_job(id, &project))
            .await
            .unwrap();
    }
    for (index, id) in ids.iter().enumerate() {
        tokio::time::timeout(Duration::from_secs(3), state.started.notified())
            .await
            .unwrap();
        assert_eq!(jobs.status(id).unwrap()["state"], "running");
        assert_eq!(state.calls.load(Ordering::SeqCst), index + 1);
        state.release.notify_one();
        assert_eq!(terminal(&jobs, id).await["state"], "succeeded");
    }
    server.abort();
}

fn disabled_queue_telemetry() -> briareus_hand_core::Telemetry {
    briareus_hand_core::Telemetry::start(briareus_hand_core::TelemetryConfig {
        endpoint: String::new(),
        bearer_token: String::new(),
        environment: "test".into(),
        service_name: "briareus-test".into(),
        scope: "ghidra".into(),
        namespace: "briareus".into(),
        metric_interval: Duration::from_secs(1),
    })
    .unwrap()
}

async fn restored_read(
    dir: &TempDir,
    state: &Fixture,
    pool: &ProjectPool,
    project: &str,
) -> (TempDir, Jobs, String) {
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let id = Uuid::new_v4().to_string();

    jobs.start_behavior(pool, native_behavior_job(&id, project))
        .await
        .unwrap();
    let snapshot = tempfile::tempdir().unwrap();
    let path = format!("analyzer-jobs/{id}.json");
    std::fs::create_dir(snapshot.path().join("analyzer-jobs")).unwrap();
    std::fs::copy(dir.path().join(&path), snapshot.path().join(&path)).unwrap();

    state.started.notified().await;
    assert_eq!(terminal(&jobs, &id).await["state"], "succeeded");
    let reopened = Jobs::open(snapshot.path(), None, false).unwrap();

    (snapshot, reopened, id)
}
#[tokio::test]
async fn only_undispatched_verified_reads_resume_after_restart() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Ordinary).await;

    let (_snapshot, reopened, id) = restored_read(&dir, &state, &pool, &project).await;
    assert_eq!(reopened.status(&id).unwrap()["restored"], true);
    reopened
        .start_queue(&pool, disabled_queue_telemetry())
        .unwrap();
    assert_eq!(terminal(&reopened, &id).await["state"], "succeeded");
    assert_eq!(state.calls.load(Ordering::SeqCst), 2);
    server.abort();
}

#[tokio::test]
async fn restored_check_finishes_before_cancellation_releases_worker() {
    let (dir, state, pool, project, server) = setup(ScriptScenario::Ordinary).await;
    let (_snapshot, reopened, id) = restored_read(&dir, &state, &pool, &project).await;
    state.pause_check.store(true, Ordering::SeqCst);

    reopened
        .start_queue(&pool, disabled_queue_telemetry())
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), state.started.notified())
        .await
        .unwrap();
    reopened.cancel(&id).unwrap();
    tokio::task::yield_now().await;
    state.release.notify_one();
    assert_eq!(terminal(&reopened, &id).await["state"], "cancelled");
    assert_next_read(&reopened, &pool, &project).await;
    assert_eq!(state.calls.load(Ordering::SeqCst), 2);
    server.abort();
}
async fn assert_next_read(jobs: &Jobs, pool: &ProjectPool, project: &str) {
    let next = Uuid::new_v4().to_string();
    jobs.start_behavior(pool, native_behavior_job(&next, project))
        .await
        .unwrap();
    assert_eq!(terminal(jobs, &next).await["state"], "succeeded");
}
