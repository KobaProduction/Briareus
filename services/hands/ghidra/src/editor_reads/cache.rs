use super::*;
use super::{
    functions::Index,
    request::{Page, Selector},
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Instant};
use tokio::sync::watch;

const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 1024;
const MAX_FLIGHTS: usize = 16;
// All supported writes send invalidations. A bounded lifetime also repairs
// out-of-process edits for which no notification was available.
const MAX_AGE: Duration = Duration::from_secs(300);

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key {
    pub project: String,
    pub generation: String,
    pub program: String,
    operation: String,
    arguments: String,
}

impl Key {
    pub fn new(s: &Selector, generation: String, query: &Read, indexed: bool) -> Self {
        Self {
            project: s.project.clone(),
            generation,
            program: s.program.clone(),
            operation: query.operation.clone(),
            arguments: if indexed {
                String::new()
            } else {
                Value::Object(query.arguments.clone()).to_string()
            },
        }
    }

    pub fn slot(&self) -> String {
        let selector = serde_json::json!([self.program, self.operation, self.arguments]);
        format!(
            "editor:{:x}",
            Sha256::digest(selector.to_string().as_bytes())
        )
    }

    fn linked(&self) -> bool {
        matches!(
            self.operation.as_str(),
            "decompile_function" | crate::confidence::READ_ROUTE
        )
    }

    pub fn group(&self) -> String {
        if self.linked() {
            "editor:links".into()
        } else {
            format!("editor:{}", self.program)
        }
    }

    fn affected(&self, id: &str, path: Option<&str>) -> bool {
        self.project == id && (path.is_none_or(|p| p == self.program) || self.linked())
    }

    fn bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.project.capacity()
            + self.program.capacity()
            + self.operation.capacity()
            + self.generation.capacity()
            + self.arguments.capacity()
    }
}

pub(super) enum Payload {
    Json(Box<[u8]>),
    Functions(Index),
    Oversize,
}
impl Payload {
    pub fn encode(value: Value) -> Reply<Self> {
        let bytes = serde_json::to_vec(&value).map_err(|_| BAD_DATA)?;
        Ok(Self::Json(bytes.into_boxed_slice()))
    }
    fn bytes(&self) -> usize {
        match self {
            Self::Json(bytes) => bytes.len(),
            Self::Functions(idx) => idx.bytes(),
            Self::Oversize => 0,
        }
    }
    pub fn view(&self, key: &Key, page: Option<&Page>) -> Reply<Value> {
        match self {
            Self::Json(bytes) => serde_json::from_slice(bytes).map_err(|_| BAD_DATA),
            Self::Functions(idx) => idx.page(key, page.ok_or(BAD_DATA)?),
            Self::Oversize => Err(BAD_DATA),
        }
    }
}

type Report = Option<Reply<Arc<Payload>>>;
type Receiver = watch::Receiver<Report>;
pub(super) type Sender = watch::Sender<Report>;

struct Cached {
    last_used: Instant,
    bytes: usize,
    data: Arc<Payload>,
}

pub(super) enum Lookup {
    Hit(Arc<Payload>),
    Wait(Receiver),
    Start { tx: Sender, rx: Receiver },
}

#[derive(Default)]
pub(super) struct Cache {
    data: BTreeMap<Key, Cached>,
    bytes: usize,
    pending: BTreeMap<Key, Sender>,
    timer_armed: bool,
}

impl Cache {
    pub fn arm(&mut self) -> Option<Duration> {
        if self.timer_armed {
            return None;
        }
        let oldest = self.data.values().map(|record| record.last_used).min()?;
        self.timer_armed = true;
        Some(MAX_AGE.saturating_sub(oldest.elapsed()))
    }

    pub fn expire(&mut self, now: Instant) {
        self.timer_armed = false;
        self.data.retain(|_, value| {
            if now.saturating_duration_since(value.last_used) >= MAX_AGE {
                self.bytes -= value.bytes;
                false
            } else {
                true
            }
        });
    }

    pub fn current_flight(&self, key: &Key, tx: &Sender) -> bool {
        self.pending
            .get(key)
            .is_some_and(|active| tx.same_channel(active))
    }
    pub fn invalidate(&mut self, project: &str, path: Option<&str>) {
        self.data.retain(|key, value| {
            if key.affected(project, path) {
                self.bytes -= value.bytes;
                false
            } else {
                true
            }
        });
        self.pending.retain(|key, sender| {
            if key.affected(project, path) {
                sender.send_replace(Some(Err(STALE)));
                false
            } else {
                true
            }
        });
    }

    pub fn lookup(&mut self, key: &Key) -> Reply<Lookup> {
        if let Some(record) = self.data.get_mut(key) {
            if record.last_used.elapsed() < MAX_AGE {
                record.last_used = Instant::now();
                return Ok(Lookup::Hit(record.data.clone()));
            }
            self.bytes -= record.bytes;
            self.data.remove(key);
        }
        if let Some(tx) = self.pending.get(key) {
            return Ok(Lookup::Wait(tx.subscribe()));
        }
        if self.pending.len() >= MAX_FLIGHTS {
            return Err(UNAVAILABLE);
        }
        let (tx, rx) = watch::channel(None);
        self.pending.insert(key.clone(), tx.clone());
        Ok(Lookup::Start { tx, rx })
    }

    fn reserve(&mut self, bytes: usize) -> bool {
        if bytes > MAX_BYTES {
            return false;
        }
        while self.bytes + bytes > MAX_BYTES || self.data.len() >= MAX_ENTRIES {
            let victim = self
                .data
                .iter()
                .min_by_key(|(_, record)| record.last_used)
                .map(|(key, _)| key.clone());
            let Some(evicted) = victim.and_then(|key| self.data.remove(&key)) else {
                return false;
            };
            self.bytes -= evicted.bytes;
        }
        true
    }

    fn insert(&mut self, key: &Key, data: Arc<Payload>) {
        let bytes = key.bytes() + data.bytes() + std::mem::size_of::<Cached>();
        if !self.reserve(bytes) {
            return;
        }
        self.bytes += bytes;
        let now = Instant::now();
        self.data.insert(
            key.clone(),
            Cached {
                last_used: now,
                bytes,
                data,
            },
        );
    }

    pub fn finish(&mut self, key: &Key, tx: Sender, result: Reply<Arc<Payload>>, current: bool) {
        if !self.current_flight(key, &tx) {
            return;
        }
        self.pending.remove(key);
        let result = if current { result } else { Err(STALE) };
        // Only the formatted search index belongs in local RAM. Other
        // responses use the shared, generation-scoped temporary cache.
        if let Ok(data) = &result
            && !matches!(&**data, Payload::Json(_))
        {
            self.insert(key, data.clone());
        }
        tx.send_replace(Some(result));
    }
}
