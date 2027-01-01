//! Only live generations own cache keys. Scope identity changes synchronously
//! before eviction, so an in-flight read cannot reintroduce a stale value.
use briareus_scheduler::Activity;
use redis::{Client, aio::MultiplexedConnection};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::time::timeout;
use uuid::Uuid;

const TTL: Duration = Duration::from_secs(300);
const LIMIT: Duration = Duration::from_millis(350);
const MAX_BYTES: usize = 96 * 1024 * 1024;
const MAX_ITEM: usize = 12 * 1024 * 1024;
const MAX_ENTRIES: usize = 2048;

#[derive(Clone)]
pub(crate) struct ViewCache(Arc<Inner>);
struct Inner {
    activity: Activity,
    remote: Option<Client>,
    prefix: String,
    connection: tokio::sync::Mutex<Option<MultiplexedConnection>>,
    state: Mutex<State>,
}

type Revision = (String, Uuid, Instant);

#[derive(Default)]
struct State {
    revisions: HashMap<(String, String), Revision>,
    entries: HashMap<(Uuid, [u8; 32]), Entry>,
    size: usize,
}

#[derive(Clone)]
struct Entry {
    inserted: Instant,
    size: usize,
    storage: Storage,
}
#[derive(Clone)]
enum Storage {
    Local(Arc<[u8]>),
    Remote(String),
}

#[derive(Clone)]
pub(crate) struct Scope {
    cache: ViewCache,
    group: (String, String),
    generation: String,
    revision: Uuid,
}

impl State {
    fn remove(&mut self, key: &(Uuid, [u8; 32]), expired: &mut Vec<String>) {
        if let Some(item) = self.entries.remove(key) {
            self.size -= item.size;
            if let Storage::Remote(key) = item.storage {
                expired.push(key)
            }
        }
    }

    fn expire(&mut self, retired: &[Uuid]) -> Vec<String> {
        let keys: Vec<_> = self
            .entries
            .iter()
            .filter(|(k, v)| retired.contains(&k.0) || v.inserted.elapsed() >= TTL)
            .map(|(k, _)| *k)
            .collect();
        let mut expired = Vec::new();
        for key in keys {
            self.remove(&key, &mut expired)
        }
        expired
    }

    fn store(&mut self, key: (Uuid, [u8; 32]), entry: Entry) -> Vec<String> {
        let mut expired = self.expire(&[]);
        self.remove(&key, &mut expired);
        while self.size + entry.size > MAX_BYTES || self.entries.len() >= MAX_ENTRIES {
            let Some(old) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.inserted)
                .map(|(k, _)| *k)
            else {
                break;
            };
            self.remove(&old, &mut expired);
        }
        self.size += entry.size;
        self.entries.insert(key, entry);
        expired
    }
}

impl ViewCache {
    pub(crate) fn new(activity: Activity, remote: Option<Client>, prefix: String) -> Self {
        Self(Arc::new(Inner {
            activity,
            remote,
            prefix,
            connection: Default::default(),
            state: Default::default(),
        }))
    }
    #[cfg(test)]
    pub(crate) fn memory(activity: Activity) -> Self {
        Self::new(activity, None, String::new())
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn renew(&self, state: &mut State, key: &(String, String), generation: &str) {
        let current = state
            .revisions
            .entry(key.clone())
            .or_insert_with(|| (generation.into(), Uuid::new_v4(), Instant::now()));
        current.2 = Instant::now();
        if current.0 != generation {
            let old = current.1;
            *current = (generation.to_owned(), Uuid::new_v4(), Instant::now());
            self.unlink(state.expire(&[old]));
        }
    }
    pub(crate) fn scope(&self, id: &str, generation: &str, group: &str) -> Option<Scope> {
        let mut state = self.state();
        if self.0.activity.generation(id).as_deref() != Some(generation) {
            return None;
        }
        let key = (id.to_owned(), group.to_owned());
        self.renew(&mut state, &key, generation);
        Some(Scope {
            cache: self.clone(),
            group: key.clone(),
            generation: generation.into(),
            revision: state.revisions[&key].1,
        })
    }

    fn matches_group(kind: &str, group: Option<&str>) -> bool {
        group.is_none_or(|g| {
            if g.ends_with(':') {
                kind.starts_with(g)
            } else {
                kind == g
            }
        })
    }

    pub(crate) fn invalidate(&self, id: &str, group: Option<&str>) {
        let mut state = self.state();
        let mut retired = Vec::new();
        state.revisions.retain(|(project, kind), (_, rev, _)| {
            let keep = project != id || !Self::matches_group(kind, group);
            if !keep {
                retired.push(*rev)
            }
            keep
        });
        let keys = state.expire(&retired);
        drop(state);
        self.unlink(keys);
    }

    async fn connect(&self) -> Option<MultiplexedConnection> {
        let client = self.0.remote.as_ref()?;
        let mut slot = self.0.connection.lock().await;
        if slot.is_none() {
            *slot = client.get_multiplexed_async_connection().await.ok()
        }
        slot.clone()
    }

    async fn command<T: redis::FromRedisValue>(&self, cmd: &redis::Cmd) -> Option<T> {
        timeout(LIMIT, async {
            let mut con = self.connect().await?;
            match cmd.query_async::<T>(&mut con).await {
                Ok(v) => Some(v),
                Err(_) => {
                    *self.0.connection.lock().await = None;
                    None
                }
            }
        })
        .await
        .ok()
        .flatten()
    }

    fn unlink(&self, keys: Vec<String>) {
        if keys.is_empty() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let cache = self.clone();
        runtime.spawn(async move {
            for group in keys.chunks(128) {
                let _ = cache.command::<i64>(redis::cmd("UNLINK").arg(group)).await;
            }
        });
    }

    pub(crate) fn sweep(&self) {
        let weak = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Some(inner) = weak.upgrade() else { break };
                let cache = Self(inner);
                let mut state = cache.state();
                let keys = state.expire(&[]);
                state
                    .revisions
                    .retain(|_, (_, _, used)| used.elapsed() < TTL);
                drop(state);
                cache.unlink(keys);
            }
        });
    }
}
impl Scope {
    fn valid(&self, state: &State) -> bool {
        state
            .revisions
            .get(&self.group)
            .is_some_and(|(_, id, _)| *id == self.revision)
            && self.cache.0.activity.generation(&self.group.0).as_deref() == Some(&self.generation)
    }
    pub(crate) fn current(&self) -> bool {
        self.valid(&self.cache.state())
    }

    pub(crate) async fn get(&self, key: &str) -> Option<Value> {
        let slot = (self.revision, Sha256::digest(key.as_bytes()).into());
        let item = self.cache.state().entries.get(&slot)?.clone();
        if item.inserted.elapsed() >= TTL || !self.current() {
            return None;
        }
        let parsed = self.decode(item).await?;
        self.current().then_some(parsed)
    }

    async fn decode(&self, item: Entry) -> Option<Value> {
        match item.storage {
            Storage::Local(raw) => serde_json::from_slice(&raw).ok(),
            Storage::Remote(name) => {
                let raw = self
                    .cache
                    .command::<Option<Vec<u8>>>(redis::cmd("GET").arg(name))
                    .await??;
                if raw.len() != item.size {
                    return None;
                }
                serde_json::from_slice(&raw).ok()
            }
        }
    }
    pub(crate) async fn put(&self, key: &str, value: &Value) {
        if !self.current() {
            return;
        }
        let Ok(raw) = serde_json::to_vec(value) else {
            return;
        };
        let size = raw.len();
        if size > MAX_ITEM {
            return;
        }
        let storage = self.store_data(raw).await;
        self.publish(key, size, storage)
    }

    async fn store_data(&self, raw: Vec<u8>) -> Storage {
        let name = format!("{}:{}", self.cache.0.prefix, Uuid::new_v4().simple());
        let stored = self
            .cache
            .command::<()>(
                redis::cmd("SET")
                    .arg(&name)
                    .arg(&raw)
                    .arg("EX")
                    .arg(TTL.as_secs()),
            )
            .await
            .is_some();
        if stored {
            Storage::Remote(name)
        } else {
            Storage::Local(raw.into())
        }
    }
    fn discard(&self, storage: Storage) {
        if let Storage::Remote(name) = storage {
            self.cache.unlink(vec![name]);
        }
    }

    fn publish(&self, key: &str, size: usize, storage: Storage) {
        let mut state = self.cache.state();
        if !self.valid(&state) {
            self.discard(storage);
            return;
        }
        let slot = (self.revision, Sha256::digest(key.as_bytes()).into());
        if let Some(revision) = state.revisions.get_mut(&self.group) {
            revision.2 = Instant::now();
        }
        let entry = Entry {
            inserted: Instant::now(),
            size,
            storage,
        };
        let expired = state.store(slot, entry);
        drop(state);
        self.cache.unlink(expired);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn expired_values_miss_before_sweep_and_close_is_scoped() {
        let activity = Activity::default();
        let cache = ViewCache::memory(activity.clone());
        let make = |id| {
            activity.opened(id);
            cache
                .scope(id, &activity.generation(id).unwrap(), "folders")
                .unwrap()
        };
        let a = make("a");
        a.put("root", &json!(1)).await;
        cache.state().entries.values_mut().next().unwrap().inserted = Instant::now() - TTL;
        assert!(a.get("root").await.is_none());
        let b = make("b");
        b.put("root", &json!(2)).await;
        cache.invalidate("a", None);
        assert!(!a.current());
        assert_eq!(b.get("root").await, Some(json!(2)));
    }

    fn test_client() -> Client {
        use redis::IntoConnectionInfo;
        let port = std::env::var("GHIDRA_STATS_TEST_PORT")
            .unwrap()
            .parse::<u16>()
            .unwrap();
        let mut info = format!("redis://127.0.0.1:{port}/0")
            .into_connection_info()
            .unwrap();
        info.redis.password = Some(std::env::var("GHIDRA_STATS_TEST_PASSWORD").unwrap());
        Client::open(info).unwrap()
    }

    fn test_scope() -> (ViewCache, Scope) {
        let activity = Activity::default();
        activity.opened("private-project");
        let cache = ViewCache::new(activity.clone(), Some(test_client()), "test-views".into());
        let scope = cache
            .scope(
                "private-project",
                &activity.generation("private-project").unwrap(),
                "folders",
            )
            .unwrap();
        (cache, scope)
    }
    async fn check_remote(cache: &ViewCache, scope: &Scope) -> String {
        scope
            .put("folder:/Boot", &json!({"folders":["example"]}))
            .await;
        let key = match &cache.state().entries.values().next().unwrap().storage {
            Storage::Remote(key) => key.clone(),
            Storage::Local(_) => panic!("missing Valkey write"),
        };
        assert!(!key.contains("private-project") && !key.contains("Boot"));
        let ttl = cache
            .command::<i64>(redis::cmd("TTL").arg(&key))
            .await
            .unwrap();
        assert!((1..=300).contains(&ttl));
        key
    }
    #[tokio::test]
    #[ignore = "requires an isolated authenticated loopback Valkey"]
    async fn valkey_views_have_ttl_and_unlink_on_close() {
        let (cache, scope) = test_scope();
        let key = check_remote(&cache, &scope).await;
        assert_eq!(
            scope.get("folder:/Boot").await.unwrap()["folders"][0],
            "example"
        );
        cache.invalidate("private-project", None);
        scope.put("folder:/Boot", &json!(1)).await;
        assert!(!scope.current());
        for _ in 0..50 {
            if cache.command::<i64>(redis::cmd("EXISTS").arg(&key)).await == Some(0) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("session's key remained after invalidation");
    }
}
