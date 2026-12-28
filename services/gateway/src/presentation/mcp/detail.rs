//! Bounded hot window for in-flight calls and the asynchronous ClickHouse writer.
//! No records are appended to the audit journal; its metadata-only contract is unchanged.
use super::{audit::valid_name, detail_projection, result_stream::WireMode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const TTL: Duration = Duration::from_secs(300);
const MAX_ENTRIES: usize = 128;
const MAX_RESPONSE: usize = 16 * 1024;
const MAX_HISTORY: usize = 4 * 1024 * 1024;
const CACHE_BYTES: usize = 48 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum CaptureScope {
    Node,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    node: String,
    scope: Option<CaptureScope>,
    service: Option<String>,
    tools: Option<Vec<String>>,
}

impl Selection {
    fn valid_for(&self, node: &str) -> bool {
        !node.is_empty() && self.node == node && self.valid_scope()
    }

    fn valid_scope(&self) -> bool {
        match (&self.scope, &self.service, &self.tools) {
            (Some(CaptureScope::Node), None, None) => true,
            (None, Some(service), Some(tools)) => valid_name(service) && valid_tools(tools),
            _ => false,
        }
    }

    fn includes_service(&self, service: &str) -> bool {
        self.service
            .as_deref()
            .is_none_or(|selected| selected == service)
    }

    fn includes_tool(&self, tool: &str) -> bool {
        self.tools
            .as_ref()
            .is_none_or(|selected| selected.iter().any(|name| name == tool))
    }
}

fn valid_tools(tools: &[String]) -> bool {
    !tools.is_empty() && tools.len() <= 32 && tools.iter().all(|tool| valid_name(tool))
}

pub(super) struct CapturedParts {
    pub(super) request: Arc<str>,
    pub(super) response: Option<Arc<str>>,
}

struct Entry {
    id: u64,
    until: Instant,
    request: Arc<str>,
    response: Option<Arc<str>>,
}

struct Cache {
    history: bool,
    selection: Selection,
    entries: Mutex<VecDeque<Entry>>,
}

#[derive(Clone, Default)]
pub(super) struct DetailStore(Option<Arc<Cache>>);

impl DetailStore {
    pub(super) fn configure(node: &str, raw: Option<&str>) -> anyhow::Result<Self> {
        let Some(raw) = raw else {
            return Ok(Self::default());
        };
        if raw == "off" {
            return Ok(Self::default());
        }
        let history = raw == "history";
        let selection = capture_selection(node, raw)?;
        let cache = Arc::new(Cache {
            history,
            selection,
            entries: Default::default(),
        });
        start_sweeper(&cache);
        Ok(Self(Some(cache)))
    }

    pub(super) fn history(&self) -> bool {
        self.0.as_ref().is_some_and(|c| c.history)
    }

    pub(super) fn bind(&self, service: &str, id: u64) -> Option<Binding> {
        let cache = self.0.as_ref()?;
        cache.selection.includes_service(service).then(|| Binding {
            cache: cache.clone(),
            request: Default::default(),
            id,
        })
    }

    pub(super) fn lookup(&self, id: u64) -> Value {
        let Some(CapturedParts { request, response }) = self.parts(id) else {
            return absent(id);
        };
        view(id, &request, response.as_deref())
    }

    pub(super) fn parts(&self, id: u64) -> Option<CapturedParts> {
        let mut entries = self.0.as_ref()?.entries.lock().ok()?;
        purge(&mut entries, Instant::now());
        entries.iter().find(|e| e.id == id).map(|e| CapturedParts {
            request: e.request.clone(),
            response: e.response.clone(),
        })
    }
}

fn start_sweeper(cache: &Arc<Cache>) {
    let weak = Arc::downgrade(cache);
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            let Some(cache) = weak.upgrade() else { break };
            if let Ok(mut entries) = cache.entries.lock() {
                purge(&mut entries, Instant::now());
            }
        }
    });
}

fn parse_selection(node: &str, raw: &str) -> Option<Selection> {
    if raw.len() > 8192 {
        return None;
    }
    let selection: Selection = serde_json::from_str(raw).ok()?;
    selection.valid_for(node).then_some(selection)
}

fn purge(entries: &mut VecDeque<Entry>, now: Instant) {
    entries.retain(|entry| entry.until > now);
}

fn absent(id: u64) -> Value {
    json!({"version":1,"id":id,"signature":null,"request":{"state":"not_recorded"},
           "response":{"state":"not_recorded"}})
}

fn recorded(value: &Value) -> Value {
    json!({"state":"recorded","filtered":true,"value":value})
}

pub(super) fn view(id: u64, request: &str, response: Option<&str>) -> Value {
    let Ok(req) = serde_json::from_str::<Value>(request) else {
        return absent(id);
    };
    let resp = response
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .as_ref()
        .map_or_else(|| json!({"state":"omitted"}), recorded);
    json!({"version":1,"id":id,"signature":null,"request":recorded(&req),"response":resp})
}

#[derive(Clone)]
pub(super) struct Binding {
    cache: Arc<Cache>,
    request: Arc<std::sync::OnceLock<Arc<str>>>,
    id: u64,
}

impl Binding {
    pub(super) fn request(&self, tool: &str, value: &Value) -> bool {
        if !self.cache.selection.includes_tool(tool) {
            return false;
        }
        let body = if self.cache.history {
            super::history_json::clean(value.clone())
        } else {
            detail_projection::request(value, tool)
        };
        let body = body.to_string();
        if body.len() > 2 * 1024 * 1024 {
            return false;
        }
        if self.request.set(body.into()).is_err() {
            return false;
        }
        self.store(None);
        true
    }

    fn result(&self, projection: Value) {
        let text = projection.to_string();
        if text.len() <= MAX_HISTORY {
            self.store(Some(text.into()));
        }
    }

    fn store(&self, response: Option<Arc<str>>) {
        let Some(request) = self.request.get() else {
            return;
        };
        let Ok(mut entries) = self.cache.entries.lock() else {
            return;
        };
        let now = Instant::now();
        entries.retain(|e| e.id != self.id && e.until > now);
        entries.push_back(Entry {
            id: self.id,
            request: request.clone(),
            response,
            until: now + TTL,
        });
        trim_entries(&mut entries);
    }
}
fn capture_selection(node: &str, raw: &str) -> anyhow::Result<Selection> {
    let selection = if raw == "history" {
        Selection {
            node: node.into(),
            scope: Some(CaptureScope::Node),
            service: None,
            tools: None,
        }
    } else {
        parse_selection(node, raw)
            .ok_or_else(|| anyhow::anyhow!("Invalid MCP detail capture selection"))?
    };
    Ok(selection)
}
fn trim_entries(entries: &mut VecDeque<Entry>) {
    let size = |e: &Entry| e.request.len() + e.response.as_ref().map_or(0, |s| s.len());
    let mut bytes: usize = entries.iter().map(size).sum();
    while entries.len() > MAX_ENTRIES || bytes > CACHE_BYTES {
        let Some(first) = entries.pop_front() else {
            break;
        };
        bytes -= size(&first);
    }
}

pub(super) struct ResponseCapture {
    bytes: Option<Vec<u8>>,
    mode: WireMode,
    id: Value,
    binding: Binding,
}

impl ResponseCapture {
    pub(super) fn new(mode: WireMode, id: Value, binding: Binding) -> Self {
        Self {
            bytes: Some(Vec::new()),
            mode,
            id,
            binding,
        }
    }

    pub(super) fn history(&self) -> bool {
        self.binding.cache.history
    }
    pub(super) fn chunk(&mut self, chunk: &[u8]) {
        let max = if self.history() {
            MAX_HISTORY
        } else {
            MAX_RESPONSE
        };
        let Some(bytes) = self.bytes.as_mut() else {
            return;
        };
        if bytes.len().saturating_add(chunk.len()) > max {
            self.bytes = None;
        } else {
            bytes.extend_from_slice(chunk);
        }
    }

    pub(super) fn finish(self) {
        let Some(bytes) = self.bytes else { return };
        let value = if self.binding.cache.history {
            super::history_json::response(&bytes, &self.id, matches!(self.mode, WireMode::Sse))
        } else {
            match self.mode {
                WireMode::Json => detail_projection::from_json(&bytes, &self.id),
                WireMode::Sse => detail_projection::from_sse(&bytes, &self.id),
            }
        };
        if let Some(value) = value {
            self.binding.result(value);
        }
    }
}

#[cfg(test)]
mod retention {
    use super::*;
    #[tokio::test]
    async fn detail_expired_and_displaced_entries_are_not_readable() {
        let config = r#"{"node":"fixture-node","service":"fixture","tools":["list_fixture"]}"#;
        let store = DetailStore::configure("fixture-node", Some(config)).unwrap();
        for id in 0..=MAX_ENTRIES as u64 {
            store
                .bind("fixture", id)
                .unwrap()
                .request("list_fixture", &json!({}));
        }
        assert_eq!(store.lookup(0)["request"]["state"], "not_recorded");
        assert_eq!(store.lookup(1)["request"]["state"], "recorded");
        let cache = store.0.as_ref().unwrap();
        cache.entries.lock().unwrap()[0].until = Instant::now();
        assert_eq!(store.lookup(1)["request"]["state"], "not_recorded");
    }
}
