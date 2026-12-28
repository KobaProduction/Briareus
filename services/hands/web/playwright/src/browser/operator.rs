use super::*;

impl Browser {
    pub async fn operator_acquire(&self) -> Result<String> {
        let _lock = self.0.operator_changes.lock().await;
        let remote = self.0.lifecycle.process_state().await?;
        if !remote.manually_stopped {
            self.ensure().await?;
            // Connecting an operator must not create a new tab in an
            // intentionally empty browser. The New Tab command does that.
        }
        let token = uuid::Uuid::new_v4().simple().to_string();
        self.0.tabs.operator_acquire(&token)?;
        Ok(token)
    }

    pub fn operator_release(&self, token: &str) {
        if let Ok(id) = self.0.tabs.selected(token) {
            self.0.tabs.touch(&id);
        }
        self.0.tabs.operator_release(token);
    }

    fn operator_view(
        &self,
        remote: BrowserControlState,
        items: Vec<Value>,
        selected: String,
        policy: Policy,
    ) -> Result<Value> {
        let (viewport, viewport_revision) = self.0.tabs.viewport_state(&selected);
        let (width, height) = viewport.unwrap_or((launch::VIEWPORT_WIDTH, launch::VIEWPORT_HEIGHT));
        Ok(json!({
            "control":"shared",
            "running":!remote.manually_stopped&&self.0.lifecycle.attached().is_some(),
            "manually_stopped":remote.manually_stopped,
            "selected_page_id":selected,"pages":items,"page_count":items.len(),
            "operator_count":self.0.tabs.operator_count()?,
            "agent_access_enabled":policy.agent_access_enabled,
            "developer_access_enabled":policy.developer_access_enabled,
            "developer_access_effective":policy.agent_access_enabled&&policy.developer_access_enabled,
            "developer_backend":"cdp",
            "can_reopen_closed_tab":self.0.tabs.last_closed()?.is_some(),
            "capabilities":{"set_viewport":true,"set_theme":true,"remote_devtools":true,"correlated_restore":true,"correlated_selection":true,"connection_info":true,"correlated_refresh":true,"session_controls":true},
            "color_scheme":policy.color_scheme,
            "viewport":{"width":width,"height":height},"viewport_revision":viewport_revision,
            "screen":{"width":launch::SCREEN_WIDTH,"height":launch::SCREEN_HEIGHT}
        }))
    }

    pub async fn operator_state(&self, token: &str) -> Result<Value> {
        self.0.tabs.selected(token)?;
        let remote = self.0.lifecycle.process_state().await?;
        let items = if remote.manually_stopped {
            Vec::new()
        } else {
            self.ensure().await?;
            self.0.tabs.summaries(&self.0.policy.snapshot()?, true)?
        };
        let selected = if remote.manually_stopped {
            String::new()
        } else {
            self.0.tabs.operator_reselect(token)?
        };
        self.operator_view(remote, items, selected, self.0.policy.snapshot()?)
    }

    pub async fn operator_select(&self, token: &str, id: &str) -> Result<()> {
        self.0.tabs.selected(token)?;
        if self.0.lifecycle.attached().is_none() || !self.0.tabs.contains(id) {
            self.ensure().await?;
        }
        self.0.tabs.touch(&self.0.tabs.selected(token)?);
        self.0.tabs.operator_select(token, id)?;
        self.0.tabs.touch(id);
        Ok(())
    }

    async fn operator_navigate(
        &self,
        token: &str,
        id: &str,
        url: &str,
        reused: bool,
    ) -> Result<Value> {
        let (_activity, mut page) = self.page_session(id, true).await?;
        let status = if reused {
            page.call("Page.bringToFront", json!({})).await?;
            None
        } else {
            page.navigate(url).await?
        };
        drop(page);
        self.0.tabs.operator_select(token, id)?;
        let mut result = self.summary(id, true).await?;
        result["http_status"] = json!(status);
        Ok(result)
    }

    pub async fn operator_open(
        &self,
        token: &str,
        url: &str,
        page_id: Option<&str>,
    ) -> Result<Value> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let url = navigation_url(if url.trim().is_empty() {
            "chrome://newtab/"
        } else {
            url
        })?;
        let (id, reused) = match page_id {
            Some(id) => (id.into(), false),
            None => self.new_target(&url, true).await?,
        };
        self.operator_navigate(token, &id, &url, reused).await
    }

    pub async fn operator_close(&self, token: &str, id: &str) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let page = self.summary(id, true).await?;
        let item = ClosedTab {
            url: page["url"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("about:blank")
                .into(),
            label: page["label"].as_str().unwrap_or("").into(),
            agent_access: page["page_agent_access"].as_bool().unwrap_or(false),
        };
        self.close_page(id.into(), true).await?;
        if !item.url.starts_with("devtools://") {
            self.0.tabs.record_closed(item)?;
        }
        Ok(())
    }

    async fn finalize_closed_tab(
        &self,
        token: &str,
        item: &ClosedTab,
        target: &RestoredTarget,
    ) -> Result<Value> {
        self.0.tabs.label(&target.id, &item.label)?;
        // Access was persisted before the replacement target was published.
        if !target.native && target.url != "about:blank" {
            let (_activity, mut page) = self.page_session(&target.id, true).await?;
            page.navigate(&target.url).await?;
        }
        let mut result = self.summary(&target.id, true).await?;
        self.0.tabs.operator_select(token, &target.id)?;
        if !self.0.tabs.consume_closed(item)? {
            return Err(BrowserError::Protocol);
        }
        result["reopened"] = json!(true);
        Ok(result)
    }

    async fn restore_target(&self, item: &ClosedTab) -> Result<RestoredTarget> {
        let (url, native) = restore_closed_url(item)?;
        let target_url = if native { "chrome://newtab/" } else { "" };
        let (id, ready) = self
            .create_target(target_url, true, Some(item.agent_access))
            .await?;
        if ready != native {
            return Err(BrowserError::Protocol);
        }
        Ok(RestoredTarget { id, url, native })
    }

    pub async fn operator_reopen(&self, token: &str) -> Result<Value> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let item = self
            .0
            .tabs
            .last_closed()?
            .ok_or(BrowserError::NoClosedTab)?;
        let target = self.restore_target(&item).await?;
        let result = self.finalize_closed_tab(token, &item, &target).await;
        if result.is_err() {
            let _ = self.close_page(target.id, true).await;
        }
        result
    }

    pub async fn operator_access(
        &self,
        token: &str,
        page: Option<&str>,
        allowed: bool,
    ) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        if let Some(id) = page {
            self.ensure().await?;
            if !self.0.tabs.contains(id) {
                return Err(TabError::Missing.into());
            }
            self.0.policy.update(|p| {
                if allowed {
                    p.blocked_target_ids.remove(id);
                } else {
                    p.blocked_target_ids.insert(id.into());
                }
            })?;
        } else {
            self.0.policy.update(|p| p.agent_access_enabled = allowed)?;
        }
        Ok(())
    }

    async fn save_developer_setting(
        &self,
        client: &Cdp,
        change: DeveloperAccessChange,
        count: usize,
    ) -> Result<()> {
        if let Err(error) = self
            .0
            .policy
            .update(|policy| policy.developer_access_enabled = change.allowed)
        {
            let _ = self.sync_developer(client, change.previous).await;
            return Err(error.into());
        }
        let mut state = self.0.developer.lock().await;
        state.count = count;
        state.error.clear();
        Ok(())
    }

    async fn failed_developer_setting(
        &self,
        client: &Cdp,
        previous: bool,
        error: BrowserError,
    ) -> Result<()> {
        let _ = self.sync_developer(client, previous).await;
        self.0.developer.lock().await.error =
            "Chromium developer-mode synchronization failed".into();
        Err(error)
    }

    async fn apply_developer_transition(
        &self,
        client: &Cdp,
        change: DeveloperAccessChange,
    ) -> Result<()> {
        match self.sync_developer(client, change.allowed).await {
            Ok(count) => self.save_developer_setting(client, change, count).await,
            Err(error) => {
                self.failed_developer_setting(client, change.previous, error)
                    .await
            }
        }
    }

    pub async fn operator_developer(&self, token: &str, allowed: bool) -> Result<()> {
        let _lock = self.0.operator_changes.lock().await;
        self.0.tabs.selected(token)?;
        let client = self.ensure().await?;
        let previous = self.0.policy.snapshot()?.developer_access_enabled;
        if previous == allowed {
            return Ok(());
        }
        self.apply_developer_transition(&client, DeveloperAccessChange { previous, allowed })
            .await
    }
}
