use super::*;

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
    assert_unconfirmed_job_quarantined(&reopened, &id, &project);
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    state.release.notify_one();
    server.abort();
}
