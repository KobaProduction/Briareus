use super::*;
fn maintenance(key: &str, seconds: u64) -> Result<Job> {
    Job::new("maintenance", key, Plan::Interval { seconds })
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn capacity_reset_and_maintenance_restart() -> Result<()> {
    fixture();
    let q = Queue::open("ghidra", maintenance_guard).await?.unwrap();
    let key = Uuid::new_v4().to_string();
    let job = maintenance(&key, 60)?;
    let id = job.id.clone();
    q.seed(job).await?;
    q.seed(maintenance(&key, 120)?).await?;
    refresh_while_running(&q, &id, &key).await?;
    retry_and_edit(&q, &id).await?;
    cancel_and_reseed(&q, &id, &key).await?;
    backfill(&q, &id).await?;
    check_reset(&q, &id, &key).await
}
async fn refresh_while_running(q: &Queue, id: &str, key: &str) -> Result<()> {
    let seeded = read(q, id).await;
    assert_eq!(seeded.plan, Plan::Interval { seconds: 120 });
    q.act(id, seeded.revision, Action::Run).await?;
    let held = q.claim(1).await?.unwrap();
    assert!(q.prepare_reset("maintenance").await.is_err());
    q.seed(maintenance(key, 180)?).await?;
    q.renew(&held).await?;
    q.finish(&held, Outcome::Done).await?;
    assert_eq!(read(q, id).await.plan, Plan::Interval { seconds: 180 });
    Ok(())
}
async fn retry_and_edit(q: &Queue, id: &str) -> Result<()> {
    q.act(id, read(q, id).await.revision, Action::Run).await?;
    let retry = q.claim(1).await?.unwrap();
    q.finish(&retry, Outcome::RetryFrom("reload", "cdp"))
        .await?;
    assert_eq!(read(q, id).await.resume.as_deref(), Some("reload"));
    q.act(
        id,
        read(q, id).await.revision,
        Action::Edit {
            plan: Plan::Interval { seconds: 300 },
        },
    )
    .await?;
    assert!(read(q, id).await.resume.is_none());
    Ok(())
}
async fn cancel_and_reseed(q: &Queue, id: &str, key: &str) -> Result<()> {
    q.act(id, read(q, id).await.revision, Action::Cancel)
        .await?;
    q.seed(maintenance(key, 30)?).await?;
    assert_eq!(read(q, id).await.status, "cancelled");
    let extra = Job::new(
        "maintenance",
        &Uuid::new_v4().to_string(),
        Plan::Once { at: now() + 999999 },
    )?;
    q.put(extra, 1).await?;
    assert!(
        q.act(id, read(q, id).await.revision, Action::Run)
            .await
            .is_err()
    );
    Ok(())
}
async fn backfill(q: &Queue, id: &str) -> Result<()> {
    sqlx::query("UPDATE scheduled_jobs SET body=(body::jsonb-'cap')::text WHERE id=$1")
        .bind(id)
        .execute(q.pool())
        .await?;
    q.backfill_limit("maintenance", 1).await?;
    assert_eq!(read(q, id).await.execution.cap, Some(1));
    Ok(())
}
async fn check_reset(q: &Queue, id: &str, key: &str) -> Result<()> {
    let pending = q.prepare_reset("maintenance").await?;
    assert!(q.put(maintenance(key, 100)?, 1).await.is_err());
    drop(pending);
    assert_eq!(q.active("maintenance").await?.len(), 1);
    q.prepare_reset("maintenance").await?.commit().await?;
    assert!(q.active("maintenance").await?.is_empty());
    assert!(
        q.act(id, read(q, id).await.revision, Action::Run)
            .await
            .is_err()
    );
    Ok(())
}
