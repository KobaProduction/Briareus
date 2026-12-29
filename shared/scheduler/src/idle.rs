//! Activity is coalesced per resource. The owner rechecks live activity before closing it.
use crate::{Job, Plan, Queue, now};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

#[derive(Clone, Default)]
pub struct Activity(Arc<Pending>);

#[derive(Default)]
struct Pending {
    resources: Mutex<Resources>,
    wake: Notify,
    flushed: tokio::sync::watch::Sender<()>,
}

pub(crate) type Batch = BTreeMap<String, (i64, String)>;

#[derive(Default)]
struct Resources {
    live: Batch,
    entries: Batch,
}

impl Activity {
    /// Once the owner has stopped accepting work, reconcile removals that may
    /// still be inside a batch. Keep unconfirmed resources for operator review.
    pub async fn retire_forgotten(&self, queue: &Queue, kind: &str) -> anyhow::Result<()> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT resource_id FROM scheduled_jobs WHERE scope=$1 AND kind=$2 AND due IS NOT NULL",
        )
        .bind(queue.instance())
        .bind(kind)
        .fetch_all(queue.pool())
        .await?;
        let forgotten = rows
            .into_iter()
            .filter(|id| self.generation(id).is_none())
            .map(|id| (id, (0, String::new())))
            .collect::<Batch>();
        if !forgotten.is_empty() {
            let waiting = queue.flush_idle(kind, 0, forgotten).await?;
            anyhow::ensure!(waiting.is_empty(), "idle jobs still running");
        }
        Ok(())
    }

    fn resources(&self) -> std::sync::MutexGuard<'_, Resources> {
        self.0.resources.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn generation(&self, id: &str) -> Option<String> {
        self.resources()
            .live
            .get(id)
            .map(|(_, generation)| generation.clone())
    }

    /// Includes touches not yet flushed by the batching task.
    pub fn last_activity(&self, job: &Job) -> Option<i64> {
        let resources = self.resources();
        let (at, generation) = resources.live.get(&job.resource_id)?;
        (generation == &job.generation).then_some(*at)
    }

    pub fn refresh_deadlines(&self, replace: bool) {
        let mut resources = self.resources();
        let Resources { live, entries } = &mut *resources;
        if replace {
            for (_, generation) in live.values_mut() {
                *generation = uuid::Uuid::new_v4().to_string();
            }
        }
        entries.extend(live.clone());
        self.0.wake.notify_one();
    }

    /// Check while holding the same resource lock used by open/close.
    pub fn current(&self, job: &Job) -> bool {
        self.generation(&job.resource_id).as_ref() == Some(&job.generation)
    }

    pub fn opened(&self, id: &str) {
        self.record(id, now(), true);
    }
    pub fn touch(&self, id: &str) {
        self.touch_at(id, now())
    }

    /// Wait for this activity to be committed, including a busy job that must
    /// first release its lease. Do not acknowledge a cancelled or failed write.
    pub async fn persist(&self, q: &Queue, kind: &str, id: &str) -> anyhow::Result<Job> {
        let mut flushed = self.0.flushed.subscribe();
        let at = now();
        self.touch_at(id, at);
        let wait = async {
            loop {
                flushed.changed().await?;
                if let Some(job) = q.scoped_job(kind, id).await?
                    && self.current(&job)
                    && job.active()
                    && (job.last_activity >= at || job.manual)
                {
                    return Ok(job);
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(5), wait).await?
    }
    pub fn touch_at(&self, id: &str, at: i64) {
        self.record(id, at, false);
    }

    fn record(&self, id: &str, at: i64, replace: bool) {
        let mut resources = self.resources();
        if replace {
            resources.live.remove(id);
        }
        let entry = resources
            .live
            .entry(id.into())
            .or_insert_with(|| (at, uuid::Uuid::new_v4().to_string()));
        entry.0 = at;
        let latest = entry.clone();
        resources.entries.insert(id.into(), latest);
        self.0.wake.notify_one();
    }

    pub fn forget(&self, id: &str) {
        let mut resources = self.resources();
        resources.live.remove(id);
        resources.entries.insert(id.into(), (0, String::new()));
        self.0.wake.notify_one();
    }

    fn drain(&self) -> Batch {
        std::mem::take(&mut self.resources().entries)
    }

    pub async fn run(
        &self,
        q: Queue,
        kind: &'static str,
        period: impl Fn() -> u64,
        report: crate::Reporter,
    ) {
        loop {
            self.0.wake.notified().await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            let entries = self.drain();
            if entries.is_empty() {
                continue;
            }
            let result = q.flush_idle(kind, period(), entries.clone()).await;
            if result.is_ok() {
                self.0.flushed.send_replace(());
            }
            self.finish_batch(entries, result, &report).await;
        }
    }
    async fn finish_batch(
        &self,
        entries: Batch,
        result: anyhow::Result<Batch>,
        report: &crate::Reporter,
    ) {
        match result {
            Ok(remaining) if !remaining.is_empty() => {
                self.retry(remaining);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Ok(_) => {}
            Err(_) => {
                report("scheduler.idle", "storage");
                self.retry(entries);
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }

    fn retry(&self, entries: Batch) {
        let pending = &mut self.resources().entries;
        for (id, ts) in entries {
            pending.entry(id).or_insert(ts);
        }
        self.0.wake.notify_one();
    }
}

fn cancel(old: Option<Job>) -> Option<Job> {
    old.filter(|j| (j.active() && j.status != "running") || j.status == "suspended")
        .map(|mut j| {
            j.status = "cancelled".into();
            j.revision += 1;
            j
        })
}

fn unchanged(job: &Job, previous: &Job, at: i64) -> bool {
    previous
        .execution
        .cancelled_at
        .is_some_and(|cancelled| cancelled >= at)
        || (previous.active()
            && (previous.manual || (previous.last_activity > at && previous.plan == job.plan)))
}

fn inherit(job: &mut Job, previous: Job, at: &mut i64) -> bool {
    if previous.status == "running" {
        return false;
    }
    if previous.generation == job.generation {
        if previous.execution.custom {
            job.plan = previous.plan.clone();
            job.execution.custom = true;
        }
        if unchanged(job, &previous, *at) {
            return false;
        }
        *at = (*at).max(previous.last_activity);
    }
    job.id = previous.id;
    job.created_at = previous.created_at;
    job.revision = previous.revision + 1;
    true
}
pub(crate) fn update(
    old: Option<Job>,
    kind: &str,
    key: &str,
    activity: (i64, &str),
    seconds: u64,
) -> anyhow::Result<Option<Job>> {
    let (mut at, generation) = activity;
    if seconds == 0 || at == 0 {
        return Ok(cancel(old));
    }
    let mut job = Job::new(kind, key, Plan::Idle { seconds })?;
    job.generation = generation.into();
    if let Some(previous) = old
        && !inherit(&mut job, previous, &mut at)
    {
        return Ok(None);
    }
    job.last_activity = at;
    job.run_at = job.plan.deadline(at)?;
    Ok(Some(job))
}
