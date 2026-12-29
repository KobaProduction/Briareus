use super::*;
fn touch(key: &str, at: i64, generation: &str) -> idle::Batch {
    [(key.to_owned(), (at, generation.to_owned()))]
        .into_iter()
        .collect()
}
#[tokio::test]
#[ignore = "isolated PostgreSQL"]
async fn local_scope_isolation_cancel_policy_and_generation() -> Result<()> {
    fixture();
    let a = queue("serena").await?;
    let b = queue("serena").await?;
    let key = Uuid::new_v4().to_string();
    let ts = now();
    let id = cancel_then_rearm(&a, &b, &key, ts).await?;
    replace_after_claim(&a, &b, &id, &key, ts).await?;
    separate_scopes(&a, &b, &key, ts).await?;
    resume_scope(&a, &b, &id).await?;
    a.flush_idle("stop_project", 0, touch(&key, 0, "")).await?;
    b.flush_idle("stop_project", 0, touch(&key, 0, "")).await?;
    Ok(())
}
async fn cancel_then_rearm(a: &Queue, b: &Queue, key: &str, ts: i64) -> Result<String> {
    a.flush_idle("stop_project", 60, touch(key, ts, "old"))
        .await?;
    let job = a
        .list()
        .await?
        .into_iter()
        .find(|j| j.resource_id == key)
        .unwrap();
    b.act(&job.id, job.revision, Action::Cancel).await?;
    a.flush_idle("stop_project", 3600, touch(key, ts + 1000, "old"))
        .await?;
    Ok(job.id)
}
async fn replace_after_claim(a: &Queue, b: &Queue, id: &str, key: &str, ts: i64) -> Result<()> {
    let armed = read(a, id).await;
    assert_eq!(armed.run_at, ts + 3601000);
    b.act(id, armed.revision, Action::Run).await?;
    assert!(b.claim(1).await?.is_none());
    let claim = a.claim(1).await?.unwrap();
    assert!(claim.job.manual);
    assert_eq!(claim.job.generation, "old");
    replace_busy(a, id, key, ts, &claim).await
}
async fn replace_busy(a: &Queue, id: &str, key: &str, ts: i64, claim: &lease::Claim) -> Result<()> {
    let retry = a
        .flush_idle("stop_project", 60, touch(key, ts + 2000, "new"))
        .await?;
    assert_eq!(retry.len(), 1);
    a.finish(claim, Outcome::Cancelled).await?;
    a.flush_idle("stop_project", 60, retry).await?;
    let replacement = read(a, id).await;
    assert_eq!(replacement.generation, "new");
    assert!(!replacement.manual);
    Ok(())
}
async fn separate_scopes(a: &Queue, b: &Queue, key: &str, ts: i64) -> Result<()> {
    b.flush_idle("stop_project", 60, touch(key, ts + 3000, "other"))
        .await?;
    assert_eq!(
        a.list()
            .await?
            .iter()
            .filter(|j| j.resource_id == key && j.active())
            .count(),
        2
    );
    Ok(())
}
async fn resume_scope(a: &Queue, b: &Queue, id: &str) -> Result<()> {
    let replacement = read(a, id).await;
    sqlx::query("UPDATE scheduled_jobs SET scope_until=0 WHERE id=$1")
        .bind(id)
        .execute(a.pool())
        .await?;
    assert!(b.claim(1).await?.is_none());
    let suspended = read(a, id).await;
    assert_eq!(suspended.status, "suspended");
    assert_eq!(suspended.last_error(), Some("owner_gone"));
    check_resumed(a, id, replacement.run_at).await
}
async fn check_resumed(a: &Queue, id: &str, run_at: i64) -> Result<()> {
    assert_eq!(a.next(1).await?, Some(0));
    assert!(a.claim(1).await?.is_none());
    let resumed = read(a, id).await;
    assert_eq!(resumed.status, "pending");
    assert_eq!(resumed.last_error(), None);
    assert_eq!(resumed.run_at, run_at);
    Ok(())
}
pub(super) async fn race(a: &Queue, b: &Queue, key: &str) -> Result<()> {
    let job = Job::new("stop", key, Plan::Idle { seconds: 60 })?;
    let id = job.id.clone();
    a.put(job, 5).await?;
    let (a1, b1) = tokio::join!(a.act(&id, 1, Action::Run), b.act(&id, 1, Action::Run));
    assert_ne!(a1.is_ok(), b1.is_ok());
    let claim = concurrent_claim(a, b).await?;
    assert!(claim.job.manual);
    assert_busy(a, b, &id, &claim).await?;
    expire(a, &id).await?;
    let replacement = b.claim(1).await?.unwrap();
    assert!(a.renew(&claim).await.is_err());
    assert!(a.finish(&claim, Outcome::Done).await.is_err());
    b.finish(&replacement, Outcome::Retry("transient")).await?;
    verify_retry(a, b, &id).await
}
async fn concurrent_claim(a: &Queue, b: &Queue) -> Result<lease::Claim> {
    let (a2, b2) = tokio::try_join!(a.claim(1), b.claim(1))?;
    assert_ne!(a2.is_some(), b2.is_some());
    Ok(a2.or(b2).unwrap())
}
async fn assert_busy(a: &Queue, b: &Queue, id: &str, claim: &lease::Claim) -> Result<()> {
    assert!(a.act(id, claim.job.revision, Action::Cancel).await.is_err());
    a.renew(claim).await?;
    assert!(b.claim(1).await?.is_none());
    Ok(())
}
async fn expire(a: &Queue, id: &str) -> Result<()> {
    sqlx::query("UPDATE scheduled_jobs SET due=0 WHERE id=$1")
        .bind(id)
        .execute(a.pool())
        .await?;
    Ok(())
}
async fn verify_retry(a: &Queue, b: &Queue, id: &str) -> Result<()> {
    let job = read(a, id).await;
    assert!(job.run_at > now() && job.status == "retry");
    a.act(id, job.revision, Action::Run).await?;
    let claim = b.claim(1).await?.unwrap();
    b.finish(&claim, Outcome::Done).await?;
    assert!(a.claim(1).await?.is_none());
    let history = a.history(id).await?;
    assert_eq!(history.len(), 3);
    for outcome in ["expired", "error", "success"] {
        assert!(history.iter().any(|r| r.outcome == outcome))
    }
    Ok(())
}

#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn effect_checkpoint_survives_crash_and_preserves_confirmed_phase() -> Result<()> {
    fixture();
    let a = queue("ghidra").await?;
    let b = queue("ghidra").await?;
    for confirmed in [false, true] {
        let claim = dispatch_effect(&a, confirmed).await?;
        let id = &claim.job.id;
        // Simulate process loss before the handler can report a result.
        expire(&a, id).await?;
        recover_effect(&b, id, confirmed).await?;
        assert!(a.confirm_effect(&claim.job, "reload").await.is_err());
        assert!(a.finish(&claim, Outcome::Done).await.is_err());
    }
    Ok(())
}
async fn dispatch_effect(a: &Queue, confirmed: bool) -> Result<lease::Claim> {
    let job = Job::new(
        "clear_cookies",
        &Uuid::new_v4().to_string(),
        Plan::Once { at: 1 },
    )?;
    a.put(job, 10).await?;
    let claim = a.claim(1).await?.unwrap();
    a.begin_effect(&claim.job).await?;
    assert!(a.begin_effect(&claim.job).await.is_err());
    if confirmed {
        a.confirm_effect(&claim.job, "reload").await?;
    }
    a.renew(&claim).await?;
    Ok(claim)
}
async fn recover_effect(b: &Queue, id: &str, confirmed: bool) -> Result<()> {
    let retry = b.claim(1).await?;
    if confirmed {
        let retry = retry.unwrap();
        assert_eq!(retry.job.resume.as_deref(), Some("reload"));
        assert!(b.begin_effect(&retry.job).await.is_err());
        b.finish(&retry, Outcome::Done).await?;
    } else {
        assert!(retry.is_none());
        let stopped = read(b, id).await;
        assert_eq!(stopped.status, "failed");
        assert_eq!(
            stopped.execution.last_error.as_deref(),
            Some("effect_unconfirmed")
        );
        assert!(b.claim(1).await?.is_none());
    }
    Ok(())
}
#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn exhausted_local_lease_cannot_start_a_seventh_attempt() -> Result<()> {
    fixture();
    let (a, b) = tokio::try_join!(queue("serena"), queue("serena"))?;
    let key = Uuid::new_v4().to_string();
    let id = last_attempt(&a, &key).await?;
    let last = a.claim(1).await?.unwrap();
    assert_eq!(last.job.execution.attempts, 6);
    sqlx::query("UPDATE scheduled_jobs SET due=0,scope_until=0 WHERE id=$1")
        .bind(&id)
        .execute(a.pool())
        .await?;
    assert!(b.claim(1).await?.is_none());
    assert!(a.claim(1).await?.is_none());
    assert!(a.claim(1).await?.is_none());
    let recovered = read(&a, &id).await;
    assert_eq!(recovered.execution.attempts, 0);
    assert!(recovered.run_at > now() + 290000);
    a.act(&id, recovered.revision, Action::Cancel).await?;
    Ok(())
}
async fn last_attempt(a: &Queue, key: &str) -> Result<String> {
    a.flush_idle("stop_project", 1, touch(key, now() - 2000, "session"))
        .await?;
    let (mut tx, ts) = a.begin().await?;
    let mut job = db::get(&mut tx, "stop_project", key, a.instance())
        .await?
        .unwrap();
    let id = job.id.clone();
    job.execution.attempts = job.max_attempts - 1;
    db::save(&mut tx, job, ts, None).await?;
    tx.commit().await?;
    Ok(id)
}
