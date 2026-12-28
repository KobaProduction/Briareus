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
    policy: JoinHandle<()>,
}

impl Schedule {
    pub async fn shutdown(self) {
        self.policy.abort();
        self.feed.abort();
        self.worker.shutdown(Duration::from_secs(5)).await;
    }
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
        let timeout = self.settings.timeout();
        let _reservation = match self.reserve(&job.resource_id) {
            Ok(guard) => guard,
            Err(outcome) => return outcome,
        };
        match timeout {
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
        }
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
    let Some(queue) = Queue::open("ghidra", idle_guard).await? else {
        return Ok(None);
    };
    let worker = start_worker(projects, &settings, jobs, &queue, report.clone());
    let policy = watch_policy(projects.clone(), &settings);
    let feed = activity_feed(projects, settings, queue.clone(), report);
    Ok(Some(Schedule {
        queue,
        worker,
        feed,
        policy,
    }))
}
