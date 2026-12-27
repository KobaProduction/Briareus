//! Search the replayable admission index. No identity, payload or SQL in this contract.
use super::{AuditJournal, IndexedCall, JournalError, recent_call, recent_value};
use crate::presentation::mcp::McpGateway;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const CHUNK: usize = 2048;
const PAGE: usize = 100;
const MAX_CHUNKS: usize = 32;

#[derive(Clone)]
pub(super) struct Fields {
    service: Box<str>,
    time: u64,
    duration: Option<f64>,
    status: &'static str,
}

impl Fields {
    pub(super) fn started(record: &Value, active: bool) -> Self {
        Self {
            service: record["service"].as_str().unwrap_or_default().into(),
            time: record["at_ms"].as_u64().unwrap_or_default(),
            duration: None,
            status: if active { "processing" } else { "interrupted" },
        }
    }

    pub(super) fn finish(&mut self, record: &Value) {
        self.duration = record["duration_ms"].as_f64();
        self.status = match record["mcp_outcome"].as_str() {
            Some("interrupted") => "interrupted",
            Some("tool_error" | "rpc_error") => "failed",
            _ if record["http_status"].as_u64().is_some_and(|s| s >= 400) => "failed",
            Some("succeeded") => "succeeded",
            _ => "audit_failure",
        };
    }
}

#[derive(Default)]
pub(crate) struct Search {
    before: Option<u64>,
    service: Option<String>,
    tool: Option<String>,
    status: Option<String>,
    from: Option<u64>,
    to: Option<u64>,
    min: Option<f64>,
    max: Option<f64>,
}

fn number<T: std::str::FromStr>(v: Option<&String>) -> Result<Option<T>, ()> {
    v.map(|s| s.parse().map_err(|_| ())).transpose()
}

impl Search {
    pub(crate) const KEYS: &'static [&'static str] = &[
        "before", "service", "tool", "status", "from", "to", "min", "max",
    ];

    pub(crate) fn parse(mut v: BTreeMap<String, String>) -> Result<Self, ()> {
        let q = Self {
            before: number(v.get("before"))?,
            service: v.remove("service"),
            tool: v.remove("tool"),
            status: v.remove("status"),
            from: number(v.get("from"))?,
            to: number(v.get("to"))?,
            min: number(v.get("min"))?,
            max: number(v.get("max"))?,
        };
        q.validate()?;
        Ok(q)
    }

    fn validate(&self) -> Result<(), ()> {
        let mut names = self.service.iter().chain(self.tool.iter());
        let invalid = names.any(|s| !super::super::audit::valid_name(s));
        let bad_status = !matches!(
            self.status.as_deref(),
            None | Some("processing" | "interrupted" | "failed" | "succeeded" | "audit_failure")
        );
        if invalid
            || !self.durations_valid()
            || bad_status
            || self.from.zip(self.to).is_some_and(|(a, b)| a > b)
        {
            return Err(());
        }
        Ok(())
    }

    fn durations_valid(&self) -> bool {
        self.min
            .iter()
            .chain(self.max.iter())
            .all(|n| n.is_finite() && *n >= 0.)
            && self.min.zip(self.max).is_none_or(|(a, b)| a <= b)
    }

    fn select(
        &self,
        calls: &[IndexedCall],
        mut cursor: Option<u64>,
        selected: &mut Vec<IndexedCall>,
    ) -> (Option<u64>, bool) {
        let end = cursor.map_or(calls.len(), |id| {
            calls.partition_point(|c| c.started_at < id)
        });
        let mut more = false;
        for i in (end.saturating_sub(CHUNK)..end).rev() {
            let call = &calls[i];
            cursor = Some(call.started_at);
            more = i > 0;
            if self.matches(call) {
                selected.push(call.clone());
                if selected.len() == PAGE {
                    break;
                }
            }
        }
        (cursor, more)
    }

    fn matches(&self, call: &IndexedCall) -> bool {
        let Some(tool) = call.tool.as_deref() else {
            return false;
        };
        let f = &call.fields;
        self.tool.as_deref().is_none_or(|s| s == tool)
            && self.service.as_deref().is_none_or(|s| s == &*f.service)
            && self.status.as_deref().is_none_or(|s| s == f.status)
            && self.from.is_none_or(|n| f.time >= n)
            && self.to.is_none_or(|n| f.time <= n)
            && self.min.is_none_or(|n| f.duration.is_some_and(|d| d >= n))
            && self.max.is_none_or(|n| f.duration.is_some_and(|d| d <= n))
    }
}

impl AuditJournal {
    pub(super) fn search_index(&self, q: Search) -> Result<Value, JournalError> {
        let mut cursor = q.before;
        let mut selected = Vec::new();
        let mut more = false;
        // Release the writer mutex between slices. Read disk only for matching calls.
        for _ in 0..MAX_CHUNKS {
            let inner = self.0.lock().map_err(|_| JournalError)?;
            if inner.poisoned {
                return Err(JournalError);
            }
            (cursor, more) = q.select(&inner.calls, cursor, &mut selected);
            if !more || selected.len() == PAGE {
                break;
            }
        }
        self.search_page(&selected, cursor, more)
    }

    fn search_page(
        &self,
        selected: &[IndexedCall],
        cursor: Option<u64>,
        more: bool,
    ) -> Result<Value, JournalError> {
        let inner = self.0.lock().map_err(|_| JournalError)?;
        if inner.poisoned {
            return Err(JournalError);
        }
        let mut reader = inner.file.try_clone().map_err(|_| JournalError)?;
        let records = selected
            .iter()
            .map(|call| recent_call(&mut reader, call))
            .collect::<Result<Vec<_>, _>>()?;
        let mut page = recent_value(&inner, records, PAGE, more);
        page["next_before"] = json!(cursor);
        page["scan_limited"] = json!(more && selected.len() < PAGE);
        Ok(page)
    }
}

impl McpGateway {
    pub(crate) async fn search_calls(&self, query: Search) -> Result<Value, ()> {
        let journal = self.audit_journal.clone();
        let permit = self
            .history_reads
            .clone()
            .try_acquire_owned()
            .map_err(|_| ())?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            journal.search_index(query)
        })
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
    }
}
