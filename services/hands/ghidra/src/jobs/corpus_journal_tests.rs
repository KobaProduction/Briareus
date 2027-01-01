use super::completion::complete_success;
use super::*;

fn corpus_record(id: Uuid) -> Record {
    serde_json::from_value(json!({
        "job_id":id,"fingerprint":"fixture","project_id":"corpus-fixture",
        "program":"","operation":"project_analysis","state":"succeeded",
        "created_at_ms":0,"updated_at_ms":0,"worker_index":null,"worker_pid":null,
        "output":"","output_bytes":0,"output_sha256":"",
        "output_truncated":false,"output_discarded":false,
        "native_termination_confirmed":true,"error":null,
        "project_spec":{"job_id":id,"project_id":"corpus-fixture","export_c":true}
    }))
    .unwrap()
}

#[test]
fn idle_close_fences_accepted_and_unconfirmed_source_and_destination() {
    let root = tempfile::tempdir().unwrap();
    let jobs = Jobs::open(root.path(), None, false).unwrap();
    let guard = jobs.reserve_idle_close("source").unwrap().unwrap();
    assert!(jobs.reserve_idle_close("source").unwrap().is_none());
    drop(guard);
    check_pending_reservations(&jobs);
    jobs.journal.lock().unwrap().records.clear();
    assert!(jobs.reserve_idle_close("source").unwrap().is_some());
}
fn check_pending_reservations(jobs: &Jobs) {
    let id = Uuid::new_v4();
    let mut record = corpus_record(id);
    record.project_id = "source".into();
    record.destination_project_id = Some("destination".into());
    record.native_termination_confirmed = false;
    for state in [State::Accepted, State::Running, State::OutcomeUnknown] {
        record.state = state;
        jobs.journal
            .lock()
            .unwrap()
            .records
            .insert(id, record.clone());
        assert!(jobs.reserve_idle_close("source").unwrap().is_none());
        assert!(jobs.reserve_idle_close("destination").unwrap().is_none());
        assert!(jobs.reserve_idle_close("other").unwrap().is_some());
    }
}

fn corpus_evidence(record: &mut Record) {
    for index in 0..265 {
        record
            .append_project_event(&json!({
                "event":"program_analysis_verified","path":format!("/fixture/{index}"),
                "evidence":"quoted \"GUID\" \\ path; ".repeat(440)
            }))
            .unwrap();
    }
}

fn stored_corpus(root: &Path) -> (Uuid, String, String) {
    let id = Uuid::new_v4();
    let mut record = corpus_record(id);
    assert_eq!(record.output_budget(), MAX_PROJECT_OUTPUT);
    corpus_evidence(&mut record);
    assert!(record.output.len() > MAX_OUTPUT);
    assert!(record.output.len() < MAX_PROJECT_OUTPUT);
    let expected = record.output.clone();
    let digest = record.output_sha256.clone();
    let too_large = json!({"event":"oversized","evidence":"x".repeat(MAX_PROJECT_OUTPUT)});
    assert!(record.append_project_event(&too_large).is_err());
    assert_eq!(record.output, expected);
    Journal::open(root).unwrap().put(record).unwrap();
    (id, expected, digest)
}

fn read_corpus(jobs: &Jobs, id: Uuid) -> String {
    let mut cursor = 0;
    let mut collected = String::new();
    loop {
        let page = jobs.read(&id.to_string(), cursor, MAX_READ).unwrap();
        collected.push_str(page["output"].as_str().unwrap());
        let next = page["next_cursor"].as_u64().unwrap() as usize;
        if page["eof"] == true {
            break;
        }
        assert!(next > cursor);
        cursor = next;
    }
    collected
}

fn verify_corpus(jobs: &Jobs, id: Uuid, expected: &str, digest: &str) {
    assert_eq!(read_corpus(jobs, id), expected);
    assert_eq!(
        jobs.status(&id.to_string()).unwrap()["output_sha256"],
        digest
    );
    let capacity = jobs.list("corpus-fixture", 0, 10).unwrap();
    assert_eq!(
        capacity["retained_output_budget_reserved_bytes"],
        MAX_PROJECT_OUTPUT
    );
    jobs.discard_output(&id.to_string(), digest).unwrap();
    assert_eq!(
        jobs.list("corpus-fixture", 0, 10).unwrap()["retained_output_budget_reserved_bytes"],
        0
    );
}

#[test]
fn corpus_checkpoint_budget_and_cursor_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (id, expected, digest) = stored_corpus(dir.path());
    let jobs = Jobs::open(dir.path(), None, false).unwrap();
    verify_corpus(&jobs, id, &expected, &digest);
}

fn linked_record(id: Uuid) -> Record {
    let mut record = corpus_record(id);
    record.project_spec.as_mut().unwrap().link_guid_candidates = true;
    record
}

fn warning_record() -> Record {
    let mut r = linked_record(Uuid::new_v4());
    r.state = State::Partial;
    r.project_progress = Some(Progress {
        stage: "finished".into(),
        total: 1,
        verified: 1,
        export_complete: 1,
        guid_discovery_incomplete: 1,
        service_evidence_incomplete: true,
        ..Default::default()
    });
    r.append_project_event(&json!({"event":"inventory","scope_sha256":"a".repeat(64)}))
        .unwrap();
    r.append_project_event(&json!({"event":"program_verified","path":"/a","name":"a",
        "guid_discovery":{"complete":false,"blocked_count":3,"samples":[
            {"state":"blocked","reason":"conflict","address":"1000"}]}}))
        .unwrap();
    r
}

#[test]
fn warning_view_preserves_partial_state_and_blocks_job_selection() {
    let mut r = warning_record();
    let mut view = r.public();
    review::attach(&r, &mut view).unwrap();
    assert_eq!(view["analysis_outcome"], "completed_with_warnings");
    assert_eq!(view["state"], "partial");
    assert_eq!(view["manual_review"]["items"][0]["address"], "1000");
    assert_eq!(view["manual_review"]["omitted_objects"], 2);
    let closure = json!({"read_only_partial_graph":true,"complete_for_recorded_graph":false,"native_import_paths":["/a"]});
    assert!(confirmed_closure_paths(&closure, r.project_spec.as_ref().unwrap()).is_err());
    r.project_progress.as_mut().unwrap().failed = 1;
    assert!(!review::warning_only(&r));
}

fn missing_functions_fixture() -> (Record, Work, Progress, Value) {
    let id = Uuid::new_v4();
    let mut r = corpus_record(id);
    let work = analysis_work(r.project_spec.as_ref().unwrap(), id, None);
    let p = Progress {
        stage: "finished".into(),
        total: 1,
        verified: 1,
        export_incomplete: 1,
        functions_failed: 1,
        functions_succeeded: 3,
        ..Default::default()
    };
    r.append_project_event(&missing_function_event()).unwrap();
    let summary = json!({"event":"summary","success":false,"cancelled":false});
    r.project_progress = Some(p.clone());
    complete_success(&mut r, &work, summary.clone());
    (r, work, p, summary)
}

fn missing_function_event() -> Value {
    json!({"event":"program_verified","path":"/module",
        "export":{"artifact":{"workspace_path":"a.ndjson","coverage":{"failed":1}}}})
}

#[test]
fn confirmed_missing_functions_are_partial_only_with_usable_output() {
    let (mut r, work, mut p, summary) = missing_functions_fixture();
    let mut view = r.public();
    review::attach(&r, &mut view).unwrap();
    assert_eq!(view["state"], "partial");
    assert_eq!(view["analysis_outcome"], "incomplete_c_export");
    assert_eq!(view["manual_review"]["items"][0]["reference"], "a.ndjson");
    verify_primary_failure_fields(&mut r, &work, &p, &summary);
    p.functions_succeeded = 0;
    r.project_progress = Some(p);
    complete_success(&mut r, &work, summary);
    assert_eq!(r.state, State::Failed);
}

fn verify_primary_failure_fields(r: &mut Record, work: &Work, p: &Progress, summary: &Value) {
    for key in [
        "functions_unknown",
        "functions_not_attempted",
        "failed",
        "skipped",
        "firmware_failed",
        "firmware_mapping_unavailable",
        "export_complete",
    ] {
        let mut invalid = json!(p);
        invalid[key] = json!(1);
        r.project_progress = Some(serde_json::from_value(invalid).unwrap());
        complete_success(r, work, summary.clone());
        assert_eq!(r.state, State::Failed, "{key}");
    }
}

fn incomplete_relation_record() -> Record {
    let mut r = linked_record(Uuid::new_v4());
    r.state = State::Failed;
    r.project_progress = Some(Progress {
        stage: "finished".into(),
        total: 2,
        verified: 2,
        export_complete: 1,
        export_incomplete: 1,
        functions_failed: 1,
        guid_candidate_pairs: 1,
        native_import_bindings: 1,
        ..Default::default()
    });
    append_incomplete_relation_record_events(&mut r);
    r
}

fn append_incomplete_relation_record_events(r: &mut Record) {
    let hash = "a".repeat(64);
    for event in [
        json!({"event":"inventory","scope_sha256":hash,"inventory_sha256":null,"programs":[{"path":"/a"},{"path":"/b"}]}),
        json!({"event":"guid_candidate_plan","scope_sha256":hash,"receipts":"native_source_v1","pairs":1}),
        json!({"event":"firmware_source_verified","scope_sha256":hash,"source":0,"edges":[[1,1,-1]],
            "verified":true,"resolved_calls":0,"workers":1,"batches":1,"relation_sha256":hash,
            "dispatch_relation_count":0,"relation_count":0,"interface_candidate_count":0}),
        json!({"event":"guid_candidate_summary","complete":true,"pairs":1,"resolved_calls":0,
            "dispatch_incomplete":false,"service_evidence_incomplete":false}),
    ] {
        r.append_project_event(&event).unwrap();
    }
}

#[test]
fn incomplete_export_permits_only_a_verified_read_only_graph() {
    let mut r = incomplete_relation_record();
    let spec = confirmed_relation_job(&r, "corpus-fixture").unwrap();
    let closure = relation_result(&r, "corpus-fixture", "id", &["/a".into()], false).unwrap();
    assert_eq!(closure["source_job_state"], "failed");
    assert_eq!(closure["read_only_partial_graph"], true);
    assert_eq!(closure["dependency_paths"], json!(["/a", "/b"]));
    assert!(confirmed_closure_paths(&closure, spec).is_err());
    assert!(confirmed_relation_job(&r, "other").is_err());
    r.state = State::Partial;
    r.project_progress.as_mut().unwrap().functions_succeeded = 1;
    assert!(confirmed_relation_job(&r, "corpus-fixture").is_ok());
    assert_incomplete_export_rejects_lost_proofs(r);
}

fn service_warning_record() -> Record {
    let mut r = linked_record(Uuid::new_v4());
    r.state = State::Partial;
    let spec = r.project_spec.as_mut().unwrap();
    spec.export_c = false;
    spec.link_service_evidence = true;
    r.project_progress = Some(Progress {
        stage: "finished".into(),
        total: 2,
        verified: 2,
        guid_candidate_pairs: 1,
        service_evidence_incomplete: true,
        ..Default::default()
    });
    append_service_warning_record_events(&mut r);
    r
}

fn append_service_warning_record_events(r: &mut Record) {
    let hash = "b".repeat(64);
    for event in [
        json!({"event":"inventory","scope_sha256":hash,"inventory_sha256":null,"programs":[{"path":"/a"},{"path":"/b"}]}),
        json!({"event":"service_evidence_incomplete","path":"/a","bounded":true}),
        json!({"event":"guid_candidate_plan","scope_sha256":hash,"receipts":"native_source_v1","pairs":1}),
        json!({"event":"firmware_source_verified","scope_sha256":hash,"source":0,"edges":[[1,0,-1]],
            "verified":true,"resolved_calls":0,"workers":1,"batches":1,"relation_sha256":hash,
            "dispatch_relation_count":0,"relation_count":0,"interface_candidate_count":0}),
        json!({"event":"guid_candidate_summary","complete":true,"pairs":1,"resolved_calls":0,
            "dispatch_incomplete":false,"service_evidence_incomplete":true}),
    ] {
        r.append_project_event(&event).unwrap();
    }
}

#[test]
fn service_only_warning_allows_readback_without_job_selection() {
    let r = service_warning_record();
    let spec = confirmed_relation_job(&r, "corpus-fixture").unwrap();
    let closure = relation_result(&r, "corpus-fixture", "id", &["/a".into()], true).unwrap();
    assert_eq!(closure["source_job_state"], "partial");
    assert_eq!(closure["read_only_partial_graph"], true);
    assert_eq!(closure["complete_for_recorded_graph"], false);
    assert!(confirmed_closure_paths(&closure, spec).is_err());
    assert_incomplete_export_rejects_lost_proofs(r);
}

fn assert_incomplete_export_rejects_lost_proofs(mut r: Record) {
    r.project_progress
        .as_mut()
        .unwrap()
        .guid_candidate_incomplete = true;
    assert!(confirmed_relation_job(&r, "corpus-fixture").is_err());
    r.project_progress
        .as_mut()
        .unwrap()
        .guid_candidate_incomplete = false;
    r.error = Some("transport error".into());
    assert!(confirmed_relation_job(&r, "corpus-fixture").is_err());
    r.error = None;
    r.native_termination_confirmed = false;
    assert!(confirmed_relation_job(&r, "corpus-fixture").is_err());
    r.native_termination_confirmed = true;
    r.output.push(' ');
    assert!(confirmed_relation_job(&r, "corpus-fixture").is_err());
}

fn compact(jobs: &Jobs, project: &str) -> Value {
    let page = jobs.list_view(project, (0, 10), true, None).unwrap();
    assert_eq!(page["count"], 1);
    page["jobs"][0].clone()
}

fn watch_commits(jobs: &Jobs) -> std::sync::mpsc::Receiver<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    jobs.journal.lock().unwrap().notify = Some(Box::new(move |project| {
        tx.send(project.to_owned()).unwrap();
    }));
    rx
}

type Hints = std::sync::mpsc::Receiver<String>;
fn begin_corpus(jobs: &Jobs, id: Uuid, hints: &Hints) -> watch::Receiver<bool> {
    let mut record = corpus_record(id);
    record.state = State::Accepted;
    let (cancel, receiver) = watch::channel(false);
    jobs.journal
        .lock()
        .unwrap()
        .cancellations
        .insert(id, cancel);
    jobs.journal.lock().unwrap().put(record.clone()).unwrap();
    assert_eq!(hints.try_recv().unwrap(), "corpus-fixture");
    assert_eq!(compact(jobs, "corpus-fixture")["state"], "accepted");

    record.state = State::Running;
    jobs.journal.lock().unwrap().put(record).unwrap();
    assert_eq!(hints.try_recv().unwrap(), "corpus-fixture");
    assert_eq!(compact(jobs, "corpus-fixture")["state"], "running");
    receiver
}

fn verify_checkpoints(jobs: &Jobs, id: Uuid, hints: &Hints) {
    for verified in [1, 2] {
        let progress = Progress {
            verified,
            total: 3,
            ..Default::default()
        };
        jobs.checkpoint(id, &progress, json!({"event":"program_verified"}))
            .unwrap();
        let project = hints.try_recv().unwrap();
        let row = compact(jobs, &project);
        assert_eq!(row["verified"], verified);
        assert_eq!(row["total"], 3);
    }
}

#[test]
fn journal_notifies_running_checkpoints_and_cancellation_after_commit() {
    let root = tempfile::tempdir().unwrap();
    let jobs = Jobs::open(root.path(), None, false).unwrap();
    let hints = watch_commits(&jobs);
    let id = Uuid::new_v4();
    let receiver = begin_corpus(&jobs, id, &hints);
    verify_checkpoints(&jobs, id, &hints);
    jobs.cancel(&id.to_string()).unwrap();
    assert!(*receiver.borrow());
    let project = hints.try_recv().unwrap();
    assert_eq!(compact(&jobs, &project)["cancel_requested"], true);
    assert!(hints.try_recv().is_err());
}

fn copy_record() -> Record {
    Record {
        job_id: Uuid::new_v4(),
        operation: "cross_project_copy".into(),
        project_id: "source".into(),
        destination_project_id: Some("destination".into()),
        ..Default::default()
    }
}

#[test]
fn copy_commits_notify_both_project_queues_and_failed_writes_do_not() {
    let root = tempfile::tempdir().unwrap();
    let jobs = Jobs::open(root.path(), None, false).unwrap();
    let hints = watch_commits(&jobs);
    let mut copy = copy_record();
    for state in [State::Accepted, State::Running, State::Succeeded] {
        copy.state = state;
        jobs.journal.lock().unwrap().put(copy.clone()).unwrap();
        for project in ["source", "destination"] {
            assert_eq!(hints.try_recv().unwrap(), project);
            assert_eq!(compact(&jobs, project)["state"], json!(state));
        }
        assert!(hints.try_recv().is_err());
    }
    jobs.journal.lock().unwrap().failed = true;
    assert!(jobs.journal.lock().unwrap().put(copy).is_err());
    assert!(hints.try_recv().is_err());
}

#[path = "corpus_journal_tests/linked.rs"]
mod linked;
