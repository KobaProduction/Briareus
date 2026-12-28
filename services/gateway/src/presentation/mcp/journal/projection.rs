use super::storage::read_record;
use super::*;

fn seek_page_cursor(file: &mut File, cursor: u64) -> Result<(), JournalError> {
    if cursor > 0 {
        file.seek(SeekFrom::Start(cursor - 1))
            .map_err(|_| JournalError)?;
        let mut last = [0u8];
        std::io::Read::read_exact(file, &mut last).map_err(|_| JournalError)?;
        if last[0] != b'\n' {
            return Err(JournalError);
        }
    }
    file.seek(SeekFrom::Start(cursor))
        .map_err(|_| JournalError)?;
    Ok(())
}

fn read_page_record(reader: &mut BufReader<File>) -> Result<(Value, u64), JournalError> {
    let mut bytes = Vec::new();
    let length = std::io::Read::take(reader, (MAX_RECORD_BYTES + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| JournalError)?;
    if length == 0 || length > MAX_RECORD_BYTES || bytes.last() != Some(&b'\n') {
        return Err(JournalError);
    }
    Ok((
        serde_json::from_slice(&bytes).map_err(|_| JournalError)?,
        length as u64,
    ))
}

fn read_page_records(
    reader: &mut BufReader<File>,
    cursor: u64,
    total: u64,
    max_bytes: usize,
) -> Result<(Vec<Value>, u64), JournalError> {
    let mut next = cursor;
    let mut records = Vec::new();
    while next < total && records.len() < 128 {
        let (record, length) = read_page_record(&mut *reader)?;
        if next.saturating_sub(cursor).saturating_add(length) > max_bytes as u64 {
            if next == cursor {
                return Err(JournalError);
            }
            break;
        }
        records.push(record);
        next += length;
    }
    Ok((records, next))
}

fn page_value(cursor: u64, next: u64, total: u64, cap: u64, records: Vec<Value>) -> Value {
    json!({"cursor":cursor,"next_cursor":next,"eof":next == total,
        "records":records,"total_bytes":total,"limit_bytes":cap,"version":1})
}

pub(super) fn read_page(
    inner: &JournalFile,
    cursor: u64,
    max_bytes: usize,
) -> Result<Value, JournalError> {
    if inner.poisoned || cursor > inner.bytes {
        return Err(JournalError);
    }
    let mut file = inner.file.try_clone().map_err(|_| JournalError)?;
    seek_page_cursor(&mut file, cursor)?;
    let mut reader = BufReader::new(file);
    let (records, next) = read_page_records(&mut reader, cursor, inner.bytes, max_bytes)?;
    Ok(page_value(cursor, next, inner.bytes, inner.cap, records))
}

fn recent_selection(
    calls: &[IndexedCall],
    before: Option<u64>,
    limit: usize,
) -> (Vec<IndexedCall>, bool) {
    let end = before.map_or(calls.len(), |cursor| {
        calls.partition_point(|entry| entry.started_at < cursor)
    });
    let selected: Vec<_> = calls[..end]
        .iter()
        .rev()
        .filter(|call| call.tool.is_some())
        .take(limit + 1)
        .cloned()
        .collect();
    let has_more = selected.len() > limit;
    (selected.into_iter().take(limit).collect(), has_more)
}

pub(super) fn recent_call(file: &mut File, call: &IndexedCall) -> Result<Value, JournalError> {
    project_call(file, call, false)
}

fn public_fields(started: &Value, completed: Option<&Value>, call: &IndexedCall) -> Value {
    let phase = recent_phase(completed, call.active);
    json!({
        "phase":phase, "id":call.started_at,
        "service":started.get("service").and_then(Value::as_str).unwrap_or(""),
        "occurred_at_ms":started.get("at_ms").and_then(Value::as_u64).unwrap_or(0),
        "tool":call.tool,
        "http_status":completed.and_then(|v|v.get("http_status")).cloned().unwrap_or(Value::Null),
        "mcp_outcome":completed.and_then(|v|v.get("mcp_outcome")).cloned().unwrap_or(Value::Null),
        "duration_ms":completed.and_then(|v|v.get("duration_ms")).cloned().unwrap_or(Value::Null),
    })
}
fn project_call(file: &mut File, call: &IndexedCall, private: bool) -> Result<Value, JournalError> {
    let started = read_record(file, call.started_at)?;
    let completed = call
        .completed_at
        .map(|offset| read_record(file, offset))
        .transpose()?;
    let mut row = public_fields(&started, completed.as_ref(), call);
    if private {
        add_context(&mut row, &started, completed.as_ref());
    }
    Ok(row)
}

fn add_context(row: &mut Value, started: &Value, completed: Option<&Value>) {
    for key in ["session_label", "actor_label"] {
        if let Some(label) = started.get(key) {
            row[key] = label.clone();
        }
    }
    if let Some(result) = completed
        && let (Some(trace), Some(span)) = (result.get("trace_id"), result.get("span_id"))
    {
        row["trace_id"] = trace.clone();
        row["span_id"] = span.clone();
    }
}

pub(super) fn contains_tool(inner: &JournalFile, id: u64) -> Result<bool, JournalError> {
    if inner.poisoned {
        return Err(JournalError);
    }
    let Ok(index) = inner.calls.binary_search_by_key(&id, |c| c.started_at) else {
        return Ok(false);
    };
    Ok(inner.calls[index].tool.is_some())
}

pub(super) fn tool_summary(inner: &JournalFile, id: u64) -> Result<Option<Value>, JournalError> {
    if inner.poisoned {
        return Err(JournalError);
    }
    let Ok(index) = inner.calls.binary_search_by_key(&id, |c| c.started_at) else {
        return Ok(None);
    };
    let call = &inner.calls[index];
    if call.tool.is_none() {
        return Ok(None);
    }
    let mut file = inner.file.try_clone().map_err(|_| JournalError)?;
    project_call(&mut file, call, true).map(Some)
}

pub(super) fn tool_actor(inner: &JournalFile, id: u64) -> Result<Option<Value>, JournalError> {
    if !contains_tool(inner, id)? {
        return Ok(None);
    }
    let mut reader = inner.file.try_clone().map_err(|_| JournalError)?;
    Ok(Some(journal_actor::actor(&read_record(&mut reader, id)?)))
}

fn recent_phase(completed: Option<&Value>, active: bool) -> &'static str {
    match completed {
        Some(record)
            if record.get("mcp_outcome").and_then(Value::as_str) == Some("interrupted") =>
        {
            "interrupted"
        }
        Some(_) => "finished",
        None if active => "processing",
        None => "interrupted",
    }
}

pub(super) fn recent_value(
    inner: &JournalFile,
    records: Vec<Value>,
    limit: usize,
    has_more: bool,
) -> Value {
    json!({
        "version":1,"records":records,"limit":limit,"total_calls":inner.tool_count,
        "has_more":has_more,
        "next_before":records.last().and_then(|value|value.get("id")).cloned().unwrap_or(Value::Null),
        "journal_bytes":inner.bytes,"journal_limit_bytes":inner.cap,"scan_limited":false
    })
}

pub(super) fn read_recent(
    inner: &JournalFile,
    before: Option<u64>,
    limit: usize,
) -> Result<Value, JournalError> {
    if inner.poisoned {
        return Err(JournalError);
    }
    let (selected, has_more) = recent_selection(&inner.calls, before, limit);
    let mut reader = inner.file.try_clone().map_err(|_| JournalError)?;
    let records = selected
        .iter()
        .map(|call| recent_call(&mut reader, call))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(recent_value(inner, records, limit, has_more))
}
