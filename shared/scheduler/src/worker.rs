use crate::{Job, Outcome, Queue, now, signal, store::LEASE};
use anyhow::Result;
use futures_util::FutureExt;
use std::{panic::AssertUnwindSafe, sync::Arc, time::Duration};
use tokio::{
    sync::watch,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};

pub type Reporter = Arc<dyn Fn(&'static str, &'static str) + Send + Sync>;
pub struct Worker {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    bus: JoinHandle<()>,
}

impl Worker {
    pub fn start<F, Fut>(queue: Queue, limit: usize, execute: F, report: Reporter) -> Self
    where
        F: Fn(Job) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Outcome> + Send + 'static,
    {
        let (stop, rx) = watch::channel(false);
        let bus = tokio::spawn(signal::listen(queue.clone(), report.clone()));
        let runner = Runner {
            queue,
            limit: limit.clamp(1, 32),
            execute: Arc::new(execute),
            report,
        };
        let task = tokio::spawn(runner.run(rx));
        Self { stop, task, bus }
    }

    pub async fn shutdown(mut self, grace: Duration) {
        self.stop.send_replace(true);
        if timeout(grace, &mut self.task).await.is_err() {
            self.task.abort();
            let _ = (&mut self.task).await;
        }
        self.bus.abort();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        self.bus.abort();
        self.task.abort();
    }
}

struct Runner<F> {
    queue: Queue,
    limit: usize,
    execute: Arc<F>,
    report: Reporter,
}

async fn wait(next: Option<i64>) {
    let Some(at) = next else {
        return std::future::pending().await;
    };
    let delay = at.saturating_sub(now()).clamp(0, 60_000);
    sleep(Duration::from_millis(delay as u64)).await;
}

impl<F, Fut> Runner<F>
where
    F: Fn(Job) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Outcome> + Send + 'static,
{
    async fn run(self, mut stop: watch::Receiver<bool>) {
        let mut changes = self.queue.changes();
        let mut tasks = JoinSet::new();
        let mut renewal = tokio::time::interval(Duration::from_secs(25));
        renewal.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while !*stop.borrow() {
            let Ok(due) = self.next_deadline().await else {
                continue;
            };
            tokio::select! {
                biased;
                _ = stop.changed() => break,
                _ = tasks.join_next(), if !tasks.is_empty() => {},
                _ = renewal.tick(), if due.is_some() => self.renew_scope().await,
                _ = changes.changed() => {},
                _ = wait(due), if tasks.len() < self.limit => self.dispatch_due(due, &mut tasks).await,
            }
        }
        while tasks.join_next().await.is_some() {}
    }
    async fn next_deadline(&self) -> Result<Option<i64>> {
        let result = self.queue.next(self.limit).await;
        if result.is_err() {
            (self.report)("scheduler.worker", "read");
            sleep(Duration::from_secs(2)).await;
        }
        result
    }
    async fn renew_scope(&self) {
        if self.queue.renew_scope().await.is_err() {
            (self.report)("scheduler.worker", "scope");
        }
    }
    async fn dispatch_due(&self, due: Option<i64>, tasks: &mut JoinSet<()>) {
        if due.is_some_and(|at| at <= now()) {
            self.dispatch(tasks).await;
        }
    }

    async fn dispatch(&self, tasks: &mut JoinSet<()>) {
        match self.queue.claim(self.limit).await {
            Ok(Some(claim)) => self.spawn(tasks, claim),
            Ok(None) => sleep(Duration::from_millis(100)).await,
            Err(_) => {
                (self.report)("scheduler.worker", "claim");
                sleep(Duration::from_secs(2)).await;
            }
        }
    }
    fn spawn(&self, tasks: &mut JoinSet<()>, claim: crate::lease::Claim) {
        let queue = self.queue.clone();
        let execute = self.execute.clone();
        let report = self.report.clone();
        tasks.spawn(async move {
            let job = &claim.job;
            let future = async { execute(job.clone()).await };
            if perform(&queue, &claim, future, &report).await.is_err() {
                report("scheduler.worker", "storage")
            }
        });
    }
}

async fn perform(
    queue: &Queue,
    claim: &crate::lease::Claim,
    future: impl Future<Output = Outcome>,
    report: &Reporter,
) -> Result<()> {
    let future = AssertUnwindSafe(future).catch_unwind();
    tokio::pin!(future);
    let outcome = loop {
        tokio::select! {
            result=&mut future=>break result.unwrap_or(Outcome::Retry("panic")),
            _=sleep(Duration::from_millis(LEASE as u64/3))=>{
                queue.renew(claim).await?;
            }
        }
    };
    if let Outcome::Retry(reason) | Outcome::RetryFrom(_, reason) | Outcome::Blocked(reason) =
        &outcome
    {
        report("scheduler.job", reason);
    }
    queue.finish(claim, outcome).await
}
