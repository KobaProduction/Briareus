use super::*;

impl Manager {
    fn project_for_lease(&self, state: &State, id: &str) -> Result<Project> {
        let mut project = state
            .projects
            .get(id)
            .ok_or(Rejected(
                "Register the Server project folder before calling Serena tools",
            ))?
            .clone();
        project.folder = resolve_folder(&self.settings.workspace, &project.folder)?;
        self.validate_unique_folder(state, &project)?;
        Ok(project)
    }

    async fn ensure_process_capacity(&self, state: &mut State) -> Result<()> {
        let limit = self.settings.max_processes;
        if limit == 0 || state.sessions.len() < limit {
            return Ok(());
        }
        let victim = state
            .sessions
            .iter()
            .filter(|(_, s)| s.count() == 0)
            .max_by_key(|(_, s)| s.idle())
            .map(|(key, _)| key.clone())
            .ok_or(Rejected(
                "Serena project process limit reached; all processes are busy",
            ))?;
        self.stop_locked(state, &victim).await
    }

    async fn open_session(&self, state: &mut State, id: &str, project: &Project) -> Result<()> {
        if !state.sessions.contains_key(id) {
            self.ensure_process_capacity(state).await?;
            state
                .sessions
                .insert(id.to_owned(), new_session(project.folder.clone()));
            self.activity.opened(id);
        }
        Ok(())
    }
    async fn lease(&self, id: &str) -> Result<Lease> {
        validate_id(id)?;
        let mut state = self.state.lock().await;
        ensure!(!state.closed, Rejected("Serena is shutting down"));
        let project = self.project_for_lease(&state, id)?;
        self.open_session(&mut state, id, &project).await?;
        let session = state.sessions[id].clone();
        ensure!(
            session.folder == project.folder,
            Rejected("Project folder changed; stop and register it again")
        );
        session.active.fetch_add(1, Ordering::AcqRel);
        self.activity.touch(id);
        Ok(Lease(session, self.activity.clone(), id.into()))
    }

    pub(super) async fn start_provider(&self, project: Option<&Project>) -> Result<Provider> {
        tokio::select! {
            _ = self.shutdown.cancelled() => anyhow::bail!(Rejected("Serena is shutting down")),
            result = Provider::start(&self.settings, project) => result,
        }
    }

    async fn prepare_provider(
        &self,
        session: &Session,
        slot: &mut Option<Provider>,
        id: String,
    ) -> Result<()> {
        ensure!(
            !self.shutdown.is_cancelled(),
            Rejected("Serena is shutting down")
        );
        let instance = health(&self.settings).await?;
        self.retire_stale_provider(session, slot, &instance).await?;
        if slot.is_none() {
            let project = Project {
                project_id: id,
                folder: session.folder.clone(),
            };
            *slot = Some(self.start_provider(Some(&project)).await?);
            self.activity.opened(&project.project_id);
            session.running.store(true, Ordering::Release);
        }
        Ok(())
    }

    async fn retire_stale_provider(
        &self,
        session: &Session,
        slot: &mut Option<Provider>,
        instance: &str,
    ) -> Result<()> {
        if let Some(provider) = slot.as_mut()
            && (!provider.usable() || provider.instance() != instance)
        {
            provider.stop().await?;
            *slot = None;
            session.running.store(false, Ordering::Release);
        }
        Ok(())
    }

    async fn call_owned(
        &self,
        id: String,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult> {
        let lease = self.lease(&id).await?;
        let mut slot = lease.0.provider.lock().await;
        self.prepare_provider(&lease.0, &mut slot, id).await?;
        let provider = slot.as_mut().unwrap();
        let response = tokio::select! {
            _ = self.shutdown.cancelled() => None,
            result = tokio::time::timeout(Duration::from_secs(300), provider.client().call_tool_once(request)) => Some(result),
        };
        match response {
            Some(Ok(Ok(CallToolResponse::Complete(result)))) => Ok(result),
            Some(Ok(Err(ServiceError::McpError(error)))) => Ok(protocol_error_result(error)),
            _ => Ok(interrupted_operation_result(&lease.0, &mut slot).await),
        }
    }

    pub async fn call(
        self: &Arc<Self>,
        id: String,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult> {
        // A caller disconnect must not cause an edit to be replayed or its child
        // to be evicted while the operation may still be executing.
        let manager = self.clone();
        tokio::spawn(async move { manager.call_owned(id, request).await }).await?
    }
}
