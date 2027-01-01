//! Background scan lifecycle. A task may commit only while its session owns the slot.
use super::*;

type ScanInput = (BTreeSet<String>, Option<Arc<Projection>>);

enum Outcome {
    Ready,
    Failed,
}

struct Retry {
    attempts: u32,
}

impl Retry {
    fn update(&mut self, result: &Result<Projection, EngineError>) -> bool {
        // A locked file must not hide every other module on a cold read.
        let busy = result.as_ref().is_ok_and(|view| !view.busy.is_empty());
        if result.is_ok() && !busy {
            self.attempts = 0;
        } else {
            self.attempts += 1;
        }
        busy && self.attempts < 6
    }

    fn delay(&self) -> Duration {
        Duration::from_millis(if self.attempts == 0 {
            150
        } else {
            250u64 << self.attempts.min(4)
        })
    }
}
impl Index {
    pub(super) async fn refresh(&self, id: &str, generation: &str, task_id: uuid::Uuid) {
        let scan = Scan {
            index: self,
            id,
            generation,
            task_id,
        };
        let mut retry = Retry { attempts: 0 };
        while let Some((paths, previous)) = self.work(id, generation, task_id) {
            let result = scan.run(&paths, previous.as_deref()).await;
            if self.generation(id).as_deref() != Some(generation) {
                return;
            }
            let busy_retry = retry.update(&result);
            if !scan.commit(result, &paths, busy_retry) {
                return;
            }
            tokio::time::sleep(retry.delay()).await;
        }
    }

    fn work(&self, id: &str, generation: &str, task_id: uuid::Uuid) -> Option<ScanInput> {
        if self.generation(id).as_deref() != Some(generation) {
            return None;
        }
        let mut entries = self.lock();
        let entry = entries.get_mut(id).filter(|e| e.task.id == task_id)?;
        Some((entry.next(), entry.snapshot.clone()))
    }
}

impl Scan<'_> {
    async fn run(
        &self,
        paths: &BTreeSet<String>,
        previous: Option<&Projection>,
    ) -> Result<Projection, EngineError> {
        let catalog = self.index.hand.catalog.snapshot().await;
        let session = Session {
            hand: &self.index.hand,
            catalog: &catalog,
            project: self.id.into(),
            generation: self.generation.into(),
            passive: true,
        };
        // Busy rows are retried through the ordinary lease, after publishing
        // all closed modules. Only that retry may inspect dirty open programs.
        let retry = !paths.is_empty() && previous.is_some_and(|view| paths.is_subset(&view.busy));
        let snapshot = if !retry && let Some(view) = self.closed(paths).await? {
            view
        } else {
            self.snapshot(&session, paths).await?
        };
        let copies = self.index.copies(self.id).await.unwrap_or(Value::Null);
        Projection::build(previous, snapshot, paths, copies)
    }
    async fn snapshot(
        &self,
        session: &Session<'_>,
        paths: &BTreeSet<String>,
    ) -> Result<Snapshot, EngineError> {
        let scope = Scope {
            tree: "/".into(),
            paths: paths.iter().cloned().collect(),
            ..Default::default()
        };
        let mut snapshot = Snapshot {
            totals: empty(),
            fingerprints: Some(BTreeMap::new()),
            ..Default::default()
        };
        pages(session, &scope, &mut snapshot, Some(self)).await?;
        Ok(snapshot)
    }
    fn commit(
        &self,
        result: Result<Projection, EngineError>,
        paths: &BTreeSet<String>,
        retry: bool,
    ) -> bool {
        let mut entries = self.index.lock();
        let Some(entry) = entries
            .get_mut(self.id)
            .filter(|e| e.task.id == self.task_id)
        else {
            return false;
        };
        let outcome = Outcome::from(&result);
        let notify = entry.snapshot.is_some() || entry.pending_sent;
        match result {
            Ok(view) => self.publish(entry, view, paths, retry),
            Err(_) => entry.restore_dirty(paths, retry),
        }
        self.notify(entry, notify.then_some(paths), outcome, retry);
        let running = entry.running;
        self.index.trim(&mut entries, self.id);
        running
    }
    fn publish(
        &self,
        entry: &mut Entry,
        mut view: Projection,
        paths: &BTreeSet<String>,
        retry: bool,
    ) {
        self.index.cache.invalidate(self.id, Some("statistics"));
        view.cache = self
            .index
            .cache
            .scope(self.id, &entry.generation, "statistics");
        entry.plan_retry(&view, retry);
        if paths.is_empty() {
            entry.last_full = Instant::now();
        }
        entry.snapshot = Some(Arc::new(view));
    }

    fn notify(
        &self,
        entry: &mut Entry,
        paths: Option<&BTreeSet<String>>,
        outcome: Outcome,
        retry: bool,
    ) {
        let success = matches!(outcome, Outcome::Ready);
        entry.running = retry || (success && entry.dirty.pending());
        if !entry.running {
            let phase = if success { "completed" } else { "failed" };
            entry.progress(self.index, self.id, phase, None);
        } else if retry {
            entry.progress(self.index, self.id, "waiting", None);
        }
        if success || !entry.running {
            entry.ready.send_replace(());
            // A fast initial read already delivers the result to the subscriber.
            if let Some(paths) = paths {
                self.index.hand.projects.statistics_ready(self.id, paths);
            }
        }
    }
}

impl Entry {
    fn plan_retry(&mut self, view: &Projection, retry: bool) {
        self.retry_after = None;
        if retry {
            for path in &view.busy {
                self.dirty.mark(Some(path));
            }
        } else if !view.busy.is_empty() {
            self.retry_after = Some(Instant::now() + Duration::from_secs(5));
        }
    }
    fn restore_dirty(&mut self, paths: &BTreeSet<String>, retry: bool) {
        self.dirty.merge(Dirty {
            full: paths.is_empty(),
            paths: paths.clone(),
        });
        if !retry {
            self.failed = Some(Instant::now());
        }
    }
}

impl From<&Result<Projection, EngineError>> for Outcome {
    fn from(result: &Result<Projection, EngineError>) -> Self {
        if result.is_ok() {
            Self::Ready
        } else {
            Self::Failed
        }
    }
}
