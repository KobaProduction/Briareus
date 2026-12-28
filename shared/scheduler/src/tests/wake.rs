use super::*;
#[tokio::test]
#[ignore = "isolated PostgreSQL and Valkey"]
async fn isolated_leases_and_recovery() -> Result<()> {
    fixture();
    let key = Uuid::new_v4().to_string();
    let (a, b) = tokio::try_join!(queue("serena"), queue("serena"))?;
    leases::race(&a, &b, &key).await?;
    let gh = queue("ghidra").await?;
    assert!(gh.list().await?.iter().all(|j| j.resource_id != key));
    let timer = Job::new("stop", &key, Plan::Once { at: 1 })?;
    let id = timer.id.clone();
    gh.put(timer, 10).await?;
    drop(gh);
    let reopened = queue("ghidra").await?;
    let due = reopened.claim(1).await?.unwrap();
    assert_eq!(due.job.id, id);
    reopened.finish(&due, Outcome::Done).await?;
    assert!(reopened.next(1).await?.is_none());
    cross_process_wake(&a, &b).await
}

fn counting_worker(q: Queue, report: Reporter, count: &Arc<AtomicUsize>) -> Worker {
    let hits = count.clone();
    Worker::start(
        q,
        1,
        move |_| {
            hits.fetch_add(1, Ordering::SeqCst);
            async { Outcome::Done }
        },
        report,
    )
}
async fn wait_for_history(q: &Queue, id: &str, seconds: u64, poll_ms: u64) -> Result<()> {
    timeout(Duration::from_secs(seconds), async {
        while q.history(id).await.unwrap().is_empty() {
            sleep(Duration::from_millis(poll_ms)).await;
        }
    })
    .await?;
    Ok(())
}
async fn cross_process_wake(a: &Queue, b: &Queue) -> Result<()> {
    let reports: Reporter = Arc::new(|component, reason| eprintln!("{component} {reason}"));
    let count = Arc::new(AtomicUsize::new(0));
    let reader = counting_worker(b.clone(), reports.clone(), &count);
    let publisher = tokio::spawn(signal::listen(a.clone(), reports));
    sleep(Duration::from_millis(750)).await;
    let mut job = Job::new("stop", &Uuid::new_v4().to_string(), Plan::Once { at: 1 })?;
    job.max_attempts = 1;
    let id = job.id.clone();
    a.put(job, 10).await?;
    wait_for_history(a, &id, 8, 50).await?;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    reader.shutdown(Duration::from_secs(1)).await;
    publisher.abort();
    Ok(())
}
fn track_outage() -> (Arc<tokio::sync::Notify>, Reporter) {
    let disconnected = Arc::new(tokio::sync::Notify::new());
    let signal = disconnected.clone();
    let report: Reporter = Arc::new(move |source, reason| {
        if source == "scheduler.valkey" && reason == "disconnected" {
            signal.notify_one()
        }
    });
    (disconnected, report)
}
// The operator starts this optional test with a disposable Valkey on loopback,
// then restarts that instance after the first subscription. The test itself
// never stops or reconfigures a server.
#[tokio::test]
#[ignore = "operator-driven Valkey restart in the disposable loopback rig"]
async fn valkey_reconnect_reads_committed_work() -> Result<()> {
    if std::env::var("BRIAREUS_TEST_VALKEY_RESTART").as_deref() != Ok("1") {
        return Ok(());
    }
    fixture();
    assert!(std::env::var("VALKEY_URL")?.starts_with("redis://127.0.0.1:"));
    let reader = queue("ghidra").await?;
    let writer = queue("ghidra").await?;
    // A publisher registered before the outage may still write locally.
    writer.ensure_publisher().await?;
    let (disconnected, report) = track_outage();
    let count = Arc::new(AtomicUsize::new(0));
    let worker = counting_worker(reader, report, &count);
    let result = write_during_outage(&writer, &disconnected).await;
    worker.shutdown(Duration::from_secs(1)).await;
    result?;
    assert_eq!(count.load(Ordering::SeqCst), 1);
    Ok(())
}
async fn write_during_outage(writer: &Queue, disconnected: &tokio::sync::Notify) -> Result<()> {
    timeout(Duration::from_secs(30), disconnected.notified()).await?;
    // A cold writer that nobody can track cannot introduce a new deadline.
    let cold = queue("ghidra").await?;
    assert!(cold.ensure_publisher().await.is_err());
    // Use a separate queue without a subscriber. Only a reconnect can discover it.
    let job = Job::new("stop", &Uuid::new_v4().to_string(), Plan::Once { at: 1 })?;
    let id = job.id.clone();
    writer.put(job, 10).await?;
    wait_for_history(writer, &id, 30, 100).await
}
