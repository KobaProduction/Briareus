use super::*;
use anyhow::Result;
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::time::{sleep, timeout};
use uuid::Uuid;

mod leases;
mod maintenance;
mod wake;

#[test]
fn legacy_job_keeps_flat_execution_fields() -> Result<()> {
    let body = serde_json::json!({
    "id":"old","kind":"stop","resource_id":"one","plan":{"mode":"idle","seconds":60},
    "run_at":60100,"revision":3,"status":"pending","attempts":2,"max_attempts":6,
    "locked_until":null,"created_at":100,"updated_at":100,"last_error":"offline"
    });
    let job: Job = serde_json::from_value(body.clone())?;
    assert_eq!(job.last_error(), Some("offline"));
    let encoded = serde_json::to_value(job)?;
    assert!(encoded.get("execution").is_none());
    assert!(encoded.get("claim_token").is_none());
    for (key, value) in body.as_object().unwrap() {
        assert_eq!(encoded.get(key), Some(value));
    }
    Ok(())
}
#[test]
fn plans_are_utc_and_bounded() {
    assert_eq!(
        Plan::Cron {
            expression: "0 0 * * *".into()
        }
        .deadline(1)
        .unwrap(),
        86_400_000
    );
    assert!(
        Plan::Cron {
            expression: "0 0 0 * * *".into()
        }
        .deadline(1)
        .is_err()
    );
    assert!(Plan::Interval { seconds: 0 }.deadline(1).is_err());
    assert_eq!(Plan::Once { at: 50 }.deadline(500).unwrap(), 50);
    assert_eq!(Plan::Idle { seconds: 2 }.deadline(5).unwrap(), 2005);
}
#[test]
fn idle_touches_reschedule_and_preserve_explicit_override() {
    let touch = |old, at, seconds| {
        idle::update(old, "stop", "project", (at, "generation"), seconds).unwrap()
    };
    let mut job = touch(None, 5000, 10).unwrap();
    job.execution.custom = true;
    let mut job = touch(Some(job), 7000, 3).unwrap();
    assert_eq!(job.run_at, 17000);
    job.status = "cancelled".into();
    job.updated_at = 9000;
    // Automatic suspension must not suppress the old last-used timestamp on re-enable.
    assert!(touch(Some(job.clone()), 7000, 4).is_some());
    job.execution.cancelled_at = Some(9000);
    assert!(touch(Some(job.clone()), 10000, 4).is_some());
    assert!(touch(Some(job), 8000, 4).is_none());
}
#[test]
fn retry_and_deferral_preserve_the_pending_step() -> Result<()> {
    let mut job = Job::new("clear_cookies", "test", Plan::Once { at: 1 })?;
    job.manual = true;
    job.complete(&Outcome::Deferred(10), 1);
    assert!(job.manual);
    job.complete(&Outcome::RetryFrom("reload", "cdp"), 10);
    job.complete(&Outcome::Deferred(100), 20);
    assert_eq!(job.resume.as_deref(), Some("reload"));
    job.complete(&Outcome::Done, 100);
    assert!(job.resume.is_none());
    Ok(())
}

#[test]
fn recurring_failure_exhausts_only_one_occurrence() -> Result<()> {
    for plan in [
        Plan::Interval { seconds: 60 },
        Plan::Cron {
            expression: "0 * * * *".into(),
        },
    ] {
        let mut job = Job::new("reap_tabs", "test", plan.clone())?;
        job.execution.attempts = job.max_attempts;
        job.complete(&Outcome::Retry("cdp"), 60000);
        assert_eq!(job.status, "pending");
        assert_eq!(job.execution.attempts, 0);
        assert_eq!(job.run_at, plan.deadline(60000)?);
        assert_eq!(job.execution.last_error.as_deref(), Some("cdp"));
        job.complete(&Outcome::Done, 120000);
        assert!(job.execution.last_error.is_none());
    }
    Ok(())
}

fn fixture() {
    assert_eq!(std::env::var("POSTGRES_HOST").unwrap(), "127.0.0.1");
    assert_eq!(
        std::env::var("POSTGRES_DATABASE").unwrap(),
        "briareus_scheduler_test"
    );
}
async fn queue(owner: &'static str) -> Result<Queue> {
    Ok(Queue::open(owner, idle_guard).await?.unwrap())
}

async fn read(q: &Queue, id: &str) -> Job {
    q.list()
        .await
        .unwrap()
        .into_iter()
        .find(|job| job.id == id)
        .unwrap()
}
async fn status(app: &axum::Router, auth: Option<&str>, id: &str, body: &str) -> u16 {
    use tower::ServiceExt;
    let mut request = axum::http::Request::builder()
        .uri(format!("/internal/scheduler/jobs/{id}"))
        .method("POST")
        .header("content-type", "application/json");
    if let Some(value) = auth {
        request = request.header("authorization", value)
    }
    let req = request
        .body(axum::body::Body::from(body.to_owned()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status().as_u16()
}

#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn owner_api_requires_token_and_current_revision() -> Result<()> {
    fixture();
    let queue = queue("serena").await?;
    let key = Uuid::new_v4().to_string();
    let job = Job::new("stop", &key, Plan::Idle { seconds: 600 })?;
    let id = job.id.clone();
    queue.put(job, 20).await?;
    let token = Uuid::new_v4().to_string();
    let app = router(queue.clone(), &token);
    let auth = format!("Bearer {token}");
    verify_commands(&app, &auth, &id).await;
    assert!(!queue.active("stop").await?.contains_key(&key));
    Ok(())
}
async fn verify_commands(app: &axum::Router, auth: &str, id: &str) {
    let command =
        r#"{"revision":1,"command":{"action":"edit","plan":{"mode":"idle","seconds":120}}}"#;
    assert_eq!(status(app, None, id, command).await, 401);
    assert_eq!(status(app, Some("Bearer wrong"), id, command).await, 401);
    assert_eq!(
        status(app, Some(auth), id, &command.replace("idle", "interval")).await,
        409
    );
    assert_eq!(status(app, Some(auth), id, command).await, 200);
    assert_eq!(status(app, Some(auth), id, command).await, 409);
    let cancel = r#"{"revision":2,"command":{"action":"cancel"}}"#;
    assert_eq!(status(app, Some(auth), id, cancel).await, 200);
}
#[test]
fn idle_retries_preserve_manual_until_the_bounded_series_ends() -> Result<()> {
    let mut job = Job::new("save_and_close", "test", Plan::Idle { seconds: 3600 })?;
    job.manual = true;
    job.execution.attempts = 1;
    job.complete(&Outcome::Retry("native_close"), 100);
    assert!(job.manual);
    assert_eq!(job.run_at, 5100);
    job.execution.attempts += 1;
    job.complete(&Outcome::Deferred(10_000), 5100);
    assert_eq!(job.execution.attempts, 1);
    assert!(job.manual);
    check_exhaustion(job);
    Ok(())
}
fn check_exhaustion(mut job: Job) {
    job.execution.attempts = job.max_attempts;
    job.complete(&Outcome::Retry("native_close"), 500);
    assert!(!job.manual);
    assert_eq!(job.execution.attempts, 0);
    assert_eq!(job.run_at, 300500);
    assert_eq!(job.status, "pending");
    job.complete(&Outcome::Blocked("native_outcome_unknown"), 600);
    assert!(job.next().is_none());
    assert_eq!(
        job.execution.last_error.as_deref(),
        Some("native_outcome_unknown")
    );
}
