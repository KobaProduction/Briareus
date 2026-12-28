use super::*;

fn completion_event(
    id: u64,
    elapsed: std::time::Duration,
    http_status: u16,
    tool: Option<ToolObservation>,
) -> (Value, Option<String>) {
    let status = tool.as_ref().map_or("unknown", |tool| tool.outcome.name());
    let (tool_name, trace) = tool
        .map(|observation| (Some(observation.tool), observation.trace))
        .unwrap_or_default();
    let mut value = json!({
        "event":"completed", "id":id, "at_ms":now_ms(),
        "duration_ms":elapsed.as_secs_f64()*1000.0,
        "http_status":http_status, "mcp_outcome":status, "tool":tool_name.clone(),
    });
    if let Some((trace, span)) = trace {
        value["trace_id"] = json!(trace);
        value["span_id"] = json!(span);
    }
    (value, tool_name)
}

#[derive(Clone, Copy)]
enum TerminalRecordKind {
    Completion,
    Interruption,
}

fn terminal_index(inner: &JournalFile, id: u64) -> Result<Option<usize>, JournalError> {
    let index = inner
        .calls
        .binary_search_by_key(&id, |call| call.started_at)
        .map_err(|_| JournalError)?;
    Ok(inner.calls[index].completed_at.is_none().then_some(index))
}

fn append_terminal_bytes(
    inner: &mut JournalFile,
    value: Value,
    kind: TerminalRecordKind,
) -> Result<u64, JournalError> {
    let data = match serialize(value) {
        Ok(data) => data,
        Err(error) => {
            if matches!(kind, TerminalRecordKind::Interruption) {
                inner.poisoned = true;
            }
            return Err(error);
        }
    };
    if data.len() as u64 > COMPLETION_RESERVE {
        if matches!(kind, TerminalRecordKind::Interruption) {
            inner.poisoned = true;
        }
        return Err(JournalError);
    }
    let offset = inner.bytes;
    inner.append(&data)?;
    Ok(offset)
}

fn finalize_terminal_index(
    inner: &mut JournalFile,
    index: usize,
    offset: u64,
    tool_name: Option<String>,
) {
    if inner.calls[index].tool.is_none()
        && let Some(tool) = tool_name
    {
        inner.calls[index].tool = Some(tool);
        inner.tool_count += 1;
    }
    inner.calls[index].completed_at = Some(offset);
    inner.calls[index].active = false;
    inner.pending = inner.pending.saturating_sub(1);
}

fn append_terminal_record(
    inner: &mut JournalFile,
    id: u64,
    value: Value,
    tool_name: Option<String>,
    kind: TerminalRecordKind,
) -> Result<(), JournalError> {
    let Some(index) = terminal_index(inner, id)? else {
        return Ok(());
    };
    let mut fields = inner.calls[index].fields.clone();
    fields.finish(&value);
    let offset = append_terminal_bytes(inner, value, kind)?;
    inner.calls[index].fields = fields;
    finalize_terminal_index(inner, index, offset, tool_name);
    publish_change(inner);
    Ok(())
}

fn append_completion(
    inner: &mut JournalFile,
    id: u64,
    value: Value,
    tool_name: Option<String>,
) -> Result<(), JournalError> {
    append_terminal_record(inner, id, value, tool_name, TerminalRecordKind::Completion)
}

impl AuditTicket {
    pub(in super::super) fn id(&self) -> u64 {
        self.id
    }

    pub(in super::super) async fn complete(
        mut self,
        http_status: u16,
        tool: Option<ToolObservation>,
    ) -> Result<(), JournalError> {
        let (value, tool_name) =
            completion_event(self.id, self.started.elapsed(), http_status, tool);
        let id = self.id;
        let journal = self.journal.clone();
        tokio::task::spawn_blocking(move || {
            let mut inner = journal.0.lock().map_err(|_| JournalError)?;
            append_completion(&mut inner, id, value, tool_name)
        })
        .await
        .map_err(|_| JournalError)??;
        self.finalized = true;
        Ok(())
    }
}

fn interruption_event(id: u64, elapsed: std::time::Duration) -> Value {
    json!({
        "event":"completed", "id":id, "at_ms":now_ms(),
        "duration_ms":elapsed.as_secs_f64()*1000.0,
        "http_status":Value::Null, "mcp_outcome":"interrupted", "tool":Value::Null,
    })
}

fn append_interruption(
    inner: &mut JournalFile,
    id: u64,
    elapsed: std::time::Duration,
) -> Result<(), JournalError> {
    append_terminal_record(
        inner,
        id,
        interruption_event(id, elapsed),
        None,
        TerminalRecordKind::Interruption,
    )
}

impl Drop for AuditTicket {
    fn drop(&mut self) {
        if self.finalized {
            return;
        }
        let Ok(mut inner) = self.journal.0.lock() else {
            return;
        };
        let _ = append_interruption(&mut inner, self.id, self.started.elapsed());
    }
}
