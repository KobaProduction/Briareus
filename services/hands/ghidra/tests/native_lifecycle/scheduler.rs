use super::*;
use briareus_ghidra::{
    jobs::{CloseReservation, Jobs},
    scheduling::{self, Schedule},
    session_settings::SessionSettings,
};
use briareus_scheduler::{Action, Job, Outcome, Plan, Queue};

#[tokio::test]
async fn scheduler_keeps_uncertain_native_save_blocked() {
    let (_directory, state, pool, server) = setup(false).await;
    let project = pool.create_project("uncertain", "").await.unwrap();
    let id = project["project_id"].as_str().unwrap();
    let mut job = Job::new("save_and_close", id, Plan::Idle { seconds: 60 }).unwrap();
    job.generation = pool.activity.generation(id).unwrap();
    job.manual = true;
    for lost in [true, false] {
        state.lose_save_reply.store(lost, Ordering::SeqCst);
        assert!(matches!(
            pool.expire_project(&job, Duration::from_secs(60)).await,
            Outcome::Blocked("native_outcome_unknown")
        ));
        assert!(state.project.lock().await.is_some());
    }
    server.abort();
}

#[tokio::test]
async fn scheduler_checks_project_identity_and_native_save_before_close() {
    let (_directory, state, pool, server) = setup(false).await;
    let project = pool.create_project("scheduled", "").await.unwrap();
    let id = project["project_id"].as_str().unwrap();
    let mut job = Job::new("save_and_close", id, Plan::Idle { seconds: 3600 }).unwrap();
    job.generation = pool.activity.generation(id).unwrap();
    let timeout = Duration::from_secs(3600);
    assert!(matches!(
        pool.expire_project(&job, timeout).await,
        Outcome::Deferred(_)
    ));
    check_stale_jobs(&pool, id, &mut job, timeout).await;
    check_save_retry(&pool, &state, id, &job, timeout).await;
    server.abort();
}

async fn check_save_retry(
    pool: &ProjectPool,
    state: &Fixture,
    id: &str,
    job: &Job,
    timeout: Duration,
) {
    state.fail_save.store(true, Ordering::SeqCst);
    assert!(matches!(
        pool.expire_project(job, timeout).await,
        Outcome::Retry(_)
    ));
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "active");
    state.fail_save.store(false, Ordering::SeqCst);
    assert!(matches!(
        pool.expire_project(job, timeout).await,
        Outcome::Done
    ));
    assert_eq!(pool.session_info(id).await.unwrap()["session"], "available");
}

async fn check_stale_jobs(pool: &ProjectPool, id: &str, job: &mut Job, timeout: Duration) {
    job.manual = true;
    job.generation = "previous-session".into();
    assert!(matches!(
        pool.expire_project(job, timeout).await,
        Outcome::Cancelled
    ));
    job.generation = pool.activity.generation(id).unwrap();
    job.resource_id = "unassigned".into();
    assert!(matches!(
        pool.expire_project(job, timeout).await,
        Outcome::Cancelled
    ));
    job.resource_id = id.into();
}

#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn scheduler_pg_policy_reservation_and_release() {
    assert_test_database();
    let (directory, state, pool, server) = setup(false).await;
    let settings = SessionSettings::open(directory.path(), 3600.0).unwrap();
    let journal = tempfile::tempdir().unwrap();
    let jobs = Jobs::open(journal.path(), None, false).unwrap();
    let schedule = start_schedule(&pool, &settings, &jobs).await;
    let project = pool.create_project("timer", "").await.unwrap();
    let id = project["project_id"].as_str().unwrap();
    let guard = jobs.reserve_idle_close(id).unwrap().unwrap();
    let exercise = exercise_policy(&schedule.queue, id, &settings, &state, guard);
    tokio::time::timeout(Duration::from_secs(22), exercise)
        .await
        .unwrap();
    schedule.shutdown().await;
    server.abort();
}

pub(super) fn assert_test_database() {
    assert_eq!(std::env::var("POSTGRES_HOST").unwrap(), "127.0.0.1");
    assert_eq!(
        std::env::var("POSTGRES_DATABASE").unwrap(),
        "briareus_scheduler_test"
    );
}

async fn start_schedule(pool: &ProjectPool, settings: &SessionSettings, jobs: &Jobs) -> Schedule {
    scheduling::start(
        pool,
        Some(settings),
        Arc::new(|_, _| {}),
        Some(jobs.clone()),
    )
    .await
    .unwrap()
    .unwrap()
}

async fn find_idle(q: &Queue, id: &str, seconds: u64) -> Job {
    loop {
        if let Some(job) = q
            .list()
            .await
            .unwrap()
            .into_iter()
            .find(|j| j.active() && j.resource_id == id && j.plan == Plan::Idle { seconds })
        {
            return job;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn exercise_policy(
    q: &Queue,
    id: &str,
    settings: &SessionSettings,
    state: &Fixture,
    guard: CloseReservation,
) {
    find_idle(q, id, 3600).await;
    settings.set(1800.0).unwrap();
    let armed = find_idle(q, id, 1800).await;
    q.act(&armed.id, armed.revision, Action::Run).await.unwrap();
    while q.history(&armed.id).await.unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(q.history(&armed.id).await.unwrap()[0].outcome, "deferred");
    assert!(state.project.lock().await.is_some());
    drop(guard);
    wait_for_success(q, &armed).await;
    assert!(state.project.lock().await.is_none());
}

async fn wait_for_success(q: &Queue, armed: &Job) {
    loop {
        let history = q.history(&armed.id).await.unwrap();
        if history.first().is_some_and(|run| run.outcome == "success") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
