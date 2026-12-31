//! Asynchronous, replayable projection of Gateway's durable MCP audit into ClickHouse.
//! No MCP execution or admission waits for this analytical sink.
use super::{
    detail::{CapturedParts, DetailStore},
    journal::AuditJournal,
};
use crate::config::ClickHouseConfig;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::Notify;

struct Source {
    journal: AuditJournal,
    details: DetailStore,
    pending: std::collections::HashSet<u64>,
    recovery_cursor: u64,
}

pub(super) fn start(
    journal: AuditJournal,
    details: DetailStore,
    notify: Arc<Notify>,
    config: Arc<ClickHouseConfig>,
    root: PathBuf,
) {
    tokio::spawn(deliver(
        Source {
            journal,
            details,
            pending: Default::default(),
            recovery_cursor: 0,
        },
        notify,
        config,
        root,
    ));
}

async fn deliver(
    mut source: Source,
    notify: Arc<Notify>,
    config: Arc<ClickHouseConfig>,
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
    let mut cursor = source.resume(&cursor_file);
    let mut unavailable = false;
    loop {
        let result = drain(&client, &mut source, &config, &cursor_file, &mut cursor).await;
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

// Stable across retries and independent of journal byte-offset reuse.
fn projected_call_id(offset: u64, timestamp_ms: u64) -> u64 {
    let mut x = timestamp_ms ^ offset.wrapping_mul(0x9e3779b97f4a7c15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58476d1ce4e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d049bb133111eb);
    (x ^ (x >> 31)) | (1 << 63)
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
        "node_id":node,"call_id":projected_call_id(id, timestamp),"event_time":event_time,
        "trace_id":value.get("trace_id").and_then(Value::as_str).unwrap_or_default(),
        "span_id":value.get("span_id").and_then(Value::as_str).unwrap_or_default(),
        "hand":value.get("service").and_then(Value::as_str).unwrap_or(""),
        "tool":tool,"phase":value.get("phase").and_then(Value::as_str).unwrap_or("unknown"),
        "version":if value["phase"] == "processing" { 1 } else { 2 },
        "outcome":value.get("mcp_outcome").and_then(Value::as_str).unwrap_or(""),
        "http_status":value.get("http_status").and_then(Value::as_u64).unwrap_or(0),
        "duration_ms":value.get("duration_ms").and_then(Value::as_f64).unwrap_or(0.0)
    }))
}

async fn next_page(source: &mut Source, cursor: &mut u64) -> Result<Value, ()> {
    match source.journal.page(*cursor, 65536).await {
        Ok(page) => Ok(page),
        Err(_) => {
            let first = source.journal.page(0, 65536).await.map_err(|_| ())?;
            let total = first["total_bytes"].as_u64().ok_or(())?;
            if *cursor <= total {
                return Err(());
            }
            *cursor = 0;
            source.recovery_cursor = 0;
            Ok(first)
        }
    }
}

async fn drain(
    client: &reqwest::Client,
    source: &mut Source,
    config: &ClickHouseConfig,
    cursor_file: &std::path::Path,
    cursor: &mut u64,
) -> Result<(), ()> {
    loop {
        let page = next_page(source, cursor).await?;
        let next = page["next_cursor"].as_u64().ok_or(())?;
        project_page(client, config, source, &page).await?;
        persist_cursor(cursor_file, next)?;
        *cursor = next;
        if page["eof"] == true {
            return Ok(());
        }
    }
}

impl Source {
    fn resume(&mut self, path: &std::path::Path) -> u64 {
        self.recovery_cursor = read_cursor(path).unwrap_or(0);
        self.recovery_cursor
    }

    fn may_have_request(&self, id: u64) -> bool {
        // IDs are byte offsets of admission records. A completion after restart
        // can refer to a request delivered before the last durable checkpoint.
        // On a fresh backfill the boundary is zero, avoiding a lookup per row.
        id < self.recovery_cursor || self.pending.contains(&id)
    }

    fn attach_capture(&mut self, id: u64, row: &mut Value) -> bool {
        if !self.details.history() {
            return false;
        }
        let Some(CapturedParts { request, response }) = self.details.parts(id) else {
            return false;
        };
        row["request_json"] = Value::from(request.as_ref());
        if let Some(response) = response {
            row["response_json"] = Value::from(response.as_ref());
        }
        self.version_capture(id, row);
        true
    }

    fn version_capture(&mut self, id: u64, row: &mut Value) {
        // A later metadata-only replay must not replace a captured completion.
        if row["version"] == 2 {
            row["version"] = if row.get("response_json").is_some() {
                json!(4)
            } else {
                json!(3)
            };
        } else {
            self.pending.insert(id);
        }
    }
    async fn project_row(
        &mut self,
        client: &reqwest::Client,
        config: &ClickHouseConfig,
        id: u64,
    ) -> Result<Option<Value>, ()> {
        let Some(summary) = self.journal.tool_summary(id).await.map_err(|_| ())? else {
            return Ok(None);
        };
        let Some(mut row) = project_call(&config.node, &summary) else {
            return Ok(None);
        };
        row["metadata_json"] = Value::String(summary.to_string());
        // Restore a previously saved request if a long-running call outlives the cache.
        if !self.attach_capture(id, &mut row)
            && row["version"] == 2
            && self.may_have_request(id)
            && let Some(view) = lookup(client, config, id, &summary).await?
        {
            row["request_json"] = Value::String(view["request"]["value"].to_string());
            row["version"] = json!(3);
        }
        Ok(Some(row))
    }
}

fn page_ids(page: &Value) -> Result<Vec<u64>, ()> {
    let mut seen = std::collections::HashSet::new();
    let mut ids = Vec::new();
    for record in page["records"].as_array().ok_or(())? {
        if !matches!(record["event"].as_str(), Some("identified" | "completed")) {
            continue;
        }
        let id = record["id"].as_u64().ok_or(())?;
        if seen.insert(id) {
            ids.push(id);
        }
    }
    Ok(ids)
}

async fn project_page(
    client: &reqwest::Client,
    config: &ClickHouseConfig,
    source: &mut Source,
    page: &Value,
) -> Result<(), ()> {
    let mut batch = String::new();
    let mut completed = Vec::new();
    for id in page_ids(page)? {
        let Some(row) = source.project_row(client, config, id).await? else {
            continue;
        };
        if row["version"] != 1 {
            completed.push(id);
        }
        append_row(client, config, &mut batch, row).await?;
    }
    if !batch.is_empty() {
        insert(client, config, batch).await?;
    }
    for id in completed {
        source.pending.remove(&id);
    }
    Ok(())
}

async fn append_row(
    client: &reqwest::Client,
    config: &ClickHouseConfig,
    batch: &mut String,
    row: Value,
) -> Result<(), ()> {
    batch.push_str(&row.to_string());
    batch.push('\n');
    if batch.len() >= 4 * 1024 * 1024 {
        insert(client, config, std::mem::take(batch)).await?;
    }
    Ok(())
}
const READ_CALL: &str = r"SELECT request_json, response_json, metadata_json
FROM briareus_history.mcp_call_events FINAL
WHERE node_id = {node:String} AND call_id = {id:UInt64}
  AND event_time = fromUnixTimestamp64Milli({ms:Int64}) AND event_time >= now() - INTERVAL 30 DAY
LIMIT 1 SETTINGS max_threads=1,max_execution_time=4 FORMAT JSONEachRow";

pub(super) async fn lookup(
    client: &reqwest::Client,
    config: &ClickHouseConfig,
    id: u64,
    summary: &Value,
) -> Result<Option<Value>, ()> {
    let at = summary["occurred_at_ms"].as_u64().ok_or(())?;
    let res = lookup_request(client, config, projected_call_id(id, at), at)
        .send()
        .await
        .map_err(|_| ())?
        .error_for_status()
        .map_err(|_| ())?;
    let data = read_response(res).await?;
    if data.is_empty() {
        return Ok(None);
    }
    let row: Value = serde_json::from_slice(&data).map_err(|_| ())?;
    captured_view(id, summary, &row)
}

fn lookup_request(
    client: &reqwest::Client,
    config: &ClickHouseConfig,
    id: u64,
    at: u64,
) -> reqwest::RequestBuilder {
    client
        .post(&config.url)
        .basic_auth(&config.user, Some(&config.password))
        .query(&[
            ("param_node", config.node.as_str()),
            ("param_id", &id.to_string()),
            ("param_ms", &at.to_string()),
        ])
        .timeout(Duration::from_secs(5))
        .body(READ_CALL)
}
async fn read_response(mut res: reqwest::Response) -> Result<Vec<u8>, ()> {
    let mut data = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|_| ())? {
        if data.len() + chunk.len() > 14 * 1024 * 1024 {
            return Err(());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
fn captured_view(id: u64, summary: &Value, row: &Value) -> Result<Option<Value>, ()> {
    let Some(request) = row["request_json"].as_str().filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let meta: Value =
        serde_json::from_str(row["metadata_json"].as_str().ok_or(())?).map_err(|_| ())?;
    if ["id", "occurred_at_ms", "tool", "service"]
        .iter()
        .any(|&k| meta[k] != summary[k])
    {
        return Err(());
    }
    Ok(Some(super::detail::view(
        id,
        request,
        row["response_json"].as_str(),
    )))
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
mod tests;
