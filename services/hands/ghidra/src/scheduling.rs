use crate::{
    jobs::{CloseReservation, Jobs},
    projects::ProjectPool,
    session_settings::SessionSettings,
};
use briareus_scheduler::{Job, Outcome, Queue, Reporter, Worker, idle_guard};
use std::time::Duration;
use tokio::task::JoinHandle;

pub struct Schedule {
    pub queue: Queue,
    worker: Worker,
    feed: JoinHandle<()>,
    saves: JoinHandle<()>,
    policy: JoinHandle<()>,
}

impl Schedule {
    pub async fn shutdown(self) {
        self.shutdown_until(tokio::time::Instant::now() + Duration::from_secs(165))
            .await;
    }

    pub async fn shutdown_until(self, deadline: tokio::time::Instant) {
        self.policy.abort();
        self.feed.abort();
        self.saves.abort();
        let _ = tokio::join!(self.feed, self.saves, self.policy);
        self.worker
            .shutdown(deadline.saturating_duration_since(tokio::time::Instant::now()))
            .await;
    }
}

pub async fn settle(projects: &ProjectPool) -> anyhow::Result<()> {
    if let Some(queue) = projects.schedule.get() {
        projects.saves.retire_forgotten(queue, "autosave").await?;
        projects
            .activity
            .retire_forgotten(queue, "save_and_close")
            .await?;
    }
    Ok(())
}

#[derive(Clone)]
struct IdleRuntime {
    projects: ProjectPool,
    jobs: Option<Jobs>,
    settings: SessionSettings,
}

impl IdleRuntime {
    fn reserve(&self, id: &str) -> Result<Option<CloseReservation>, Outcome> {
        let Some(jobs) = &self.jobs else {
            return Ok(None);
        };
        match jobs.reserve_idle_close(id) {
            Ok(Some(guard)) => Ok(Some(guard)),
            Ok(None) => Err(Outcome::Deferred(briareus_scheduler::now() + 5000)),
            Err(_) => Err(Outcome::Retry("journal")),
        }
    }

    async fn expire(self, job: Job) -> Outcome {
        if !matches!(job.kind.as_str(), "autosave" | "save_and_close") {
            return Outcome::Blocked("unknown_job");
        }
        let _reservation = match self.reserve(&job.resource_id) {
            Ok(guard) => guard,
            Err(outcome) => return outcome,
        };
        if job.kind == "autosave" {
            return self
                .projects
                .autosave(&job, Duration::from_secs(save_delay(&self.settings)))
                .await;
        }
        match self.settings.timeout() {
            Ok(duration) => self.projects.expire_project(&job, duration).await,
            Err(_) => Outcome::Retry("settings"),
        }
    }
}

fn watch_policy(owner: ProjectPool, settings: &SessionSettings) -> JoinHandle<()> {
    let mut changes = settings.changes();
    tokio::spawn(async move {
        while changes.changed().await.is_ok() {
            owner.update_deadlines().await;
            let disabled = owner
                .settings
                .get()
                .and_then(|s| s.policy().ok())
                .is_some_and(|p| !p.autosave_enabled);
            owner.saves.refresh_deadlines(disabled);
        }
    })
}

// Drain already accepted requests when autosave is switched off.
fn save_delay(settings: &SessionSettings) -> u64 {
    settings
        .policy()
        .ok()
        .filter(|p| p.autosave_enabled)
        .map_or(1, |p| p.autosave_delay_seconds)
}

fn save_feed(
    projects: &ProjectPool,
    settings: SessionSettings,
    queue: Queue,
    report: Reporter,
) -> JoinHandle<()> {
    let changes = projects.saves.clone();
    tokio::spawn(async move {
        changes
            .run(queue, "autosave", || save_delay(&settings), report)
            .await;
    })
}

fn activity_feed(
    projects: &ProjectPool,
    settings: SessionSettings,
    queue: Queue,
    report: Reporter,
) -> JoinHandle<()> {
    let activity = projects.activity.clone();
    tokio::spawn(async move {
        let timeout = || {
            settings
                .timeout()
                .map(|d| d.as_secs_f64().ceil() as u64)
                .unwrap_or(5)
        };
        activity.run(queue, "save_and_close", timeout, report).await;
    })
}

fn start_worker(
    projects: &ProjectPool,
    settings: &SessionSettings,
    jobs: Option<Jobs>,
    queue: &Queue,
    report: Reporter,
) -> Worker {
    let runtime = IdleRuntime {
        projects: projects.clone(),
        settings: settings.clone(),
        jobs,
    };
    Worker::start(
        queue.clone(),
        1,
        move |job| runtime.clone().expire(job),
        report,
    )
}

pub async fn start(
    projects: &ProjectPool,
    settings: Option<&SessionSettings>,
    report: Reporter,
    jobs: Option<Jobs>,
) -> anyhow::Result<Option<Schedule>> {
    let Some(settings) = settings.cloned() else {
        return Ok(None);
    };
    let queue = Queue::open("ghidra", idle_guard).await?;
    projects
        .settings
        .set(settings.clone())
        .map_err(|_| anyhow::anyhow!("scheduler already attached"))?;
    let Some(queue) = queue else { return Ok(None) };
    projects
        .schedule
        .set(queue.clone())
        .map_err(|_| anyhow::anyhow!("scheduler already attached"))?;
    Ok(Some(attach(projects, settings, queue, report, jobs)))
}

fn attach(
    projects: &ProjectPool,
    settings: SessionSettings,
    queue: Queue,
    report: Reporter,
    jobs: Option<Jobs>,
) -> Schedule {
    let worker = start_worker(projects, &settings, jobs, &queue, report.clone());
    let policy = watch_policy(projects.clone(), &settings);
    let saves = save_feed(projects, settings.clone(), queue.clone(), report.clone());
    let feed = activity_feed(projects, settings, queue.clone(), report);
    Schedule {
        queue,
        worker,
        feed,
        policy,
        saves,
    }
}
