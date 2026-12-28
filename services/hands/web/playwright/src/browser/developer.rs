use super::*;

impl Browser {
    pub async fn set_theme(&self, scheme: ColorScheme) -> Result<Value> {
        self.0.policy.update(|p| p.color_scheme = scheme)?;
        self.ensure().await?;
        let policy = self.0.policy.snapshot()?;
        let items = self.0.tabs.summaries(&policy, true)?;
        let mut updated = 0;
        for item in items {
            let id = item["page_id"].as_str().ok_or(BrowserError::Protocol)?;
            let (_activity, page) = self.page_session(id, true).await?;
            let features = media_features(scheme);
            page.call("Emulation.setEmulatedMedia", json!({"features":features}))
                .await?;
            drop(page);
            updated += 1;
        }
        let mut result = self.status().await?;
        result["updated_pages"] = json!(updated);
        result["native_ui_restart_required"] = json!(true);
        Ok(result)
    }

    pub async fn restart(&self) -> Result<Value> {
        self.stop_downloads().await;
        let owner = self.clone();
        self.0
            .lifecycle
            .restart(move || {
                launch::write_manifest(
                    &owner.0.settings.profile_dir,
                    &owner.0.policy,
                    &owner.0.extensions,
                )
                .map_err(|_| ControlError::Prepare)?;
                Ok(())
            })
            .await?;
        self.ensure().await?;
        self.status().await
    }

    pub async fn hard_stop(&self) -> Result<Value> {
        self.stop_downloads().await;
        self.0.lifecycle.hard_stop().await?;
        Ok(json!({"stopped":true,"profile_preserved":true}))
    }

    fn developer_sync_result(state: &mut DeveloperState, result: Result<usize>) {
        match result {
            Ok(count) => {
                state.count = count;
                state.error.clear();
            }
            Err(_) => {
                state.error = "Chromium developer-mode synchronization failed".into();
            }
        }
    }

    pub(super) async fn initialize_developer(&self, client: &Cdp) {
        let mut state = self.0.developer.lock().await;
        if state
            .connection
            .as_ref()
            .is_some_and(|attached| attached.same_connection(client))
        {
            return;
        }
        state.connection = Some(client.clone());
        let enabled = match self.0.policy.snapshot() {
            Ok(policy) => policy.developer_access_enabled,
            Err(_) => {
                state.error = "Chromium developer-mode policy unavailable".into();
                return;
            }
        };
        Self::developer_sync_result(&mut state, self.sync_developer(client, enabled).await);
    }

    async fn extension_sync_target(
        &self,
        client: &Cdp,
        deadline: Duration,
    ) -> Result<(String, bool)> {
        if let Some(id) = self.0.tabs.reusable("chrome://extensions/")? {
            return Ok((id, false));
        }
        let _reserved = self.0.tabs.reserve(&self.0.policy.snapshot()?.tab_policy)?;
        let result = client
            .call(
                "Target.createTarget",
                json!({"url":"about:blank"}),
                deadline,
            )
            .await?;
        let id = result["targetId"]
            .as_str()
            .ok_or(BrowserError::Protocol)?
            .to_owned();
        Ok((id, true))
    }

    fn eligible_extension_count(result: Value) -> Result<usize> {
        let extensions = result["extensions"]
            .as_array()
            .ok_or(BrowserError::DeveloperSync)?;
        if extensions.iter().any(|extension| extension["ok"] != true) {
            return Err(BrowserError::DeveloperSync);
        }
        let ids = result["eligibleExtensionIds"]
            .as_array()
            .ok_or(BrowserError::DeveloperSync)?;
        Ok(ids.len())
    }

    async fn developer_sync_page(connection: &Arc<PageConnection>, enabled: bool) -> Result<usize> {
        let mut page = connection.operation().await;
        page.navigate("chrome://extensions/").await?;
        let result = page
            .evaluate_with(
                include_str!("../scripts/developer_sync.js"),
                &json!({"enabled":enabled,"extensionIds":null,"updateProfileMode":true}),
            )
            .await?;
        Self::eligible_extension_count(result)
    }

    async fn run_developer_sync(
        connection: &Result<Arc<PageConnection>>,
        enabled: bool,
        deadline: Duration,
    ) -> Result<usize> {
        match connection {
            Ok(connection) => {
                tokio::time::timeout(deadline, Self::developer_sync_page(connection, enabled))
                    .await
                    .unwrap_or(Err(BrowserError::DeveloperSync))
            }
            Err(_) => Err(BrowserError::DeveloperSync),
        }
    }

    async fn cleanup_developer_sync(
        &self,
        client: &Cdp,
        attempt: DeveloperSyncAttempt,
        deadline: Duration,
    ) -> Result<()> {
        if attempt.created {
            self.close_target(client, &attempt.id, deadline).await?;
            if let Ok(connection) = &attempt.connection {
                connection.target_closed();
            }
        }
        // Release the transient page attachment before re-reading inventory.
        drop(attempt);
        self.refresh(client).await
    }

    pub(super) async fn sync_developer(&self, client: &Cdp, enabled: bool) -> Result<usize> {
        // Own one transient extension tab; never recurse through ensure().
        let deadline = self.0.settings.developer_sync_timeout;
        let (id, created) = self.extension_sync_target(client, deadline).await?;
        let connection = PageConnection::attach(client.clone(), id.clone(), deadline)
            .await
            .map_err(BrowserError::from);
        let outcome = Self::run_developer_sync(&connection, enabled, deadline).await;
        let attempt = DeveloperSyncAttempt {
            id,
            created,
            connection,
        };
        self.cleanup_developer_sync(client, attempt, deadline)
            .await?;
        outcome
    }
}
