use super::*;

impl Browser {
    pub async fn pages(&self) -> Result<Value> {
        let remote = self.0.lifecycle.process_state().await?;
        if !remote.manually_stopped {
            self.ensure().await?;
        }
        let pages = if remote.manually_stopped {
            Vec::new()
        } else {
            self.0.tabs.summaries(&self.0.policy.snapshot()?, false)?
        };
        Ok(json!({"count":pages.len(),"pages":pages}))
    }

    fn compatible_page_slot(slot: &PageSlot, client: &Cdp) -> bool {
        slot.client.same_connection(client)
            && !slot.gone.load(Ordering::Acquire)
            && slot
                .connection
                .get()
                .is_none_or(|connection| connection.matches(client))
    }

    async fn page_slot(&self, client: &Cdp, id: &str) -> Result<Arc<PageSlot>> {
        let mut sessions = self.0.sessions.lock().await;
        if !client.alive() {
            return Err(CdpError::Disconnected.into());
        }
        if let Some(slot) = sessions
            .get(id)
            .filter(|slot| Self::compatible_page_slot(slot, client))
        {
            return Ok(slot.clone());
        }
        let slot = Arc::new(PageSlot::new(client.clone()));
        sessions.insert(id.into(), slot.clone());
        Ok(slot)
    }

    fn cached_page(slot: &PageSlot, client: &Cdp) -> Result<Option<Arc<PageConnection>>> {
        let Some(connection) = slot.connection.get() else {
            return Ok(None);
        };
        if slot.gone.load(Ordering::Acquire) {
            return Err(TabError::Missing.into());
        }
        if !connection.matches(client) {
            return Err(CdpError::Disconnected.into());
        }
        Ok(Some(connection.clone()))
    }

    async fn configure_page_media(&self, connection: &Arc<PageConnection>) -> Result<()> {
        let session = connection.operation().await;
        let scheme = self.0.policy.snapshot()?.color_scheme;
        session
            .call(
                "Emulation.setEmulatedMedia",
                json!({"features":media_features(scheme)}),
            )
            .await?;
        Ok(())
    }

    async fn initialize_page_slot(
        &self,
        slot: &Arc<PageSlot>,
        client: &Cdp,
        id: &str,
    ) -> Result<Arc<PageConnection>> {
        if slot.gone.load(Ordering::Acquire) {
            return Err(TabError::Missing.into());
        }
        let connection =
            PageConnection::attach(client.clone(), id.to_owned(), self.0.settings.timeout).await?;
        self.configure_page_media(&connection).await?;
        if slot.gone.load(Ordering::Acquire) {
            connection.target_closed();
            return Err(TabError::Missing.into());
        }
        Ok(connection)
    }

    async fn complete_page_slot(
        &self,
        slot: Arc<PageSlot>,
        client: Cdp,
        id: String,
    ) -> Result<Arc<PageConnection>> {
        let connection = slot
            .connection
            .get_or_try_init(|| async { self.initialize_page_slot(&slot, &client, &id).await })
            .await?
            .clone();
        if slot.gone.load(Ordering::Acquire) {
            connection.target_closed();
            return Err(TabError::Missing.into());
        }
        if !connection.matches(&client) {
            return Err(CdpError::Disconnected.into());
        }
        Ok(connection)
    }

    pub(super) async fn attach_page(&self, client: &Cdp, id: &str) -> Result<Arc<PageConnection>> {
        let slot = self.page_slot(client, id).await?;
        if let Some(connection) = Self::cached_page(&slot, client)? {
            return Ok(connection);
        }
        // Spawn the initializer so a cancelled waiter cannot abandon its
        // OnceCell or cause a second attachment to the same physical tab.
        let owner = self.clone();
        let client = client.clone();
        let id = id.to_owned();
        tokio::spawn(async move { owner.complete_page_slot(slot, client, id).await })
            .await
            .map_err(|_| BrowserError::Worker)?
    }

    /// The operator has already selected and authorized this target. Avoid
    /// three browser-wide queries and a scan of all renderers per mouse move.
    /// A disconnected command fails normally; never retry a dispatched input.
    pub async fn operator_input_session(&self, page_id: &str) -> Result<(Activity, PageSession)> {
        if let Some(client) = self.0.lifecycle.attached()
            && self.0.tabs.contains(page_id)
        {
            let activity = self.0.tabs.acquire(page_id)?;
            let connection = self.attach_page(&client, page_id).await?;
            let page = connection.operation().await;
            return Ok((activity, page));
        }
        self.page_session(page_id, true).await
    }

    pub async fn page_session(
        &self,
        page_id: &str,
        operator: bool,
    ) -> Result<(Activity, PageSession)> {
        self.check_page_access(page_id, operator)?;
        let client = self.ensure().await?;
        let activity = self.0.tabs.acquire(page_id)?;
        self.check_page_access(page_id, operator)?;
        let connection = self.attach_page(&client, page_id).await?;
        let page = connection.operation().await;
        self.check_page_access(page_id, operator)?;
        Ok((activity, page))
    }
}
