use super::*;

impl Browser {
    pub async fn summary(&self, page_id: &str, operator: bool) -> Result<Value> {
        self.ensure().await?;
        Ok(self
            .0
            .tabs
            .summary(page_id, &self.0.policy.snapshot()?, operator)?)
    }

    /// Create a tab in the default persistent context. No incognito or extra
    /// browser instance is created. The reservation spans the CDP request.
    pub async fn new_target(&self, url: &str, operator: bool) -> Result<(String, bool)> {
        self.create_target(url, operator, None).await
    }

    fn reuse_created_target(
        &self,
        url: &str,
        policy: &Policy,
        operator: bool,
        restore_access: Option<bool>,
    ) -> Result<Option<(String, bool)>> {
        if restore_access.is_some() {
            return Ok(None);
        }
        let Some(id) = self.0.tabs.reusable(url)? else {
            return Ok(None);
        };
        if !operator {
            policy.require_agent(&id)?;
        }
        Ok(Some((id, true)))
    }

    async fn issue_target(&self, client: &Cdp, url: &str) -> Result<(String, bool)> {
        let native = matches!(url, "chrome://newtab" | "chrome://newtab/");
        let target_url = if native {
            "chrome://newtab/"
        } else {
            "about:blank"
        };
        let result = client
            .call(
                "Target.createTarget",
                json!({"url":target_url}),
                self.0.settings.timeout,
            )
            .await?;
        let id = result["targetId"]
            .as_str()
            .ok_or(BrowserError::Protocol)?
            .to_owned();
        Ok((id, native))
    }

    async fn preserve_restored_access(
        &self,
        client: &Cdp,
        id: &str,
        restore_access: Option<bool>,
    ) -> Result<()> {
        if restore_access != Some(false) {
            return Ok(());
        }
        if let Err(error) = self.0.policy.update(|policy| {
            policy.blocked_target_ids.insert(id.to_owned());
        }) {
            let _ = self
                .close_target_locked(client, id, self.0.settings.timeout, None)
                .await;
            return Err(error.into());
        }
        Ok(())
    }

    async fn confirm_new_target(
        &self,
        client: &Cdp,
        id: &str,
        policy: &Policy,
        operator: bool,
    ) -> Result<()> {
        if let Err(error) = self.refresh(client).await {
            let _ = self.close_target(client, id, self.0.settings.timeout).await;
            return Err(error);
        }
        if let Err(error) = self.0.tabs.summary(id, policy, operator) {
            let _ = self.close_target(client, id, self.0.settings.timeout).await;
            return Err(error.into());
        }
        // A confirmed new tab must not become a failed creation merely
        // because retiring the inert internal page could not complete.
        if let Err(error) = self.retire_idle_target(client, id).await {
            eprintln!("Chromium idle page retirement failed: {error}");
        }
        Ok(())
    }

    async fn creation_context(&self, operator: bool) -> Result<(Cdp, Policy)> {
        if !operator {
            self.0.policy.snapshot()?.require_agent("")?;
        }
        let client = self.ensure().await?;
        let policy = self.0.policy.snapshot()?;
        if !operator {
            policy.require_agent("")?;
        }
        Ok((client, policy))
    }

    pub(super) async fn create_target(
        &self,
        url: &str,
        operator: bool,
        restore_access: Option<bool>,
    ) -> Result<(String, bool)> {
        let _lock = self.0.tab_changes.lock().await;
        let (client, policy) = self.creation_context(operator).await?;
        if let Some(reused) = self.reuse_created_target(url, &policy, operator, restore_access)? {
            return Ok(reused);
        }
        let _reserved = self.0.tabs.reserve(&policy.tab_policy)?;
        let inventory = self.0.inventory.lock().await;
        let (id, native) = self.issue_target(&client, url).await?;
        self.preserve_restored_access(&client, &id, restore_access)
            .await?;
        drop(inventory);
        self.confirm_new_target(&client, &id, &policy, operator)
            .await?;
        Ok((id, native))
    }

    async fn agent_open_result(&self, id: &str, url: &str, reused: bool) -> Result<Value> {
        let (_activity, mut page) = self.page_session(id, false).await?;
        if reused {
            page.call("Page.bringToFront", json!({})).await?;
            drop(page);
            return self.summary(id, false).await;
        }
        let status = page.navigate(url).await?;
        drop(page);
        let mut result = self.summary(id, false).await?;
        result["http_status"] = json!(status);
        Ok(result)
    }

    async fn open_owned(&self, raw_url: &str, requested_id: &str) -> Result<Value> {
        let url = navigation_url(raw_url)?;
        self.0.policy.snapshot()?.require_agent(requested_id)?;
        let _global = self.0.tabs.acquire("")?;
        let (id, reused) = if requested_id.is_empty() {
            self.new_target(&url, false).await?
        } else {
            (requested_id.to_owned(), false)
        };
        self.agent_open_result(&id, &url, reused).await
    }

    pub async fn open(&self, url: String, page_id: String) -> Result<Value> {
        let owner = self.clone();
        tokio::spawn(async move { owner.open_owned(&url, &page_id).await })
            .await
            .map_err(|_| BrowserError::Worker)?
    }
}
