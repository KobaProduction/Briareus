use super::*;

impl Sessions {
    fn update_cached_deadline(&self, revision: i32, seconds: u64) -> bool {
        let mut cached = self.lease_seconds.lock().unwrap_or_else(|e| e.into_inner());
        if revision <= cached.0 {
            return false;
        }
        let changed = cached.1 != seconds;
        *cached = (revision, seconds);

        changed
    }

    pub(super) async fn apply_deadlines(&self, config: &Configuration) {
        let seconds = if config.lease_policy.idle_close_enabled {
            config.lease_policy.idle_timeout_seconds
        } else {
            0
        };

        if !self.update_cached_deadline(config.revision, seconds) {
            return;
        }
        if seconds == 0 {
            self.release_pending.lock().await.clear();
        }
        for (id, last) in self.lease_activity.lock().await.iter() {
            self.activity
                .touch_at(id, now() - last.elapsed().as_millis() as i64);
        }
    }

    async fn publish_repaired_policy(
        &self,
        runtime: &ValkeyState,
        revision: i32,
        mut delay: u64,
        report: &briareus_scheduler::Reporter,
    ) {
        while runtime
            .publish_session_change("policy", revision, None)
            .await
            .is_err()
        {
            report("scheduler.policy", "publish");
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(delay)) => {},
                _ = self.reconcile_lease.notified() => {
                    self.reconcile_lease.notify_one();
                    break;
                }
            }
            delay = (delay * 2).min(30);
        }
    }
    // Only failed writes or publications arm this repair loop. Notifications
    // coalesce, and a quiet, healthy service does not poll PostgreSQL.
    pub async fn repair_lease_policy(&self, report: briareus_scheduler::Reporter) {
        loop {
            self.reconcile_lease.notified().await;
            let mut delay = 1;
            let actual = loop {
                tokio::time::sleep(Duration::from_secs(delay)).await;
                if let Ok(config) = self.refresh_deadlines().await {
                    break config;
                }
                report("scheduler.policy", "read");
                delay = (delay * 2).min(30);
            };
            if let Some(runtime) = &self.runtime {
                self.publish_repaired_policy(runtime, actual.revision, delay, &report)
                    .await;
            }
        }
    }

    pub async fn refresh_deadlines(&self) -> Result<Configuration, SessionError> {
        let config = self.store.read().await?;
        self.apply_deadlines(&config).await;
        Ok(config)
    }

    pub fn deadline_seconds(&self) -> u64 {
        self.lease_seconds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
    }

    pub async fn expire_session(&self, job: &briareus_scheduler::Job) -> Outcome {
        let id = job.resource_id.as_str();
        let lock = self.operation_lock(id).await;
        let Ok(_active) = lock.try_lock() else {
            return Outcome::Deferred(now() + 5000);
        };

        self.expire_locked_session(job).await
    }

    async fn expire_locked_session(&self, job: &briareus_scheduler::Job) -> Outcome {
        let id = job.resource_id.as_str();
        if !self.activity.current(job) {
            return Outcome::Cancelled;
        }
        let Some(last) = self.lease_activity.lock().await.get(id).copied() else {
            return Outcome::Cancelled;
        };
        let Some(external) = self.connections.lock().await.get(id).cloned() else {
            return Outcome::Cancelled;
        };
        let Ok(status) = external.status().await else {
            return Outcome::Retry("session_status");
        };

        if let Err(outcome) = self.check_idle_policy(job, last).await {
            return outcome;
        }
        self.release_inactive_session(id, &external, status).await
    }
    // The cache is a scheduling hint only. Check PostgreSQL after the I/O
    // above and under the operation lock before touching the connection.
    async fn check_idle_policy(
        &self,
        job: &briareus_scheduler::Job,
        last: Instant,
    ) -> Result<(), Outcome> {
        let config = self
            .refresh_deadlines()
            .await
            .map_err(|_| Outcome::Retry("session_policy"))?;
        if !config.lease_policy.idle_close_enabled || config.session(&job.resource_id).is_err() {
            return Err(Outcome::Cancelled);
        }
        let seconds = self.deadline_seconds();
        if seconds == 0 {
            return Err(Outcome::Cancelled);
        }
        let remaining = job
            .idle_timeout(Duration::from_secs(seconds))
            .saturating_sub(last.elapsed());
        if !remaining.is_zero() {
            return Err(Outcome::Deferred(now() + remaining.as_millis() as i64 + 1));
        }
        Ok(())
    }

    async fn release_inactive_session(
        &self,
        id: &str,
        external: &External,
        status: Value,
    ) -> Outcome {
        if self.release_pending.lock().await.contains(id) {
            return Outcome::Blocked("manual_recovery_required");
        }
        if self
            .release_from_status(id, external, status)
            .await
            .is_err()
        {
            return Outcome::Retry("session_release");
        }
        if self.release_pending.lock().await.contains(id) {
            return Outcome::Blocked("manual_recovery_required");
        }
        if self.lease_activity.lock().await.contains_key(id) {
            return Outcome::Deferred(now() + 5000);
        }
        Outcome::Done
    }

    pub async fn reap_idle(&self) -> Result<(), SessionError> {
        self.reap_idle_at(Instant::now()).await
    }

    pub(super) async fn reap_idle_at(&self, current: Instant) -> Result<(), SessionError> {
        let config = self.store.read().await?;
        if !config.lease_policy.idle_close_enabled {
            self.release_pending.lock().await.clear();
            return Ok(());
        }
        let timeout = Duration::from_secs(config.lease_policy.idle_timeout_seconds);
        let connections = self.connections.lock().await.clone();
        let known_ids: HashSet<_> = config.sessions.iter().map(|s| s.id.clone()).collect();
        for (id, external) in connections {
            if known_ids.contains(&id) {
                self.reap_idle_connection(&id, &external, current, timeout)
                    .await?;
            }
        }
        Ok(())
    }

    async fn lease_expired(&self, id: &str, current: Instant, timeout: Duration) -> bool {
        self.lease_activity
            .lock()
            .await
            .get(id)
            .is_some_and(|last| {
                current
                    .checked_duration_since(*last)
                    .is_some_and(|age| age >= timeout)
            })
    }

    async fn reap_idle_connection(
        &self,
        id: &str,
        external: &External,
        current: Instant,
        timeout: Duration,
    ) -> Result<(), SessionError> {
        let lock = self.operation_lock(id).await;
        let Ok(_active) = lock.try_lock() else {
            return Ok(()); // Never interrupt a live agent operation.
        };
        if !self.lease_expired(id, current, timeout).await {
            self.release_pending.lock().await.remove(id);
            return Ok(());
        }
        if self.release_pending.lock().await.contains(id) {
            return Ok(());
        }
        self.release_expired_group(id, external).await
    }

    async fn confirm_group_release(
        &self,
        id: &str,
        external: &External,
    ) -> Result<(), SessionError> {
        external.disconnect().await?;
        self.lease_activity.lock().await.remove(id);
        self.activity.forget(id);
        self.release_pending.lock().await.remove(id);
        self.notify("connection", Some(id), None).await;
        Ok(())
    }

    async fn flag_unreleased_group(&self, id: &str) {
        let inserted = self.release_pending.lock().await.insert(id.to_owned());
        if inserted {
            self.notify("connection", Some(id), None).await;
        }
    }

    async fn release_expired_group(
        &self,
        id: &str,
        external: &External,
    ) -> Result<(), SessionError> {
        let status = external.status().await?;
        self.release_from_status(id, external, status).await
    }

    async fn release_from_status(
        &self,
        id: &str,
        external: &External,
        status: Value,
    ) -> Result<(), SessionError> {
        if status["connecting"] == true {
            return Ok(());
        }
        // Ordinary disconnect leaves gray groups; require a positive,
        // tab-preserving upstream release acknowledgement.
        if status["connected"] == true && matches!(external.release_owned_group().await, Ok(true)) {
            self.confirm_group_release(id, external).await
        } else {
            self.flag_unreleased_group(id).await;
            Ok(())
        }
    }
}
