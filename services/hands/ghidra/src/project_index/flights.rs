//! Coalesce concurrent misses for one projection. Tickets never retain data
//! beyond the lifetime of the callers waiting on that read.
use super::*;
use tokio::sync::watch;

const MAX_PENDING: usize = 64;
const MAX_PER_PROJECT: usize = 8;
const FIRST_REPLY: Duration = Duration::from_millis(250);
type Key = (String, String, Selection);

#[derive(Clone)]
pub(super) enum Read {
    Ready(Value, bool),
    Pending,
    Unavailable,
}

impl Read {
    pub fn cached(&self) -> bool {
        matches!(self, Self::Ready(_, true))
    }
    pub fn observed(&self) -> Option<i64> {
        match self {
            Self::Ready(page, _) => page["at"].as_i64(),
            _ => None,
        }
    }
    pub fn value(self) -> Option<Value> {
        match self {
            Self::Ready(mut page, _) => page.get_mut("data").map(Value::take),
            _ => None,
        }
    }
}

struct Ticket {
    scope: Scope,
    tx: watch::Sender<Option<Read>>,
    pending_sent: bool,
    failed_at: Option<std::time::Instant>,
}

#[derive(Default)]
pub(super) struct Flights(Mutex<BTreeMap<Key, Ticket>>);

impl Ticket {
    fn reusable(&self) -> bool {
        self.failed_at
            .is_none_or(|at| at.elapsed() < Duration::from_secs(3))
            && self.scope.current()
    }
    fn channel(scope: Scope) -> (Self, watch::Receiver<Option<Read>>) {
        let (tx, rx) = watch::channel(None);
        (
            Self {
                scope,
                tx,
                pending_sent: false,
                failed_at: None,
            },
            rx,
        )
    }
}
impl Flights {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<Key, Ticket>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn finish(&self, key: &Key, scope: &Scope, result: Read) -> bool {
        let mut tickets = self.lock();
        if !scope.current() {
            Self::remove_expired(&mut tickets, key);
            return false;
        }
        let Some(ticket) = tickets.get_mut(key) else {
            return false;
        };
        let notify = ticket.pending_sent;
        let unavailable = matches!(result, Read::Unavailable);
        ticket.tx.send_replace(Some(result));
        if unavailable {
            // Avoid an immediate event -> failed read -> event cycle.
            ticket.failed_at = Some(std::time::Instant::now());
        } else {
            tickets.remove(key);
        }
        notify
    }
    fn remove_expired(tickets: &mut BTreeMap<Key, Ticket>, key: &Key) {
        if tickets
            .get(key)
            .is_some_and(|ticket| !ticket.scope.current())
        {
            tickets.remove(key);
        }
    }
}

impl Index {
    fn subscribe(
        self: &Arc<Self>,
        key: Key,
        scope: Scope,
    ) -> Option<watch::Receiver<Option<Read>>> {
        let mut tickets = self.flights.lock();
        if !scope.current() {
            return None;
        }
        tickets.retain(|_, ticket| ticket.reusable());
        if let Some(ticket) = tickets.get(&key) {
            return ticket.failed_at.is_none().then(|| ticket.tx.subscribe());
        }
        if tickets.len() >= MAX_PENDING
            || tickets.keys().filter(|k| k.0 == key.0).count() >= MAX_PER_PROJECT
        {
            return None;
        }
        let (ticket, rx) = Ticket::channel(scope.clone());
        tickets.insert(key.clone(), ticket);
        self.start_lookup(key, scope);
        Some(rx)
    }
    fn start_lookup(self: &Arc<Self>, key: Key, scope: Scope) {
        let index = self.clone();
        tokio::spawn(async move {
            let result = index.lookup(&key.0, &scope, &key.2).await;
            if index.flights.finish(&key, &scope, result) {
                index.projects.project_index_ready(&key.0);
            }
        });
    }

    pub(super) async fn read(
        self: &Arc<Self>,
        id: &str,
        generation: &str,
        scope: &Scope,
        selection: Selection,
    ) -> Read {
        // A slow cache response is still a hit. It must not emit a wake-up
        // that would repeatedly reload the same folder.
        if let Some(page) = scope.get(&selection.key()).await {
            return Read::Ready(page, true);
        }
        let key = (id.to_owned(), generation.to_owned(), selection);
        let Some(mut rx) = self.subscribe(key.clone(), scope.clone()) else {
            return Read::Unavailable;
        };
        let _ = tokio::time::timeout(FIRST_REPLY, rx.changed()).await;
        self.first_reply(&key, scope, &rx)
    }
    fn first_reply(&self, key: &Key, scope: &Scope, rx: &watch::Receiver<Option<Read>>) -> Read {
        // A completion racing the 250ms deadline either returns its result
        // synchronously or publishes a single wake-up for all subscribers.
        let mut tickets = self.flights.lock();
        if let Some(result) = rx.borrow().as_ref() {
            return result.clone();
        }
        if let Some(ticket) = tickets.get_mut(key).filter(|_| scope.current()) {
            ticket.pending_sent = true;
            return Read::Pending;
        }
        Read::Unavailable
    }
}

type CatalogSnapshot = (std::time::Instant, u64, Value);

// A short-lived read-through projection, not a second project database.
// Revision invalidation is synchronous and prevents a stale scan from being
// reinserted after a project lifecycle event.
#[derive(Default)]
pub(crate) struct Catalog {
    cached: tokio::sync::Mutex<Option<CatalogSnapshot>>,
    revision: std::sync::atomic::AtomicU64,
}

impl Catalog {
    pub(crate) fn invalidate(&self) {
        self.revision
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }

    pub(crate) fn current(&self, revision: u64) -> bool {
        self.revision.load(std::sync::atomic::Ordering::Acquire) == revision
    }

    async fn reload(&self, pool: &ProjectPool, revision: u64) -> Result<Value, StatusCode> {
        pool.panel_catalog_at(|| self.current(revision))
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }
    pub async fn read(&self, pool: &ProjectPool, refresh: bool) -> Result<Value, StatusCode> {
        let mut cached = self.cached.lock().await;
        let revision = self.revision.load(std::sync::atomic::Ordering::Acquire);
        if !refresh
            && let Some((at, cached_revision, value)) = cached.as_ref()
            && *cached_revision == revision
            && at.elapsed() < Duration::from_secs(10)
        {
            return Ok(value.clone());
        }
        let value = self.reload(pool, revision).await?;
        if self.current(revision) {
            *cached = Some((std::time::Instant::now(), revision, value.clone()));
        } else {
            *cached = None;
            return Err(StatusCode::CONFLICT);
        }
        Ok(value)
    }
}
