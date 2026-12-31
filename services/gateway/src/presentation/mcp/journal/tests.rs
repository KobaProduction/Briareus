use super::*;

fn temp() -> std::path::PathBuf {
    static ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    std::env::temp_dir().join(format!(
        "briareus-gateway-audit-{}-{}",
        std::process::id(),
        ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

fn principal() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "fixture-user".into(),
        client_id: "fixture-client".into(),
        username: "fixture-user".into(),
        display_name: "Fixture".into(),
        roles: vec![],
        scopes: vec![],
        expires_at: 1_900_000_000,
    }
}

fn tool(name: &str, outcome: super::super::audit::ResultKind) -> ToolObservation {
    ToolObservation {
        tool: name.into(),
        outcome,
        trace: None,
    }
}

async fn complete_call(
    journal: &AuditJournal,
    service: &str,
    status: u16,
    observation: Option<ToolObservation>,
) {
    journal
        .begin(service, &principal(), &Method::POST)
        .await
        .unwrap()
        .complete(status, observation)
        .await
        .unwrap();
}

async fn identified_call(journal: &AuditJournal, service: &str, name: &str) -> AuditTicket {
    let ticket = journal
        .begin(service, &principal(), &Method::POST)
        .await
        .unwrap();
    journal.identify(ticket.id(), name.into()).await.unwrap();
    ticket
}

fn assert_first_journal_records(rows: &[Value]) {
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["event"], "started");
    assert_eq!(rows[1]["mcp_outcome"], "succeeded");
    assert_eq!(rows[2]["service"], "ghidra");
    assert_eq!(rows[3]["tool"], "run_analysis");
    assert_eq!(rows[4]["mcp_outcome"], "interrupted");
}

async fn assert_reopened_interruption(path: &std::path::Path, rows: &[Value]) {
    let reopened = AuditJournal::open(path, MAX_BYTES).unwrap();
    assert_eq!(reopened.read_all().unwrap(), rows);
    assert_eq!(
        reopened.recent(None, 1).await.unwrap()["records"][0]["phase"],
        "interrupted"
    );
    drop(reopened);
}

async fn write_successful_action(journal: &AuditJournal) {
    complete_call(
        journal,
        "analysis-g",
        200,
        Some(tool(
            "list_actions",
            super::super::audit::ResultKind::Succeeded,
        )),
    )
    .await;
}

async fn write_interrupted_action(journal: &AuditJournal) -> Vec<Value> {
    let unknown = identified_call(journal, "ghidra", "run_analysis").await;
    assert_eq!(
        journal.recent(None, 1).await.unwrap()["records"][0]["phase"],
        "processing"
    );
    drop(unknown);
    journal.read_all().unwrap()
}

async fn write_interruption_fixture(journal: &AuditJournal) -> Vec<Value> {
    write_successful_action(journal).await;
    let rows = write_interrupted_action(journal).await;
    assert_first_journal_records(&rows);
    rows
}

async fn assert_invalid_pages(journal: &AuditJournal) {
    assert!(journal.page(1, 2048).await.is_err());
    assert!(journal.page(u64::MAX, 2048).await.is_err());
    assert!(journal.page(0, 1000).await.is_err());
}

#[tokio::test]
async fn journal_persists_started_completed_and_interruption_without_panel() {
    let path = temp();
    let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
    let rows = write_interruption_fixture(&journal).await;
    assert_eq!(
        journal.recent(None, 1).await.unwrap()["records"][0]["phase"],
        "interrupted"
    );
    assert_invalid_pages(&journal).await;
    drop(journal);
    assert_reopened_interruption(&path, &rows).await;
    fs::remove_dir_all(path).unwrap();
}

async fn write_server_success(journal: &AuditJournal) {
    complete_call(
        journal,
        "server",
        200,
        Some(tool(
            "terminal_exec",
            super::super::audit::ResultKind::Succeeded,
        )),
    )
    .await;
}

async fn write_ghidra_failure(journal: &AuditJournal) {
    complete_call(
        journal,
        "ghidra",
        500,
        Some(tool(
            "worker_status",
            super::super::audit::ResultKind::RpcError,
        )),
    )
    .await;
}

async fn write_completed_recent_calls(journal: &AuditJournal) {
    write_server_success(journal).await;
    write_ghidra_failure(journal).await;
}

async fn write_recent_fixture(journal: &AuditJournal) -> AuditTicket {
    write_completed_recent_calls(journal).await;
    identified_call(journal, "playwright", "browser_open").await
}

fn assert_recent_order(rows: &[Value]) {
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["service"], "playwright");
    assert_eq!(rows[0]["phase"], "processing");
    assert!(rows[0]["duration_ms"].is_null());
    assert_eq!(rows[1]["service"], "ghidra");
    assert_eq!(rows[1]["http_status"], 500);
    assert_eq!(rows[1]["phase"], "finished");
    assert_eq!(rows[2]["service"], "server");
    assert_eq!(rows[2]["tool"], "terminal_exec");
    assert_eq!(rows[2]["mcp_outcome"], "succeeded");
    assert_eq!(rows[2]["phase"], "finished");
}

fn assert_recent_privacy(recent: &Value) {
    assert!(recent.to_string().find("fixture-user").is_none());
    assert!(recent.to_string().find("fixture-client").is_none());
}

async fn assert_recent_projection(journal: &AuditJournal) {
    let recent = journal.recent(None, 3).await.unwrap();
    assert_recent_order(recent["records"].as_array().unwrap());
    assert_recent_privacy(&recent);
    assert_eq!(
        journal.recent(None, 1).await.unwrap()["records"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(journal.recent(None, 0).await.is_err());
}

#[tokio::test]
async fn recent_calls_pair_outcomes_and_hide_principals() {
    let path = temp();
    let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
    let running = write_recent_fixture(&journal).await;
    assert_recent_projection(&journal).await;
    drop(running);
    assert_eq!(
        journal.recent(None, 1).await.unwrap()["records"][0]["phase"],
        "interrupted"
    );
    drop(journal);
    fs::remove_dir_all(path).unwrap();
}

mod pagination;

fn failure_query() -> search::Search {
    search::Search::parse(
        [
            ("status".into(), "failed".into()),
            ("service".into(), "ghidra".into()),
            ("tool".into(), "worker_status".into()),
            ("min".into(), "0".into()),
        ]
        .into(),
    )
    .unwrap()
}
fn assert_search_cursor(reopened: &AuditJournal) {
    let first = reopened.search_index(Default::default()).unwrap();
    let before = first["next_before"].to_string();
    let second = reopened
        .search_index(search::Search::parse([("before".into(), before)].into()).unwrap())
        .unwrap();
    assert_eq!(second["records"].as_array().unwrap().len(), 2);
    assert_eq!(second["has_more"], false);
}
#[tokio::test]
async fn history_search_survives_replay_and_skips_unrelated_pages() {
    let path = temp();
    let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
    write_ghidra_failure(&journal).await;
    for _ in 0..101 {
        write_server_success(&journal).await;
    }
    let page = journal.search_index(failure_query()).unwrap();
    assert_eq!(page["records"].as_array().unwrap().len(), 1);
    assert_eq!(page["records"][0]["id"], 0);
    assert!(!page.to_string().contains("fixture-user"));
    drop(journal);
    let reopened = AuditJournal::open(&path, MAX_BYTES).unwrap();
    assert_eq!(page, reopened.search_index(failure_query()).unwrap());
    assert_search_cursor(&reopened);
    drop(reopened);
    fs::remove_dir_all(path).unwrap();
}

async fn write_page_fixture(journal: &AuditJournal) {
    for _ in 0..180 {
        complete_call(
            journal,
            "ghidra",
            200,
            Some(tool(
                "list_actions",
                super::super::audit::ResultKind::Succeeded,
            )),
        )
        .await;
    }
}

async fn read_all_pages(journal: &AuditJournal) -> Vec<Value> {
    let mut cursor = 0u64;
    let mut records = Vec::new();
    loop {
        let page = journal.page(cursor, 65536).await.unwrap();
        assert!(page["records"].as_array().unwrap().len() <= 128);
        let next = page["next_cursor"].as_u64().unwrap();
        records.extend(page["records"].as_array().unwrap().iter().cloned());
        if page["eof"] == true {
            return records;
        }
        assert!(next > cursor);
        cursor = next;
    }
}

async fn assert_recent_pagination(journal: &AuditJournal) {
    let first = journal.recent(None, 100).await.unwrap();
    assert_eq!(first["total_calls"], 180);
    assert_eq!(first["records"].as_array().unwrap().len(), 100);
    assert_eq!(first["has_more"], true);
    let second = journal
        .recent(first["next_before"].as_u64(), 100)
        .await
        .unwrap();
    assert_eq!(second["total_calls"], 180);
    assert_eq!(second["records"].as_array().unwrap().len(), 80);
    assert_eq!(second["has_more"], false);
    assert!(
        first["records"][99]["id"].as_u64().unwrap() > second["records"][0]["id"].as_u64().unwrap()
    );
}

#[tokio::test]
async fn journal_pages_are_bounded_complete_and_recoverable() {
    let path = temp();
    let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
    write_page_fixture(&journal).await;
    assert_eq!(read_all_pages(&journal).await.len(), 360);
    assert_recent_pagination(&journal).await;
    drop(journal);
    let reopened = AuditJournal::open(&path, MAX_BYTES).unwrap();
    assert_eq!(
        reopened.recent(None, 100).await.unwrap()["total_calls"],
        180
    );
    drop(reopened);
    fs::remove_dir_all(path).unwrap();
}

async fn assert_protocol_projection(journal: &AuditJournal, running: &AuditTicket) {
    let current = journal.recent(None, 100).await.unwrap();
    assert_eq!(current["total_calls"], 1);
    assert_eq!(current["records"].as_array().unwrap().len(), 1);
    assert_eq!(current["records"][0]["tool"], "list.tools");
    assert_eq!(current["records"][0]["phase"], "processing");
    assert_eq!(journal.read_all().unwrap().len(), 4);
    assert_ne!(running.id(), 0);
}

#[tokio::test]
async fn protocol_requests_remain_in_raw_audit_but_not_tool_history() {
    let path = temp();
    let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
    complete_call(&journal, "server", 200, None).await;
    let running = identified_call(&journal, "server", "list.tools").await;
    assert_protocol_projection(&journal, &running).await;
    drop(running);
    drop(journal);
    let reopened = AuditJournal::open(&path, MAX_BYTES).unwrap();
    assert_eq!(reopened.recent(None, 100).await.unwrap()["total_calls"], 1);
    assert_eq!(
        reopened.recent(None, 100).await.unwrap()["records"][0]["tool"],
        "list.tools"
    );
    drop(reopened);
    fs::remove_dir_all(path).unwrap();
}

#[tokio::test]
async fn journal_refuses_second_writer_and_full_capacity() {
    let path = temp();
    let journal = AuditJournal::open(&path, 65536).unwrap();
    assert!(AuditJournal::open(&path, 65536).is_err());
    let mut full = false;
    for _ in 0..500 {
        let ticket = journal.begin("ghidra", &principal(), &Method::POST).await;
        match ticket {
            Ok(ticket) => ticket.complete(200, None).await.unwrap(),
            Err(_) => {
                full = true;
                break;
            }
        }
    }
    assert!(full);
    drop(journal);
    fs::remove_dir_all(path).unwrap();
}

#[tokio::test]
async fn recovered_previous_process_pending_entry_is_interrupted_not_processing() {
    let path = temp();
    let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
    drop(journal);
    append_crash_fixture(&path);
    assert_crash_recovery(&path).await;
    fs::remove_dir_all(path).unwrap();
}

fn append_crash_fixture(path: &std::path::Path) {
    let file = path.join("events.ndjson");
    let record = json!({
        "event":"started", "id":0,"at_ms":now_ms(),"service":"server",
        "subject":"fixture-user", "client_id":"fixture-client", "http_method":"POST",
    });
    OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(&serialize(record).unwrap())
        .unwrap();
    let identified = json!({"event":"identified", "id":0, "tool":"terminal_exec"});
    OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(&serialize(identified).unwrap())
        .unwrap();
}

async fn assert_crash_recovery(path: &std::path::Path) {
    let reopened = AuditJournal::open(path, MAX_BYTES).unwrap();
    let latest = reopened.recent(None, 1).await.unwrap();
    assert_eq!(latest["records"][0]["phase"], "interrupted");
    assert_eq!(latest["records"][0]["mcp_outcome"], Value::Null);
    assert_eq!(latest["total_calls"], 1);
    drop(reopened);
}

#[tokio::test]
async fn completed_http_without_observable_tool_result_is_finished_not_pending() {
    let path = temp();
    let journal = AuditJournal::open(&path, MAX_BYTES).unwrap();
    let pending = identified_call(&journal, "server", "terminal_exec").await;
    pending.complete(200, None).await.unwrap();
    let latest = journal.recent(None, 1).await.unwrap();
    assert_eq!(latest["records"][0]["phase"], "finished");
    assert_eq!(latest["records"][0]["mcp_outcome"], "unknown");
    assert_eq!(latest["records"][0]["http_status"], 200);
    drop(journal);
    fs::remove_dir_all(path).unwrap();
}

fn append_incomplete_test_tail(path: &std::path::Path) -> u64 {
    let file = path.join("events.ndjson");
    let committed = fs::metadata(&file).unwrap().len();
    OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(br#"{"event":"id"#)
        .unwrap();
    committed
}

#[tokio::test]
async fn incomplete_final_append_is_preserved_and_recovered() {
    let path = temp();
    let journal = AuditJournal::open(&path, 65536).unwrap();
    complete_call(&journal, "server", 200, None).await;
    let original = journal.read_all().unwrap();
    drop(journal);
    let file = path.join("events.ndjson");
    let committed = append_incomplete_test_tail(&path);
    let recovered = AuditJournal::open(&path, 65536).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().len(), committed);
    assert_eq!(recovered.read_all().unwrap(), original);
    assert_eq!(
        fs::read(path.join(format!("events.incomplete-tail.{committed}"))).unwrap(),
        br#"{"event":"id"#
    );
    drop(recovered);
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn incomplete_tail_without_prior_record_is_recovered() {
    let path = temp();
    let journal = AuditJournal::open(&path, 65536).unwrap();
    drop(journal);
    append_incomplete_test_tail(&path);
    let reopened = AuditJournal::open(&path, 65536).unwrap();
    assert!(reopened.read_all().unwrap().is_empty());
    assert_eq!(
        fs::read(path.join("events.incomplete-tail.0")).unwrap(),
        br#"{"event":"id"#
    );
    drop(reopened);
    fs::remove_dir_all(path).unwrap();
}
#[test]
fn oversized_incomplete_tail_is_refused_without_mutation() {
    let path = temp();
    let journal = AuditJournal::open(&path, 65536).unwrap();
    drop(journal);
    let file = path.join("events.ndjson");
    fs::write(&file, vec![b'x'; MAX_RECORD_BYTES + 2]).unwrap();
    assert!(AuditJournal::open(&path, 65536).is_err());
    assert_eq!(
        fs::metadata(&file).unwrap().len(),
        (MAX_RECORD_BYTES + 2) as u64
    );
    fs::remove_dir_all(path).unwrap();
}

#[test]
fn malformed_complete_record_is_preserved_and_refused() {
    let path = temp();
    let journal = AuditJournal::open(&path, 65536).unwrap();
    drop(journal);
    let file = path.join("events.ndjson");
    OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap()
        .write_all(b"{invalid}\n")
        .unwrap();
    assert!(AuditJournal::open(&path, 65536).is_err());
    assert!(fs::metadata(&file).unwrap().len() > 0);
    assert!(!path.join("events.incomplete-tail.0").exists());
    fs::remove_dir_all(path).unwrap();
}
