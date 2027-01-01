//! A statistics task belongs to one open session. It carries no native handle
//! while queued and never competes for admission in the agent command queue.
use super::*;

pub(super) struct Task {
    pub(super) id: uuid::Uuid,
    phase: &'static str,
    revision: u64,
    processed: usize,
}

impl Task {
    pub(super) fn queued() -> Self {
        Self {
            id: uuid::Uuid::new_v4(),
            phase: "queued",
            revision: 1,
            processed: 0,
        }
    }

    pub(super) fn value(&self, generation: &str) -> Value {
        json!({"task_id": self.id.to_string(), "session_generation":generation, "state":self.phase,
            "revision":self.revision, "processed": self.processed})
    }
}

impl Entry {
    pub(super) fn progress(
        &mut self,
        index: &Index,
        id: &str,
        phase: &'static str,
        count: Option<usize>,
    ) {
        let processed = count.unwrap_or(self.task.processed);
        if self.task.phase == phase && self.task.processed == processed {
            return;
        }
        self.task.phase = phase;
        self.task.processed = processed;
        self.task.revision += 1;
        index
            .hand
            .projects
            .statistics_task(id, self.task.value(&self.generation));
    }
}

pub(in crate::bulk::statistics) struct Scan<'a> {
    pub(super) index: &'a Index,
    pub(super) task_id: uuid::Uuid,
    pub(super) id: &'a str,
    pub(super) generation: &'a str,
}

impl Scan<'_> {
    fn active(&self, phase: &'static str, count: Option<usize>) -> bool {
        let mut entries = self.index.lock();
        let Some(entry) = entries.get_mut(self.id) else {
            return false;
        };
        if !entry.running
            || entry.task.id != self.task_id
            || entry.generation != self.generation
            || self.index.generation(self.id).as_deref() != Some(self.generation)
        {
            return false;
        }
        entry.progress(self.index, self.id, phase, count);
        true
    }

    pub(in crate::bulk::statistics) fn processed(&self, count: usize) {
        self.active("running", Some(count));
    }

    fn reserved(&self) -> bool {
        self.index
            .hand
            .jobs
            .as_ref()
            .is_some_and(|j| j.running_for_statistics(self.id))
    }

    /// The release signal is subscribed before occupancy is checked. A
    /// simultaneous close also wakes us, even if the worker has been replaced.
    async fn wait(&self, contention: Option<Duration>) -> Result<(), EngineError> {
        let mut changed = self.index.jobs.subscribe();
        let mut grace = contention;
        loop {
            let reservation = self.reserved();
            let lease = self.index.hand.projects.statistics_waiter(self.id).await;
            if !reservation && lease.is_none() && grace.is_none() {
                return self
                    .active("running", None)
                    .then_some(())
                    .ok_or_else(protocol);
            }
            if !self.active("waiting", None) {
                return Err(protocol());
            }
            Self::wait_for_release(&mut changed, lease, reservation, grace.take()).await;
        }
    }

    async fn wait_for_release(
        changed: &mut watch::Receiver<()>,
        lease: Option<watch::Receiver<()>>,
        reserved: bool,
        grace: Option<Duration>,
    ) {
        let sleep = if reserved || lease.is_some() {
            ACTIVE
        } else {
            grace.unwrap_or(ACTIVE)
        };
        // Only administrative locks and admission races lack a lease
        // signal. Back off there, without spinning or joining the queue.
        tokio::select! {
            _ = changed.changed() => {},
            _ = async { if let Some(mut watch) = lease { let _ = watch.changed().await; }
                else { std::future::pending::<()>().await; } } => {},
            _ = tokio::time::sleep(sleep) => {},
        }
    }
    pub(in crate::bulk::statistics) async fn page(
        &self,
        session: &Session<'_>,
        scope: &Scope,
        body: Value,
    ) -> Result<Value, EngineError> {
        let mut delay = Duration::from_millis(50);
        let mut grace = None;
        loop {
            self.wait(grace).await?;
            match session
                .call(STATS, json!({"program_tree":scope.tree}), body.clone())
                .await
            {
                Err(EngineError::Queue("busy" | "queue_full" | "queue_timeout")) => {
                    grace = Some(delay);
                    delay = (delay * 2).min(Duration::from_secs(2));
                }
                result => return result,
            }
        }
    }
}
