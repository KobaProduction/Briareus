use super::*;

impl Browser {
    fn admit_close_all(&self, items: &[Value], operator: bool) -> Result<()> {
        if operator {
            return Ok(());
        }
        for item in items {
            let id = item["page_id"].as_str().ok_or(BrowserError::Protocol)?;
            self.0.policy.snapshot()?.require_agent(id)?;
        }
        Ok(())
    }

    pub async fn close_all(&self, operator: bool) -> Result<Value> {
        self.check_page_access("", operator)?;
        self.ensure().await?;
        let items = self
            .0
            .tabs
            .summaries(&self.0.policy.snapshot()?, operator)?;
        // Validate every target before the first irreversible close.
        self.admit_close_all(&items, operator)?;
        let count = items.len();
        for item in items {
            let id = item["page_id"].as_str().ok_or(BrowserError::Protocol)?;
            self.close_page(id.into(), operator).await?;
        }
        Ok(json!({"closed_count":count,"selected_page_id":""}))
    }

    pub async fn set_label(&self, page_id: &str, label: &str, operator: bool) -> Result<Value> {
        self.check_page_access(page_id, operator)?;
        self.ensure().await?;
        self.0.tabs.label(page_id, label)?;
        self.summary(page_id, operator).await
    }

    pub async fn set_tab_policy(&self, policy: TabPolicy) -> Result<Value> {
        policy.validate()?;
        self.0.policy.update(|p| p.tab_policy = policy)?;
        self.status().await
    }

    fn close_target_admitted(
        targets: &[TargetInfo],
        other: &BTreeSet<String>,
        id: &str,
        retire_for: Option<&str>,
    ) -> Result<bool> {
        let selected = targets
            .iter()
            .any(|target| target.target_id == id && target.default_page(other));
        if let Some(replacement) = retire_for {
            let idle = targets.iter().any(|target| {
                target.target_id == id && target.default_page(other) && target.idle()
            });
            let replacement_ready = targets.iter().any(|target| {
                target.target_id == replacement && target.default_page(other) && !target.idle()
            });
            return Ok(idle && replacement_ready);
        }
        if !selected {
            return Err(TabError::Missing.into());
        }
        Ok(true)
    }

    async fn await_idle_marker(&self, client: &Cdp, id: &str, deadline: Duration) -> Result<()> {
        tokio::time::timeout(deadline.min(Duration::from_secs(5)), async {
            loop {
                let (targets, other) = self.read_targets(client).await?;
                if targets.iter().any(|target| {
                    target.target_id == id && target.default_page(&other) && target.idle()
                }) {
                    return Ok::<_, BrowserError>(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .map_err(|_| PageError::LoadTimeout)?
    }

    async fn create_idle_marker(&self, client: &Cdp, deadline: Duration) -> Result<String> {
        let reply = client
            .call(
                "Target.createTarget",
                json!({"url":IDLE_TARGET_URL,"background":true}),
                deadline,
            )
            .await?;
        Ok(reply["targetId"]
            .as_str()
            .ok_or(BrowserError::Protocol)?
            .to_owned())
    }

    fn has_other_page(targets: &[TargetInfo], other: &BTreeSet<String>, id: &str) -> bool {
        targets
            .iter()
            .any(|target| target.target_id != id && target.default_page(other))
    }

    async fn preserve_last_window(
        &self,
        client: &Cdp,
        id: &str,
        deadline: Duration,
        inventory: TargetInventory<'_>,
    ) -> Result<()> {
        if Self::has_other_page(inventory.targets, inventory.other_contexts, id) {
            return Ok(());
        }
        let idle_id = self.create_idle_marker(client, deadline).await?;
        if idle_id == id {
            return Err(BrowserError::Protocol);
        }
        // Never retire the last real window until the marker commits.
        self.await_idle_marker(client, &idle_id, deadline).await
    }

    async fn await_target_closed(&self, client: &Cdp, id: &str, deadline: Duration) -> Result<()> {
        tokio::time::timeout(deadline.min(Duration::from_secs(5)), async {
            loop {
                let (targets, other) = self.read_targets(client).await?;
                if !targets.iter().any(|target| target.target_id == id) {
                    self.apply_inventory(client, targets, &other).await?;
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .map_err(|_| PageError::LoadTimeout)?
    }

    async fn close_physical_target(
        &self,
        client: &Cdp,
        id: &str,
        deadline: Duration,
    ) -> Result<()> {
        let result = client
            .call("Target.closeTarget", json!({"targetId":id}), deadline)
            .await?;
        if result["success"] != true {
            return Err(BrowserError::Protocol);
        }
        self.await_target_closed(client, id, deadline).await
    }

    /// Keep a headful Chromium window alive while the managed inventory is
    /// empty. Serialize create/close with refresh and inventory ownership.
    pub(super) async fn close_target_locked(
        &self,
        client: &Cdp,
        id: &str,
        deadline: Duration,
        retire_for: Option<&str>,
    ) -> Result<()> {
        let (targets, other) = self.read_targets(client).await?;
        if !Self::close_target_admitted(&targets, &other, id, retire_for)? {
            return Ok(());
        }
        let inventory = TargetInventory {
            targets: &targets,
            other_contexts: &other,
        };
        self.preserve_last_window(client, id, deadline, inventory)
            .await?;
        self.close_physical_target(client, id, deadline).await
    }

    pub(super) async fn close_target(
        &self,
        client: &Cdp,
        id: &str,
        deadline: Duration,
    ) -> Result<()> {
        let _inventory = self.0.inventory.lock().await;
        self.close_target_locked(client, id, deadline, None).await
    }

    fn known_replacement(
        targets: &[TargetInfo],
        other: &BTreeSet<String>,
        replacement: &str,
    ) -> bool {
        targets.iter().any(|target| {
            target.target_id == replacement && target.default_page(other) && !target.idle()
        })
    }

    async fn retire_idle_pages(
        &self,
        client: &Cdp,
        replacement: &str,
        targets: &[TargetInfo],
        other: &BTreeSet<String>,
    ) -> Result<()> {
        for target in targets
            .iter()
            .filter(|target| target.default_page(other) && target.idle())
        {
            self.close_target_locked(
                client,
                &target.target_id,
                self.0.settings.timeout,
                Some(replacement),
            )
            .await?;
        }
        Ok(())
    }

    /// Retire the idle window only after a real replacement exists. Recheck
    /// the reserved marker against current inventory before physical closure.
    pub(super) async fn retire_idle_target(&self, client: &Cdp, replacement: &str) -> Result<()> {
        let _inventory = self.0.inventory.lock().await;
        let (targets, other) = self.read_targets(client).await?;
        if !Self::known_replacement(&targets, &other, replacement) {
            return Ok(());
        }
        self.retire_idle_pages(client, replacement, &targets, &other)
            .await
    }

    async fn close_owned_page(&self, id: &str, operator: bool) -> Result<Value> {
        let _lock = self.0.tab_changes.lock().await;
        self.check_page_access(id, operator)?;
        let client = self.ensure().await?;
        let lease = self.0.tabs.close_lease(id)?;
        self.check_page_access(id, operator)?;
        self.close_target(&client, id, self.0.settings.timeout)
            .await?;
        lease.commit()?;
        if let Some(connection) = self.0.sessions.lock().await.remove(id) {
            connection.target_closed();
        }
        Ok(json!({"page_id":id,"closed":true}))
    }

    pub async fn close_page(&self, id: String, operator: bool) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move { owner.close_owned_page(&id, operator).await })
            .await
            .map_err(|_| BrowserError::Worker)?
    }
}
