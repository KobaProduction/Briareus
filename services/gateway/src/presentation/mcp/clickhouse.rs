//! Asynchronous, replayable projection of Gateway's durable MCP audit into ClickHouse.
//! No MCP execution or admission waits for this analytical sink.
use super::journal::AuditJournal;
use crate::config::ClickHouseConfig;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Notify;

pub(super) fn start(
    journal: AuditJournal,
    notify: Arc<Notify>,
    config: ClickHouseConfig,
    root: PathBuf,
) {
    tokio::spawn(deliver(journal, notify, config, root));
}

async fn deliver(
    journal: AuditJournal,
    notify: Arc<Notify>,
    config: ClickHouseConfig,
    root: PathBuf,
) {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
    else {
        return;
    };
    let cursor_file = root.join("clickhouse.cursor");
    let mut cursor = read_cursor(&cursor_file).unwrap_or(0);
    let mut unavailable = false;
    loop {
        let result = drain(&client, &journal, &config, &cursor_file, &mut cursor).await;
        unavailable = handle_delivery_result(result, unavailable, &notify).await;
    }
}

async fn handle_delivery_result(
    result: Result<(), ()>,
    unavailable: bool,
    notify: &Notify,
) -> bool {
    match result {
        Ok(()) => {
            if unavailable {
                eprintln!("Gateway ClickHouse MCP projection recovered");
            }
            notify.notified().await;
            false
        }
        Err(()) => {
            if !unavailable {
                eprintln!(
                    "Gateway ClickHouse MCP projection unavailable; durable journal retained"
                );
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
            true
        }
    }
}

fn read_cursor(path: &std::path::Path) -> Result<u64, ()> {
    match std::fs::read_to_string(path) {
        Ok(value) => value.trim().parse().map_err(|_| ()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(_) => Err(()),
    }
}

fn persist_cursor(path: &std::path::Path, cursor: u64) -> Result<(), ()> {
    use std::io::Write;
    let tmp = path.with_extension("cursor.tmp");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).map_err(|_| ())?;
    writeln!(file, "{cursor}").map_err(|_| ())?;
    file.sync_all().map_err(|_| ())?;
    std::fs::rename(tmp, path).map_err(|_| ())
}

fn project_call(node: &str, value: &Value) -> Option<Value> {
    let id = value.get("id")?.as_u64()?;
    let tool = value.get("tool")?.as_str()?;
    if !super::audit::valid_name(tool) {
        return None;
    }
    let timestamp = value.get("occurred_at_ms")?.as_u64()?;
    let event_time = chrono::DateTime::from_timestamp_millis(timestamp as i64)?.to_rfc3339();
    Some(json!({
        "node_id":node,"call_id":id,"event_time":event_time,
        "hand":value.get("service").and_then(Value::as_str).unwrap_or(""),
        "tool":tool,"phase":value.get("phase").and_then(Value::as_str).unwrap_or("unknown"),
        "version":if value["phase"] == "processing" { 1 } else { 2 },
        "outcome":value.get("mcp_outcome").and_then(Value::as_str).unwrap_or(""),
        "http_status":value.get("http_status").and_then(Value::as_u64).unwrap_or(0),
        "duration_ms":value.get("duration_ms").and_then(Value::as_f64).unwrap_or(0.0)
    }))
}

async fn drain(
    client: &reqwest::Client,
    journal: &AuditJournal,
    config: &ClickHouseConfig,
    cursor_file: &std::path::Path,
    cursor: &mut u64,
) -> Result<(), ()> {
    loop {
        let page = journal.page(*cursor, 65536).await.map_err(|_| ())?;
        let next = page["next_cursor"].as_u64().ok_or(())?;
        let batch = project_page(journal, &config.node, &page).await?;
        if !batch.is_empty() {
            insert(client, config, batch).await?;
        }
        persist_cursor(cursor_file, next)?;
        *cursor = next;
        if page["eof"] == true {
            return Ok(());
        }
    }
}

async fn project_page(journal: &AuditJournal, node: &str, page: &Value) -> Result<String, ()> {
    let mut batch = String::new();
    for record in page["records"].as_array().ok_or(())? {
        if !matches!(record["event"].as_str(), Some("identified" | "completed")) {
            continue;
        }
        let id = record["id"].as_u64().ok_or(())?;
        if let Some(summary) = journal.tool_summary(id).await.map_err(|_| ())?
            && let Some(row) = project_call(node, &summary)
        {
            batch.push_str(&row.to_string());
            batch.push('\n');
        }
    }
    Ok(batch)
}

fn insert_request(
    client: &reqwest::Client,
    config: &ClickHouseConfig,
    batch: String,
) -> reqwest::RequestBuilder {
    client
        .post(&config.url)
        .basic_auth(&config.user, Some(&config.password))
        .query(&[
            (
                "query",
                "INSERT INTO briareus_history.mcp_call_events FORMAT JSONEachRow",
            ),
            ("date_time_input_format", "best_effort"),
        ])
        .body(batch)
}

async fn insert(
    client: &reqwest::Client,
    config: &ClickHouseConfig,
    batch: String,
) -> Result<(), ()> {
    let response = insert_request(client, config, batch)
        .send()
        .await
        .map_err(|_| ())?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_keeps_only_bounded_metadata() {
        let source = json!({"id":42,"occurred_at_ms":1798156800000_u64,
            "service":"analysis-g","tool":"project_read","phase":"finished",
            "mcp_outcome":"succeeded","http_status":200,"duration_ms":31.5,
            "arguments":{"token":"do-not-store"},"response":"secret"});
        let row = project_call("koba", &source).unwrap();
        assert_eq!(row["hand"], "analysis-g");
        assert_eq!(row["tool"], "project_read");
        assert_eq!(row["duration_ms"], 31.5);
        assert!(row.get("arguments").is_none());
        assert!(row.get("response").is_none());
        assert!(project_call("koba", &json!({"id":1,"tool":"invalid / name"})).is_none());
    }

    #[test]
    fn cursor_is_replayable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clickhouse.cursor");
        assert_eq!(read_cursor(&path).unwrap(), 0);
        persist_cursor(&path, 8192).unwrap();
        assert_eq!(read_cursor(&path).unwrap(), 8192);
    }
}
