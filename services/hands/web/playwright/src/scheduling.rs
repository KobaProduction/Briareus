use super::{Arc, Browser, Result, Sessions, Telemetry, reaper_failure};
use briareus_scheduler::{Job, Outcome, Plan, Queue, Reporter, Worker};
use futures_util::StreamExt;
use std::time::Duration;
fn reporter(telemetry: Telemetry) -> Reporter {
    let previous = std::sync::Mutex::new(std::collections::BTreeMap::new());
    Arc::new(move |component, category| {
        let mut states = previous.lock().unwrap_or_else(|e| e.into_inner());
        reaper_failure(
            &telemetry,
            component,
            category,
            states.entry(component).or_default(),
        );
    })
}

async fn execute(browser: Browser, sessions: Sessions, job: Job) -> Outcome {
    match job.kind.as_str() {
        "clear_cookies" => browser.expire_site(&job).await,
        "release_session" => sessions.expire_session(&job).await,
        "reap_tabs" => match browser.cleanup_idle().await {
            Ok(_) => Outcome::Done,
            Err(error) => Outcome::Retry(error.failure_category()),
        },
        _ => Outcome::Cancelled,
    }
}

pub(super) async fn start(
    queue: Queue,
    browser: Browser,
    sessions: Sessions,
    telemetry: Telemetry,
) -> Result<(Worker, tokio::task::JoinHandle<()>)> {
    let seconds = browser.settings().idle_cleanup_interval.as_secs().max(1);
    queue
        .seed(Job::new(
            "reap_tabs",
            "chromium",
            Plan::Interval { seconds },
        )?)
        .await?;
    let report = reporter(telemetry);
    let watch = watch_sessions(sessions.clone(), queue.clone(), report.clone());
    let worker = Worker::start(
        queue,
        4,
        move |job| execute(browser.clone(), sessions.clone(), job),
        report,
    );
    Ok((worker, watch))
}

fn watch_sessions(
    sessions: Sessions,
    queue: briareus_scheduler::Queue,
    report: Reporter,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let feed = sessions.activity.run(
            queue,
            "release_session",
            || sessions.deadline_seconds(),
            report.clone(),
        );
        tokio::select! {
            _ = feed => {},
            _ = sessions.repair_lease_policy(report.clone()) => {},
            _ = watch_policy(&sessions,report.clone()) => {},
        }
    })
}

async fn watch_policy(sessions: &Sessions, report: Reporter) {
    let Some(runtime) = sessions.runtime() else {
        return std::future::pending().await;
    };
    let mut delay = 1;
    loop {
        let start = std::time::Instant::now();
        if policy_subscription(sessions, runtime).await.is_err() {
            report("scheduler.policy", "disconnected");
        }
        if start.elapsed().as_secs() > 60 {
            delay = 1;
        }
        tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
        delay = (delay * 2).min(30);
    }
}

async fn policy_subscription(
    sessions: &Sessions,
    runtime: &briareus_playwright::valkey_state::ValkeyState,
) -> Result<()> {
    let (mut sink, mut messages) = runtime.session_changes().await?.split();
    sessions.refresh_deadlines().await?;
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    loop {
        tokio::select! {
            _ = tick.tick() => {
                tokio::time::timeout(Duration::from_secs(3), sink.ping::<redis::Value>()).await??;
            }
            msg = messages.next() => {
                let msg = msg.ok_or_else(||anyhow::anyhow!("policy stream closed"))?;
                if let Ok(event) = serde_json::from_slice::<serde_json::Value>(msg.get_payload_bytes())
                    && event["kind"] == "policy" {
                    sessions.refresh_deadlines().await?;
                }
            }
        }
    }
}
