use super::*;

impl Browser {
    pub(super) async fn read_targets(
        &self,
        client: &Cdp,
    ) -> Result<(Vec<TargetInfo>, BTreeSet<String>)> {
        let contexts = client
            .call(
                "Target.getBrowserContexts",
                json!({}),
                self.0.settings.timeout,
            )
            .await?;
        let other: BTreeSet<String> = serde_json::from_value(contexts["browserContextIds"].clone())
            .map_err(|_| BrowserError::Protocol)?;
        let result = client
            .call("Target.getTargets", json!({}), self.0.settings.timeout)
            .await?;
        let targets: Vec<TargetInfo> = serde_json::from_value(result["targetInfos"].clone())
            .map_err(|_| BrowserError::Protocol)?;
        Ok((targets, other))
    }

    pub(super) async fn refresh(&self, client: &Cdp) -> Result<()> {
        let _lock = self.0.inventory.lock().await;
        let (targets, other) = self.read_targets(client).await?;
        self.apply_inventory(client, targets, &other).await
    }

    pub(super) async fn apply_inventory(
        &self,
        client: &Cdp,
        targets: Vec<TargetInfo>,
        other: &BTreeSet<String>,
    ) -> Result<()> {
        if !client.alive() {
            return Err(CdpError::Disconnected.into());
        }
        self.0.tabs.refresh(targets, other)?;
        self.0.sessions.lock().await.retain(|id, connection| {
            if !self.0.tabs.contains(id) {
                connection.target_closed();
                false
            } else {
                connection.client.same_connection(client)
            }
        });
        Ok(())
    }

    pub async fn ensure(&self) -> Result<Cdp> {
        let client = self.0.lifecycle.ensure().await?;
        self.refresh(&client).await?;
        self.ensure_downloads(&client).await?;
        self.initialize_developer(&client).await;
        Ok(client)
    }

    async fn ensure_downloads(&self, client: &Cdp) -> Result<Downloads> {
        let mut current = self.0.downloads.lock().await;
        if let Some(worker) = current
            .as_ref()
            .filter(|w| w.client.same_connection(client) && !w.task.is_finished())
        {
            return Ok(worker.store.clone());
        }
        if let Some(worker) = current.take() {
            worker.stop().await;
        }
        let store = Downloads::new(self.0.workspace.clone(), &self.0.settings.transfer_dir)?;
        let worker = store.start(client.clone(), self.0.settings.timeout).await?;
        let result = worker.store.clone();
        *current = Some(worker);
        Ok(result)
    }

    pub(super) async fn stop_downloads(&self) {
        if let Some(worker) = self.0.downloads.lock().await.take() {
            worker.stop().await;
        }
    }

    pub async fn diagnostics(&self) -> Result<Value> {
        let remote = self.0.lifecycle.process_state().await?;
        Ok(
            json!({"cdp_url":self.0.settings.cdp_url,"process_running":remote.running,"manually_stopped":remote.manually_stopped,"profile_dir":self.0.settings.profile_dir}),
        )
    }

    fn merge_status(result: &mut Value, fields: Value) {
        result
            .as_object_mut()
            .expect("fixed browser status map")
            .extend(
                fields
                    .as_object()
                    .expect("fixed browser details map")
                    .clone(),
            );
    }

    async fn attached_browser_usable(&self, reachable: bool) -> Result<bool> {
        if reachable && let Some(client) = self.0.lifecycle.attached() {
            let usable = client
                .call("Browser.getVersion", json!({}), Duration::from_secs(2))
                .await
                .is_ok();
            if usable {
                self.refresh(&client).await?;
            }
            return Ok(usable);
        }
        Ok(false)
    }

    fn process_status(remote: BrowserControlState, transport: PassiveConnectivity) -> Value {
        let PassiveConnectivity { reachable, usable } = transport;
        json!({
            "running":remote.running && reachable && usable,
            "process_running":remote.running,"manually_stopped":remote.manually_stopped,
            "cdp_reachable":reachable,"context_usable":usable,
            "developer_backend":"cdp","developer_backend_connected":reachable,
            "headless":false,"browser":"chromium",
            "capabilities":{"set_viewport":true,"set_theme":true,"remote_devtools":true}
        })
    }

    fn configured_status(&self, policy: &Policy) -> Value {
        json!({
            "agent_access_enabled":policy.agent_access_enabled,
            "developer_access_enabled":policy.developer_access_enabled,
            "developer_access_effective":policy.agent_access_enabled&&policy.developer_access_enabled,
            "color_scheme":policy.color_scheme,
            "locale":launch::LOCALE,"accept_language":launch::ACCEPT_LANGUAGE,
            "display":launch::DISPLAY,"xvfb_enabled":true,"timezone":self.0.settings.timezone,
            "posix_locale":launch::POSIX_LOCALE,
            "chromium_args":launch::chromium_args(std::path::Path::new("/dev/dri")),
            "executable_path":self.0.settings.executable_path,
            "profile_dir":self.0.settings.profile_dir,
            "tab_policy":policy.tab_policy
        })
    }

    async fn observed_status(&self, pages: Vec<Value>, usable: bool) -> Result<Value> {
        let observed = if usable {
            self.observed_runtime(&pages).await
        } else {
            json!({})
        };
        let (managed_count, sync_error) = {
            let state = self.0.developer.lock().await;
            (state.count, state.error.clone())
        };
        Ok(json!({
            "dev_extensions":self.0.extensions.items()?,
            "managed_user_scripts_extension_count":managed_count,
            "user_scripts_follow_developer_access":true,
            "user_scripts_sync_error":sync_error,"observed":observed,
            "page_count":pages.len(),"pages":pages
        }))
    }

    fn passive_pages(&self, usable: bool, policy: &Policy) -> Result<Vec<Value>> {
        if usable {
            return Ok(self.0.tabs.summaries(policy, false)?);
        }
        Ok(Vec::new())
    }

    /// Passive status: discovery reachability is checked, but no new CDP
    /// connection is opened and Chromium is never started.
    pub async fn status(&self) -> Result<Value> {
        let remote = self.0.lifecycle.process_state().await?;
        let reachable = remote.running
            && self
                .0
                .settings
                .endpoint
                .reachable(Duration::from_secs(2))
                .await;
        let usable = self.attached_browser_usable(reachable).await?;
        let policy = self.0.policy.snapshot()?;
        let pages = self.passive_pages(usable, &policy)?;
        let mut result = Self::process_status(remote, PassiveConnectivity { reachable, usable });
        Self::merge_status(&mut result, self.configured_status(&policy));
        Self::merge_status(&mut result, self.observed_status(pages, usable).await?);
        Ok(result)
    }

    async fn observed_connection(&self, pages: &[Value]) -> Option<Arc<PageConnection>> {
        let id = pages
            .iter()
            .find(|page| page["agent_access"] == true)
            .and_then(|page| page["page_id"].as_str())?;
        self.0
            .sessions
            .lock()
            .await
            .get(id)
            .and_then(|slot| slot.connection.get())
            .cloned()
    }

    async fn observed_runtime(&self, pages: &[Value]) -> Value {
        let Some(connection) = self.observed_connection(pages).await else {
            return json!({});
        };
        tokio::time::timeout(Duration::from_secs(3), async {
            let page = connection.operation().await;
            page.evaluate(include_str!("../scripts/observed.js")).await
        })
        .await
        .ok()
        .and_then(|result| result.ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
    }
}
