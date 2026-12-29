use super::*;

fn copy(source: &str, target: &str, state: State) -> Record {
    Record {
        job_id: Uuid::new_v4(),
        project_id: source.into(),
        destination_project_id: Some(target.into()),
        operation: "cross_project_copy".into(),
        transfer_progress: Some(json!({
            "worker_source":{"repository_identity":source},
            "worker_destination":{"repository_identity":target}
        })),
        state,
        ..Default::default()
    }
}

#[test]
fn completed_copies_count_both_directions_before_pagination() {
    let root = tempfile::tempdir().unwrap();
    let mut journal = Journal::open(root.path()).unwrap();
    seed(&mut journal);
    let summary = listed_job_window(&journal, "a", (1, 1), true, Some("a"));
    assert_eq!(summary["returned"], 1);
    assert_eq!(
        summary["completed_copies"],
        json!({"incoming":2,"outgoing":1,"incomplete":false})
    );
    assert!(
        listed_job_window(&journal, "a", (0, 1), false, Some("a"))
            .get("completed_copies")
            .is_none()
    );
}

#[test]
fn legacy_copy_receipts_are_not_attributed_by_path() {
    let root = tempfile::tempdir().unwrap();
    let mut journal = Journal::open(root.path()).unwrap();
    let mut legacy = copy("a", "b", State::Succeeded);
    legacy.transfer_progress = None;
    journal.records.insert(legacy.job_id, legacy);
    let summary = listed_job_window(&journal, "a", (0, 1), true, Some("a"));
    assert_eq!(
        summary["completed_copies"],
        json!({"incoming":0,"outgoing":0,"incomplete":true})
    );
    assert!(
        listed_job_window(&journal, "a", (0, 1), true, None)
            .get("completed_copies")
            .is_none()
    );
}

#[test]
fn renamed_repository_keeps_confirmed_transfers_and_reused_path_does_not() {
    let root = tempfile::tempdir().unwrap();
    let mut journal = Journal::open(root.path()).unwrap();
    let mut record = copy("a", "b", State::Succeeded);
    record.transfer_progress.as_mut().unwrap()["worker_source"]["repository_identity"] =
        json!("original");
    journal.records.insert(record.job_id, record);
    let summary = listed_job_window(&journal, "renamed", (0, 1), true, Some("original"));
    assert_eq!(summary["completed_copies"]["outgoing"], 1);
    let summary = listed_job_window(&journal, "a", (0, 1), true, Some("replacement"));
    assert_eq!(summary["completed_copies"]["outgoing"], 0);
}

fn seed(journal: &mut Journal) {
    for row in [
        copy("a", "b", State::Succeeded),
        copy("b", "a", State::Succeeded),
        copy("c", "a", State::Succeeded),
        copy("a", "c", State::OutcomeUnknown),
        copy("c", "b", State::Succeeded),
    ] {
        journal.records.insert(row.job_id, row);
    }
}
