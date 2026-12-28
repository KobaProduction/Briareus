use super::*;

impl Browser {
    async fn observe_idle_target(&self, client: &Cdp, item: Value) {
        let Some(id) = item["page_id"].as_str() else {
            return;
        };
        let attached =
            tokio::time::timeout(Duration::from_secs(3), self.attach_page(client, id)).await;
        if let Ok(Ok(connection)) = attached
            && !connection.activity_monitored()
        {
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                connection.monitor_activity(self.0.tabs.clone(), id.into()),
            )
            .await;
        }
    }

    async fn observe_idle_targets(&self, client: &Cdp, policy: &Policy) -> Result<()> {
        // Renderer probes run outside mutation/inventory locks.
        let items = self.0.tabs.summaries(policy, true)?;
        stream::iter(items)
            .for_each_concurrent(4, |item| {
                let client = client.clone();
                async move { self.observe_idle_target(&client, item).await }
            })
            .await;
        Ok(())
    }

    async fn idle_target_monitored(&self, id: &str) -> bool {
        self.0
            .sessions
            .lock()
            .await
            .get(id)
            .and_then(|slot| slot.connection.get())
            .is_some_and(|connection| connection.activity_monitored())
    }

    async fn retire_idle_lease(&self, client: &Cdp, lease: CloseLease) -> Result<()> {
        let id = lease.id().to_owned();
        self.close_target(client, &id, self.0.settings.timeout)
            .await?;
        lease.commit()?;
        if let Some(connection) = self.0.sessions.lock().await.remove(&id) {
            connection.target_closed();
        }
        Ok(())
    }

    async fn close_idle_targets(&self, client: &Cdp, policy: &Policy) -> Result<usize> {
        let candidates = self
            .0
            .tabs
            .idle_candidates(&policy.tab_policy, Instant::now())?;
        let mut removed = 0;
        for lease in candidates {
            if !self.idle_target_monitored(lease.id()).await {
                continue;
            }
            self.retire_idle_lease(client, lease).await?;
            removed += 1;
        }
        Ok(removed)
    }

    fn same_idle_transport(&self, client: &Cdp) -> bool {
        self.0
            .lifecycle
            .attached()
            .is_some_and(|attached| attached.same_connection(client))
    }

    // Foreground operations, not this reaper, own CDP attachment and recovery.
    pub async fn cleanup_idle(&self) -> Result<usize> {
        let policy = self.0.policy.snapshot()?;
        if !policy.tab_policy.idle_close_enabled {
            return Ok(0);
        }
        let Some(client) = self.0.lifecycle.attached() else {
            return Ok(0);
        };
        if self.0.lifecycle.process_state().await?.manually_stopped {
            return Ok(0);
        }
        self.observe_idle_targets(&client, &policy).await?;
        let _lock = self.0.tab_changes.lock().await;
        // A lifecycle restart may replace the observed transport.
        if self.same_idle_transport(&client) {
            self.close_idle_targets(&client, &policy).await
        } else {
            Ok(0)
        }
    }
}
