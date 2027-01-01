//! Authenticated editor queries. The Hand is the only owner of the cache and
//! all misses use the same guarded native descriptors as the MCP interface.
mod cache;
mod functions;
mod request;
#[cfg(test)]
mod tests;

use crate::view_cache::{Scope, ViewCache};
use crate::{
    catalog::{Catalog, Target},
    engine::{Arguments, EngineError},
    mcp::Ghidra,
};
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use cache::{Cache, Key, Lookup, Payload};
use request::Read;
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

type Reply<T> = Result<T, StatusCode>;
const BAD_DATA: StatusCode = StatusCode::BAD_GATEWAY;
const STALE: StatusCode = StatusCode::CONFLICT;
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;

struct Fetch {
    key: Key,
    query: Arc<Read>,
    scope: Scope,
    indexed: bool,
}

pub(crate) struct EditorReads {
    hand: Ghidra,
    views: ViewCache,
    cache: Mutex<Cache>,
}

impl Ghidra {
    pub(crate) fn editor_reads_router(&self, cache: ViewCache) -> Router {
        let state = Arc::new(EditorReads {
            hand: self.clone(),
            views: cache,
            cache: Mutex::default(),
        });
        self.projects.attach_editor_reads(&state);
        Router::new()
            .route("/internal/ghidra/v1/editor/read", post(read))
            .with_state(state)
    }
}

fn error(e: EngineError) -> StatusCode {
    match e {
        EngineError::Invalid(_) => StatusCode::BAD_REQUEST,
        EngineError::CallerRejected(_) => STALE,
        EngineError::Queue(_) => UNAVAILABLE,
        _ => BAD_DATA,
    }
}

impl EditorReads {
    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn invalidate(&self, id: &str, path: Option<&str>) {
        self.lock().invalidate(id, path);
    }

    // At most one timer for all local indices. A weak owner lets the Hand stop
    // without waiting for expiry, and an empty cache needs no background work.
    fn arm_expiry(self: &Arc<Self>) {
        let Some(mut delay) = self.lock().arm() else {
            return;
        };
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(delay).await;
                let Some(owner) = weak.upgrade() else {
                    break;
                };
                let mut cache = owner.lock();
                cache.expire(std::time::Instant::now());
                let Some(next) = cache.arm() else {
                    break;
                };
                delay = next;
            }
        });
    }

    fn generation(&self, id: &str) -> Option<String> {
        self.hand.projects.activity.generation(id)
    }

    fn current(&self, key: &Key) -> bool {
        self.generation(&key.project).as_deref() == Some(key.generation.as_str())
    }

    fn authorize(&self, target: &Target, args: &Arguments) -> Reply<()> {
        self.hand
            .require_project_available(target, args)
            .map_err(error)
    }

    async fn dispatch(
        &self,
        key: &Key,
        catalog: &Catalog,
        operation: &str,
        args: Arguments,
    ) -> Reply<Value> {
        let entry = catalog.get(operation).ok_or(UNAVAILABLE)?;
        self.authorize(&entry.target, &args)?;
        match &entry.target {
            Target::Native(native)
                if native.path.strip_prefix('/') == Some(operation)
                    && matches!(native.method.as_str(), "GET" | "POST") =>
            {
                self.hand
                    .native_call(native, args, Some(&key.generation), true)
                    .await
                    .map_err(error)
            }
            Target::Evidence if operation == crate::confidence::READ_ROUTE => {
                self.evidence(key, catalog, args).await
            }
            _ => Err(UNAVAILABLE),
        }
    }

    async fn evidence(&self, key: &Key, catalog: &Catalog, args: Arguments) -> Reply<Value> {
        crate::bulk::editor_evidence(
            &self.hand,
            catalog,
            key.project.clone(),
            key.generation.clone(),
            args,
        )
        .await
        .map_err(error)
    }

    fn verify_flight(&self, request: &Fetch, flight: &cache::Sender) -> Reply<()> {
        if !request.scope.current() || !self.lock().current_flight(&request.key, flight) {
            return Err(STALE);
        }
        if flight.is_closed() {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }

    async fn fetch(&self, request: &Fetch, flight: &cache::Sender) -> Reply<Payload> {
        let key = &request.key;
        if flight.is_closed() {
            return Err(UNAVAILABLE);
        }
        if let Some(data) = request.cached().await {
            return Payload::encode(data);
        }
        let catalog = self.hand.catalog.snapshot().await;
        self.verify_flight(request, flight)?;
        if request.indexed {
            return self.functions(key, &catalog, flight).await;
        }
        self.fetch_value(request, flight, &catalog).await
    }

    async fn fetch_value(
        &self,
        request: &Fetch,
        flight: &cache::Sender,
        catalog: &Catalog,
    ) -> Reply<Payload> {
        let key = &request.key;
        let query = &request.query;
        let value = self
            .dispatch(key, catalog, &query.operation, query.arguments.clone())
            .await?;
        query.check_source(&value, key)?;
        if !self.lock().current_flight(key, flight) || !request.scope.current() {
            return Err(STALE);
        }
        request.scope.put(&key.slot(), &value).await;
        Payload::encode(value)
    }

    // One leader per cache key. Disconnecting a tab does not cancel a
    // dispatched Java operation or strand other subscribers.
    async fn get(
        self: &Arc<Self>,
        key: Key,
        query: Arc<Read>,
        indexed: bool,
        scope: Scope,
    ) -> Reply<Arc<Payload>> {
        let request = Fetch {
            key,
            query,
            indexed,
            scope,
        };
        self.resolve(request).await
    }

    async fn resolve(self: &Arc<Self>, request: Fetch) -> Reply<Arc<Payload>> {
        let lookup = self.lock().lookup(&request.key)?;
        let mut rx = match lookup {
            Lookup::Hit(data) => return Ok(data),
            Lookup::Wait(rx) => rx,
            Lookup::Start { tx, rx } => {
                self.start(request, tx);
                rx
            }
        };
        rx.changed().await.map_err(|_| UNAVAILABLE)?;
        rx.borrow().clone().ok_or(UNAVAILABLE)?
    }

    fn start(self: &Arc<Self>, request: Fetch, tx: cache::Sender) {
        let owner = Arc::clone(self);
        tokio::spawn(async move {
            let result = owner.fetch(&request, &tx).await.map(Arc::new);
            let current = owner.current(&request.key) && request.scope.current();
            owner.lock().finish(&request.key, tx, result, current);
            if request.indexed {
                owner.arm_expiry();
            }
        });
    }

    fn select_key(&self, query: &Read, selector: &request::Selector) -> Reply<Key> {
        let generation = self.generation(&selector.project).ok_or(STALE)?;
        if query
            .session_generation
            .as_ref()
            .is_some_and(|s| *s != generation)
        {
            return Err(STALE);
        }
        Ok(Key::new(
            selector,
            generation,
            query,
            selector.page.is_some(),
        ))
    }

    async fn serve(self: &Arc<Self>, query: Read) -> Reply<Value> {
        let selector = query.validate()?;
        let mut key = self.select_key(&query, &selector)?;
        let query = Arc::new(query);
        let scope = self
            .views
            .scope(&key.project, &key.generation, &key.group())
            .ok_or(STALE)?;
        let view = self
            .read_page(&mut key, &selector, query.clone(), &scope)
            .await?;
        query.check_identity(&view, &key)?;
        if !self.current(&key) || !scope.current() {
            return Err(STALE);
        }
        Ok(view)
    }

    async fn read_page(
        self: &Arc<Self>,
        key: &mut Key,
        selector: &request::Selector,
        query: Arc<Read>,
        scope: &Scope,
    ) -> Reply<Value> {
        let indexed = selector.page.is_some();
        let mut data = self
            .get(key.clone(), query.clone(), indexed, scope.clone())
            .await?;
        if matches!(&*data, Payload::Oversize) {
            // Very large programs remain accessible via bounded native pages.
            *key = Key::new(selector, key.generation.clone(), &query, false);
            data = self.get(key.clone(), query, false, scope.clone()).await?;
        }
        data.view(key, selector.page.as_ref())
    }
}

impl Fetch {
    async fn cached(&self) -> Option<Value> {
        if self.indexed {
            return None;
        }
        let data = self.scope.get(&self.key.slot()).await?;
        self.query.check_source(&data, &self.key).ok()?;
        Some(data)
    }
}

async fn read(
    State(owner): State<Arc<EditorReads>>,
    Json(input): Json<Read>,
) -> Reply<Json<Value>> {
    tokio::time::timeout(Duration::from_secs(180), owner.serve(input))
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map(Json)
}
