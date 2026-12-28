use super::*;
async fn populate(j: &AuditJournal) -> AuditTicket {
    let pending = identified_call(j, "server", "slow").await;
    for _ in 0..101 {
        identified_call(j, "ghidra", "quick")
            .await
            .complete(200, None)
            .await
            .unwrap();
    }

    pending
}

fn query(page: &str, anchor: u64) -> search::Search {
    search::Search::parse(
        [
            ("page".into(), page.into()),
            ("size".into(), "25".into()),
            ("before".into(), anchor.to_string()),
            ("sort".into(), "none".into()),
        ]
        .into(),
    )
    .unwrap()
}

async fn finish_pending(j: &AuditJournal, pending: AuditTicket) {
    let cursor = j.recent(None, 100).await.unwrap()["journal_bytes"]
        .as_u64()
        .unwrap();
    let waiter = j.wait_for_change(cursor);
    let finish = async {
        tokio::task::yield_now().await;
        pending.complete(200, None).await.unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let (change, ()) = tokio::join!(waiter, finish);
        change.unwrap();
    })
    .await
    .unwrap();
}

fn assert_oldest_server_first(j: &AuditJournal, later: &AuditTicket) {
    let filtered = search::Search::parse(
        [
            ("page".into(), "1".into()),
            ("service".into(), "server".into()),
            ("sort".into(), "oldest".into()),
        ]
        .into(),
    )
    .unwrap();
    let page = j.search_index(filtered).unwrap();
    assert_eq!(page["total_calls"], 2);
    assert_eq!(page["records"][1]["id"], later.id());
}

#[tokio::test]
async fn history_numbered_pages_and_late_completion() {
    let dir = tempfile::tempdir().unwrap();
    let j = AuditJournal::open(dir.path(), MAX_BYTES).unwrap();
    let pending = populate(&j).await;
    let first = j.recent(None, 100).await.unwrap();
    let anchor = first["journal_bytes"].as_u64().unwrap();
    let last = j.search_index(query("5", anchor)).unwrap();
    assert_eq!(last["records"][1]["phase"], "processing");
    let later = identified_call(&j, "server", "new").await;
    assert_eq!(
        j.search_index(query("5", anchor)).unwrap()["total_calls"],
        102
    );
    finish_pending(&j, pending).await;
    assert_eq!(
        j.search_index(query("5", anchor)).unwrap()["records"][1]["phase"],
        "finished"
    );
    assert_oldest_server_first(&j, &later);
}
