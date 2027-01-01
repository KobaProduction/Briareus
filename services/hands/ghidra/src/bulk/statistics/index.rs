//! The panel only reads immutable, generation-scoped projections. A single
//! background reader per project shares the native session's safety checks.
mod parallel;
mod refresh;
mod task;
use super::{projection::Projection, *};
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
pub(super) use task::Scan;
use task::Task;
use tokio::sync::watch;

const MAX_PROJECTS: usize = 32;
const ACTIVE: Duration = Duration::from_secs(90);
const RECHECK: Duration = Duration::from_secs(300);
use crate::projects::CoveragePaths as Dirty;

struct Entry {
    generation: String,
    last_read: Instant,
    last_full: Instant,
    snapshot: Option<Arc<Projection>>,
    dirty: Dirty,
    edits: Dirty,
    task: Task,
    running: bool,
    pending_sent: bool,
    retry_after: Option<Instant>,
    failed: Option<Instant>,
    ready: watch::Sender<()>,
}

impl Entry {
    fn new(generation: String) -> Self {
        Self {
            generation,
            last_read: Instant::now(),
            last_full: Instant::now(),
            snapshot: None,
            dirty: Dirty {
                full: true,
                ..Default::default()
            },
            edits: Dirty::default(),
            task: Task::queued(),
            running: false,
            pending_sent: false,
            retry_after: None,
            failed: None,
            ready: watch::channel(()).0,
        }
    }

    fn revisit_busy(&mut self) {
        if self.running || self.retry_after.is_some_and(|at| Instant::now() < at) {
            return;
        }
        if let Some(view) = &self.snapshot {
            for path in &view.busy {
                self.dirty.mark(Some(path));
            }
        }
    }

    fn start(&mut self) -> bool {
        if self.running
            || !self.dirty.pending()
            || self.last_read.elapsed() > ACTIVE
            || self
                .failed
                .is_some_and(|at| at.elapsed() < Duration::from_secs(3))
        {
            return false;
        }
        self.task = Task::queued();
        self.running = true;
        self.failed = None;
        true
    }

    /// Keep retries for open modules separate from new edits that arrived
    /// during the closed-file scan. Only retries require the live session.
    fn next(&mut self) -> BTreeSet<String> {
        if let Some(view) = &self.snapshot
            && !self.dirty.full
            && !view.busy.is_empty()
            && view.busy.is_subset(&self.dirty.paths)
        {
            for path in &view.busy {
                self.dirty.paths.remove(path);
            }
            return view.busy.clone();
        }
        let dirty = std::mem::take(&mut self.dirty);
        if let Some(view) = &self.snapshot
            && !dirty.full
            && dirty.paths.iter().all(|p| view.contains(p))
        {
            return dirty.paths;
        }
        BTreeSet::new()
    }
}

type Entries = BTreeMap<String, Entry>;
pub(crate) struct Index {
    hand: Ghidra,
    entries: Mutex<Entries>,
    jobs: watch::Sender<()>,
    cache: crate::view_cache::ViewCache,
}

impl Ghidra {
    #[cfg(test)]
    pub(crate) fn statistics_router(&self) -> Router {
        self.project_statistics_router(crate::view_cache::ViewCache::memory(
            self.projects.activity.clone(),
        ))
    }
    pub(crate) fn project_statistics_router(&self, cache: crate::view_cache::ViewCache) -> Router {
        let index = Arc::new(Index {
            hand: self.clone(),
            cache,
            entries: Mutex::default(),
            jobs: watch::channel(()).0,
        });
        self.projects.attach_index(&index);
        let weak = Arc::downgrade(&index);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(30)).await;
                let Some(index) = weak.upgrade() else { break };
                index.expire_idle();
            }
        });
        Router::new()
            .route("/internal/ghidra/v1/project-statistics", post(read))
            .with_state(index)
    }
}

impl Index {
    fn expire_idle(&self) {
        let mut entries = self.lock();
        entries.retain(|id, e| {
            if e.last_read.elapsed() >= RECHECK && (!e.running || e.task.stalled()) {
                if e.running {
                    e.progress(self, id, "cancelled", None);
                    self.job_finished();
                }
                self.cache.invalidate(id, Some("statistics"));
                false
            } else {
                true
            }
        });
    }

    fn make_room(&self, entries: &mut Entries, id: &str) -> Result<(), StatusCode> {
        if !entries.contains_key(id) && entries.len() >= MAX_PROJECTS {
            let victim = entries
                .iter()
                .filter(|(_, e)| !e.running)
                .min_by_key(|(_, e)| e.last_read)
                .map(|(key, _)| key.clone())
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            entries.remove(&victim);
            self.cache.invalidate(&victim, Some("statistics"));
        }
        Ok(())
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Entries> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn invalidate(self: &Arc<Self>, id: &str, path: Option<&str>, edited: bool) -> bool {
        self.change(id, |entry| {
            entry.dirty.mark(path);
            if edited {
                entry.edits.mark(path);
            }
        })
    }

    pub(crate) fn saved(self: &Arc<Self>, id: &str) -> bool {
        self.change(id, |entry| {
            entry.dirty.merge(std::mem::take(&mut entry.edits))
        })
    }

    fn change(self: &Arc<Self>, id: &str, update: impl FnOnce(&mut Entry)) -> bool {
        let mut entries = self.lock();
        if let Some(entry) = entries.get_mut(id) {
            update(entry);
            if entry.start() {
                self.spawn(id, entry, true);
            }
            // commit() will notify subscribers once the refreshed result is usable.
            return entry.running && entry.snapshot.is_some();
        }
        false
    }

    fn spawn(self: &Arc<Self>, id: &str, entry: &Entry, debounce: bool) {
        let task_id = entry.task.id;
        let generation = &entry.generation;
        self.hand
            .projects
            .statistics_task(id, entry.task.value(generation));
        let index = Arc::clone(self);
        let id = id.to_owned();
        let generation = generation.to_owned();
        tokio::spawn(async move {
            if debounce {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            index.refresh(&id, &generation, task_id).await;
        });
    }

    fn request(
        self: &Arc<Self>,
        id: &str,
        generation: &str,
    ) -> Result<Option<watch::Receiver<()>>, StatusCode> {
        let mut entries = self.lock();
        if self.generation(id).as_deref() != Some(generation) {
            return Err(StatusCode::CONFLICT);
        }
        self.make_room(&mut entries, id)?;
        let entry = entries
            .entry(id.into())
            .or_insert_with(|| Entry::new(generation.into()));
        if entry.generation != generation {
            *entry = Entry::new(generation.into());
        }
        entry.touch();
        if entry.start() {
            self.spawn(id, entry, false);
        }
        Ok((entry.snapshot.is_none() && entry.running).then(|| entry.ready.subscribe()))
    }

    fn generation(&self, id: &str) -> Option<String> {
        self.hand.projects.activity.generation(id)
    }

    fn response_state(&self, id: &str, generation: &str) -> Result<ResponseState, StatusCode> {
        let mut entries = self.lock();
        let entry = entries
            .get_mut(id)
            .filter(|e| e.generation == generation)
            .ok_or(StatusCode::CONFLICT)?;
        if entry.snapshot.is_none() && entry.running {
            entry.pending_sent = true;
        }
        Ok(ResponseState {
            snapshot: entry.snapshot.clone(),
            refreshing: entry.running,
            failed: entry.failed.is_some(),
            task: entry.task.value(generation),
        })
    }

    async fn respond(
        &self,
        id: &str,
        generation: &str,
        scope: &Scope,
    ) -> Result<Value, StatusCode> {
        let state = self.response_state(id, generation)?;
        let mut view = match state.snapshot {
            Some(data) => data
                .cached(id, scope)
                .await
                .map_err(|_| StatusCode::BAD_GATEWAY)?,
            None if state.refreshing => json!({"project_id":id,"pending":true}),
            None => return Err(StatusCode::SERVICE_UNAVAILABLE),
        };
        if self.generation(id).as_deref() != Some(generation) {
            return Err(StatusCode::CONFLICT);
        }
        view["task"] = state.task;
        view["refreshing"] = json!(state.refreshing);
        view["refresh_failed"] = json!(state.failed);
        Ok(view)
    }
}

struct ResponseState {
    snapshot: Option<Arc<Projection>>,
    refreshing: bool,
    failed: bool,
    task: Value,
}

async fn read(
    State(index): State<Arc<Index>>,
    Json(mut args): Json<Args>,
) -> Result<Json<Value>, StatusCode> {
    let id = args
        .remove("project_id")
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty() && s.len() <= 512)
        .ok_or(StatusCode::BAD_REQUEST)?;
    let scope = Scope::parse(args).map_err(|_| StatusCode::BAD_REQUEST)?;
    let generation = index.generation(&id).ok_or(StatusCode::CONFLICT)?;
    if let Some(mut ready) = index.request(&id, &generation)? {
        // A slow first scan continues independently of client disconnects.
        let _ = tokio::time::timeout(Duration::from_millis(350), ready.changed()).await;
    }
    index.respond(&id, &generation, &scope).await.map(Json)
}
impl Index {
    async fn copies(&self, id: &str) -> Option<Value> {
        let jobs = self.hand.jobs.as_ref()?;
        let repo = self.hand.projects.repository_identity(id).await?;
        jobs.copy_summary(&repo)
    }

    pub(crate) fn forget(&self, id: &str) {
        if let Some(mut entry) = self.lock().remove(id)
            && entry.running
        {
            entry.progress(self, id, "cancelled", None);
        }
        self.job_finished();
    }

    pub(crate) fn job_finished(&self) {
        self.jobs.send_replace(());
    }

    fn trim(&self, entries: &mut Entries, keep: &str) {
        let size = |entry: &Entry| entry.snapshot.as_ref().map_or(0, |s| s.bytes);
        let mut bytes = entries.values().map(size).sum::<usize>();
        while bytes > 48 * 1024 * 1024 {
            let Some(victim) = entries
                .iter()
                .filter(|(id, e)| id.as_str() != keep && !e.running)
                .min_by_key(|(_, e)| e.last_read)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            if let Some(e) = entries.remove(&victim) {
                bytes -= size(&e)
            }
            self.cache.invalidate(&victim, Some("statistics"));
        }
    }
}
impl Entry {
    fn touch(&mut self) {
        self.last_read = Instant::now();
        self.revisit_busy();
        // Reconcile edits outside this process on demand, without an idle timer.
        if !self.running && self.last_full.elapsed() >= RECHECK {
            self.dirty.mark(None);
        }
    }
}
