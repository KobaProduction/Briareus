use super::*;
use crate::jobs::{
    admission::capacity_reserved,
    copy::{confirmed_copy_digest, copy_proof, verified_copy_import},
};

#[test]
fn linked_log_appends_once_and_recovers_only_the_published_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let mut r = linked_record(id);
    r.state = State::Running;
    let mut journal = Journal::open(dir.path()).unwrap();
    let event = json!({"event":"guid_candidate_pair_verified","target":"α".repeat(4096)});
    r.append_project_event(&event).unwrap();
    journal.put(r.clone()).unwrap();
    let path = dir
        .path()
        .join("analyzer-jobs")
        .join(format!(".job-events-{id}.tmp"));
    let file = std::fs::File::open(&path).unwrap();
    let batch = json!([{"event":"service_dependency_pair_verified"},event]);
    checkpoint_record(&mut r, &Progress::default(), batch).unwrap();
    journal.put(r.clone()).unwrap();
    verify_linked_log_prefix(&file, &r, &journal, id, &path);
    verify_linked_log_reopen(dir.path(), id, &r, journal, &path);
}

fn verify_linked_log_prefix(
    file: &std::fs::File,
    r: &Record,
    journal: &Journal,
    id: Uuid,
    path: &Path,
) {
    assert_eq!(file.metadata().unwrap().len(), r.output.len() as u64);
    assert_eq!(r.output.lines().count(), 3);
    assert_eq!(std::fs::read_to_string(path).unwrap(), r.output);
    assert!(journal.dir.metadata(format!("{id}.json")).unwrap().len() < r.output_bytes as u64);
}

fn verify_linked_log_reopen(dir: &Path, id: Uuid, r: &Record, journal: Journal, path: &Path) {
    drop(journal);
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(b"uncommitted")
        .unwrap();
    let reopened = Journal::open(dir).unwrap();
    assert_eq!(reopened.records[&id].state, State::OutcomeUnknown);
    assert_eq!(reopened.records[&id].output, r.output);
    assert!(!path.exists());
    drop(reopened);
    assert_eq!(Journal::open(dir).unwrap().records[&id].output, r.output);
}

#[test]
fn linked_log_rejects_modified_evidence_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let mut r = linked_record(id);
    r.state = State::Running;
    r.append_project_event(&json!({"event":"stored"})).unwrap();
    Journal::open(dir.path()).unwrap().put(r.clone()).unwrap();
    let path = dir
        .path()
        .join("analyzer-jobs")
        .join(format!(".job-events-{id}.tmp"));
    std::fs::write(path, r.output.replace("stored", "forged")).unwrap();
    assert!(Journal::open(dir.path()).is_err());
}

fn linked_large_checkpoint() -> Record {
    let mut record = linked_record(Uuid::new_v4());
    let pair = json!({"event":"guid_candidate_pair_verified",
        "source":"/module/path".repeat(12), "target":"/another/path".repeat(12),
        "relation_sha256":"a".repeat(64),"relation_count":1});
    let line = format!("{pair}\n");
    record.output = line.repeat(MAX_RECORD as usize / line.len());
    record.append_project_event(&pair).unwrap();
    record
}

#[test]
fn linked_checkpoints_outgrow_plain_records_and_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let mut record = linked_large_checkpoint();
    record.job_id = id;
    let expected = record.output.clone();
    assert!(expected.len() > MAX_RECORD as usize);
    assert_eq!(record.output_budget(), expected.len());
    Journal::open(dir.path()).unwrap().put(record).unwrap();
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    let status = jobs.status(&id.to_string()).unwrap();
    assert_eq!(status["output_limit_bytes"], MAX_LINK_OUTPUT);
    assert_eq!(
        status["output_sha256"],
        format!("{:x}", Sha256::digest(&expected))
    );
    assert_eq!(read_corpus(&jobs, id), expected);
}

#[test]
fn only_running_link_jobs_reserve_extra_capacity_and_never_exceed_global_budget() {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = Journal::open(dir.path()).unwrap();
    let linked = linked_record(Uuid::new_v4());
    assert_eq!(linked.output_budget(), MAX_PROJECT_OUTPUT);
    assert_eq!(output_limit(None), MAX_OUTPUT);
    let work = analysis_work(linked.project_spec.as_ref().unwrap(), linked.job_id, None);
    for _ in 0..journal.limits.output_bytes / MAX_LINK_OUTPUT {
        assert!(!capacity_reserved(&journal, &work));
        let mut active = linked_record(Uuid::new_v4());
        active.state = State::Running;
        assert_eq!(active.output_budget(), MAX_LINK_OUTPUT);
        journal.records.insert(active.job_id, active);
    }
    assert!(capacity_reserved(&journal, &work));
    let plain = corpus_record(Uuid::new_v4());
    let work = analysis_work(plain.project_spec.as_ref().unwrap(), plain.job_id, None);
    journal.records.values_mut().next().unwrap().state = State::Succeeded;
    assert!(!capacity_reserved(&journal, &work));
}

#[test]
fn linked_append_at_limit_preserves_the_prior_checkpoint() {
    let mut record = linked_record(Uuid::new_v4());
    let event = json!({"event":"summary"});
    record.output = "x".repeat(MAX_LINK_OUTPUT - event.to_string().len() - 1);
    record.append_project_event(&event).unwrap();
    let digest = record.output_sha256.clone();
    assert!(record.append_project_event(&event).is_err());
    assert_eq!(record.output.len(), MAX_LINK_OUTPUT);
    assert_eq!(record.output_sha256, digest);
}

fn selector_copy_fixture() -> CrossProjectCopyJob {
    CrossProjectCopyJob {
        job_id: Uuid::new_v4().to_string(),
        source_project_id: "ghp_source".into(),
        destination_project_id: "ghp_target".into(),
        source_program_path: "/firmware/program".into(),
        target_folder: "/renamed".into(),
        target_name: "program_copy".into(),
        mode: TransferMode::Copy,
    }
}

#[test]
fn cross_project_selectors_never_accept_overlap_or_traversal() {
    let base = selector_copy_fixture();
    assert!(validate_copy_spec(&base).is_ok());
    let mut same = base.clone();
    same.destination_project_id = "ghp_source".into();
    assert!(validate_copy_spec(&same).is_err());
    let mut path = base.clone();
    path.source_program_path = "/../../etc/shadow".into();
    assert!(validate_copy_spec(&path).is_err());
    let mut target = base.clone();
    target.target_name = "../escape".into();
    assert!(validate_copy_spec(&target).is_err());
}

fn receipt_copy_fixture() -> CrossProjectCopyJob {
    CrossProjectCopyJob {
        job_id: Uuid::new_v4().to_string(),
        source_project_id: "s".into(),
        destination_project_id: "d".into(),
        source_program_path: "/a".into(),
        target_folder: "/".into(),
        target_name: "b".into(),
        mode: TransferMode::Move,
    }
}

#[test]
fn cross_project_copy_receipt_never_claims_move_or_content_proof() {
    let spec = receipt_copy_fixture();
    let export =
        json!({"sha256":"a".repeat(64),"path":"cross-project-transfers/foo.gzf","size_bytes":10});
    let imported =
        json!({"sha256":"a".repeat(64),"result":{"success":true,"folder":"/","program":"b"}});
    assert!(confirmed_copy_digest(&export, "cross-project-transfers/foo.gzf").is_ok());
    assert!(verified_copy_import(&spec, &imported, export["sha256"].as_str().unwrap()).is_ok());
    let proof = copy_proof(&spec, &export, &imported, "/b");
    assert_eq!(proof["success"], true);
    assert_eq!(proof["copy_stage_complete"], true);
    assert_eq!(proof["source_deletion_performed"], false);
    assert_eq!(proof["move_complete"], false);
    assert_eq!(proof["content_identity_verified"], false);
}

fn interrupted_copy_record(id: Uuid) -> Record {
    Record {
        job_id: id,
        project_id: "ghp_origin".into(),
        destination_project_id: Some("ghp_dest".into()),
        operation: "cross_project_copy".into(),
        state: State::OutcomeUnknown,
        native_termination_confirmed: false,
        fingerprint: "immutable-fixture".into(),
        ..Default::default()
    }
}

#[test]
fn interrupted_cross_project_copy_fences_source_and_destination_without_replay() {
    let root = tempfile::tempdir().unwrap();
    let id = Uuid::new_v4();
    let mut journal = Journal::open(root.path()).unwrap();
    let record = interrupted_copy_record(id);
    journal.put(record).unwrap();
    drop(journal);
    let jobs = Jobs::open(root.path(), None, false).unwrap();
    jobs.reconcile_restart().unwrap();
    assert!(jobs.ensure_project_available("ghp_origin").is_err());
    assert!(jobs.ensure_project_available("ghp_dest").is_err());
    assert!(jobs.ensure_project_available("unrelated").is_ok());
    assert_eq!(
        jobs.status(&id.to_string()).unwrap()["state"],
        "outcome_unknown"
    );
}

fn unresolved_worker_fixture(root: &std::path::Path, index: usize) -> Uuid {
    let id = Uuid::new_v4();
    let mut journal = Journal::open(root).unwrap();
    journal
        .put(Record {
            job_id: id,
            project_id: "ghp_blocked".into(),
            operation: "project_analysis".into(),
            worker_index: Some(index),
            worker_pid: Some(42),
            state: State::OutcomeUnknown,
            native_termination_confirmed: false,
            fingerprint: "unconfirmed-fixture".into(),
            ..Default::default()
        })
        .unwrap();
    id
}

#[test]
fn unconfirmed_single_worker_job_does_not_abort_router_reconciliation() {
    let root = tempfile::tempdir().unwrap();
    let id = unresolved_worker_fixture(root.path(), 0);
    let jobs = Jobs::open(root.path(), None, false).unwrap();
    jobs.reconcile_restart().unwrap();
    assert!(jobs.ensure_project_available("ghp_blocked").is_err());
    assert!(jobs.ensure_project_available("ghp_healthy").is_ok());
    let record = jobs.status(&id.to_string()).unwrap();
    assert_eq!(record["state"], "outcome_unknown");
    assert_eq!(record["native_termination_confirmed"], false);
}

#[test]
fn unconfirmed_job_worker_is_exposed_for_quarantine() {
    let root = tempfile::tempdir().unwrap();
    unresolved_worker_fixture(root.path(), 3);
    let jobs = Jobs::open(root.path(), None, false).unwrap();
    assert_eq!(jobs.unresolved_worker_indices().unwrap(), vec![3]);
}
