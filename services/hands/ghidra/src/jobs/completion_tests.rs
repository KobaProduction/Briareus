use super::*;
use crate::supervisor::Supervisor;

fn managed_root() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("workers")).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(dir.path().join("worker-control.fifo"))
            .status()
            .unwrap()
            .success()
    );
    dir
}
fn managed_job() -> (tempfile::TempDir, Jobs, Uuid) {
    let dir = managed_root();
    let supervisor = Supervisor::new(dir.path()).unwrap();
    let root = dir.path().join("jobs");
    std::fs::create_dir(&root).unwrap();
    let jobs = Jobs::open(&root, Some(supervisor), false).unwrap();
    let id = Uuid::new_v4();
    let record = Record {
        job_id: id,
        project_id: "fixture".into(),
        operation: "behavior".into(),
        state: State::Running,
        worker_pid: Some(100),
        worker_index: Some(0),
        ..Default::default()
    };
    jobs.journal.lock().unwrap().put(record).unwrap();
    (dir, jobs, id)
}

fn finish_interrupted(jobs: &Jobs, id: Uuid) {
    let mut journal = jobs.journal.lock().unwrap();
    let mut record = journal.records[&id].clone();
    complete_failure(&mut record, EngineError::OutcomeUnknown, false);
    assert_eq!(record.state, State::OutcomeUnknown);
    journal.put(record).unwrap();
}

#[test]
fn worker_recovery_reconciles_either_completion_order() {
    for completed_first in [false, true] {
        let (dir, jobs, id) = managed_job();
        replace_worker(&dir);
        if completed_first {
            finish_interrupted(&jobs, id);
            assert!(jobs.ensure_project_available("fixture").is_err());
        }
        jobs.reconcile_worker(0).unwrap();
        if !completed_first {
            // The supervisor proof must not release the still-running job.
            assert!(jobs.ensure_project_available("fixture").is_err());
            finish_interrupted(&jobs, id);
        }
        jobs.ensure_project_available("fixture").unwrap();
        let journal = jobs.journal.lock().unwrap();
        assert_eq!(journal.records[&id].state, State::OutcomeUnknown);
        assert!(journal.records[&id].native_termination_confirmed);
    }
}

fn replace_worker(dir: &tempfile::TempDir) {
    let file = dir.path().join("workers/worker-0.pid");
    std::fs::write(&file, "101\n").unwrap();
}

#[test]
fn worker_recovery_requires_exact_slot_and_replaced_pid() {
    let (dir, jobs, id) = managed_job();
    std::fs::write(dir.path().join("workers/worker-0.pid"), "100\n").unwrap();
    std::fs::write(dir.path().join("workers/worker-1.pid"), "101\n").unwrap();
    jobs.reconcile_worker(0).unwrap();
    jobs.reconcile_worker(1).unwrap();
    finish_interrupted(&jobs, id);
    assert!(jobs.ensure_project_available("fixture").is_err());
    assert!(!jobs.journal.lock().unwrap().records[&id].native_termination_confirmed);
}
