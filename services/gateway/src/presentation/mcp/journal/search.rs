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
    actor: Option<u128>,
    duration: Option<f64>,
    status: &'static str,
}

impl Fields {
    pub(super) fn started(record: &Value, active: bool) -> Self {
        Self {
            service: record["service"].as_str().unwrap_or_default().into(),
            time: record["at_ms"].as_u64().unwrap_or_default(),
            actor: record["actor_label"].as_str().and_then(actor_key),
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
    page: Option<usize>,
    size: Option<usize>,
    sort: Option<String>,
    actor: Option<u128>,
    before: Option<u64>,
    service: Option<String>,
    tool: Option<String>,
    status: Option<String>,
    from: Option<u64>,
    to: Option<u64>,
    min: Option<f64>,
    max: Option<f64>,
}

fn actor_key(value: &str) -> Option<u128> {
    let hex = value.strip_prefix("account-")?;
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u128::from_str_radix(hex, 16).ok()
}

fn number<T: std::str::FromStr>(v: Option<&String>) -> Result<Option<T>, ()> {
    v.map(|s| s.parse().map_err(|_| ())).transpose()
}

struct SortKey {
    index: usize,
    time: u64,
    duration: Option<f64>,
}
impl SortKey {
    fn compare(&self, other: &Self, sort: Option<&str>) -> std::cmp::Ordering {
        match sort {
            Some("oldest") => self
                .time
                .cmp(&other.time)
                .then(self.index.cmp(&other.index)),
            Some("fastest") => self
                .duration
                .unwrap_or(f64::INFINITY)
                .total_cmp(&other.duration.unwrap_or(f64::INFINITY))
                .then(other.index.cmp(&self.index)),
            Some("slowest") => other
                .duration
                .unwrap_or(-1.)
                .total_cmp(&self.duration.unwrap_or(-1.))
                .then(other.index.cmp(&self.index)),
            // The live first page uses the journal's admission order too.
            _ => other.index.cmp(&self.index),
        }
    }
}
impl Search {
    pub(crate) const KEYS: &'static [&'static str] = &[
        "page", "size", "sort", "actor", "before", "service", "tool", "status", "from", "to",
        "min", "max",
    ];

    pub(crate) fn parse(mut v: BTreeMap<String, String>) -> Result<Self, ()> {
        let q = Self {
            page: number(v.get("page"))?,
            size: number(v.get("size"))?,
            sort: v.remove("sort"),
            actor: v.get("actor").map(|v| actor_key(v).ok_or(())).transpose()?,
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
        self.validate_page()?;
        if invalid
            || !self.durations_valid()
            || bad_status
            || self.from.zip(self.to).is_some_and(|(a, b)| a > b)
        {
            return Err(());
        }
        Ok(())
    }

    fn validate_page(&self) -> Result<(), ()> {
        if self.page == Some(0)
            || self.size.is_some_and(|s| !(1..=PAGE).contains(&s))
            || (self.page.is_none()
                && (self.sort.is_some() || self.size.is_some() || self.actor.is_some()))
            || !matches!(
                self.sort.as_deref(),
                None | Some("none" | "newest" | "oldest" | "fastest" | "slowest")
            )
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
        self.actor.is_none_or(|actor| f.actor == Some(actor))
            && self.tool.as_deref().is_none_or(|s| s == tool)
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
        if let Some(page) = q.page {
            return self.numbered_page(&q, page);
        }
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

    fn page_anchor(&self, q: &Search) -> Result<(usize, u64), JournalError> {
        let inner = self.0.lock().map_err(|_| JournalError)?;
        let anchor = q.before.unwrap_or(inner.bytes);
        Ok((
            inner.calls.partition_point(|c| c.started_at < anchor),
            anchor,
        ))
    }

    fn sort_keys(&self, q: &Search, end: usize) -> Result<Vec<SortKey>, JournalError> {
        let mut keys = Vec::new();
        for start in (0..end).step_by(CHUNK) {
            let inner = self.0.lock().map_err(|_| JournalError)?;
            if inner.poisoned {
                return Err(JournalError);
            }
            for i in start..end.min(start + CHUNK) {
                let call = &inner.calls[i];
                if q.matches(call) {
                    keys.push(SortKey {
                        index: i,
                        time: call.fields.time,
                        duration: call.fields.duration,
                    });
                }
            }
        }
        Ok(keys)
    }

    fn page_rows(
        &self,
        keys: &mut [SortKey],
        offset: usize,
        size: usize,
        sort: Option<&str>,
    ) -> Result<Vec<IndexedCall>, JournalError> {
        let order = |a: &SortKey, b: &SortKey| a.compare(b, sort);
        let total = keys.len();
        if offset > 0 && offset < total {
            keys.select_nth_unstable_by(offset, order);
        }
        let slice = &mut keys[offset..];
        if slice.len() > size {
            slice.select_nth_unstable_by(size, order);
        }
        let rows = &mut slice[..size.min(total - offset)];
        rows.sort_unstable_by(order);
        let inner = self.0.lock().map_err(|_| JournalError)?;
        Ok(rows
            .iter()
            .map(|key| inner.calls[key.index].clone())
            .collect())
    }
    // Admission indices never move. Collect only sort keys in short lock
    // windows and read at most one page of bodies from the local journal.
    fn numbered_page(&self, q: &Search, page: usize) -> Result<Value, JournalError> {
        let size = q.size.unwrap_or(25);

        let (end, anchor) = self.page_anchor(q)?;
        let mut keys = self.sort_keys(q, end)?;
        let total = keys.len();
        let offset = (page - 1).saturating_mul(size).min(total);

        let selected = self.page_rows(&mut keys, offset, size, q.sort.as_deref())?;
        let mut result = self.search_page(&selected, None, offset + selected.len() < total)?;
        result["limit"] = json!(size);
        result["total_calls"] = json!(total);
        result["anchor"] = json!(anchor);
        result["scan_limited"] = json!(false);
        Ok(result)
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
