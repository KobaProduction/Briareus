use super::*;

impl ProjectPool {
    pub(super) fn require_worker_enabled(worker: &Worker) -> Result<(), EngineError> {
        if !worker.enabled.load(Ordering::Acquire) {
            return Err(EngineError::CallerRejected(
                "Project worker is disabled".into(),
            ));
        }
        Ok(())
    }

    async fn existing_project(&self, id: &str, index: usize) -> Result<Value, EngineError> {
        let worker = &self.workers[index];
        Self::require_worker_enabled(worker)?;
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Project is busy".into()))?;
        if let Err(error) = worker.engine.ensure_worker_ready() {
            *state = Slot::Uncertain;
            return Err(error);
        }
        if let Slot::Active(project) = &*state {
            touch_worker(worker);
            self.activity.touch(id);
            return Ok(session_receipt(id, index, project));
        }
        Err(EngineError::Rejected(
            "Project worker outcome is uncertain; recover explicitly".into(),
        ))
    }

    async fn require_no_open_project(
        candidate: &OpenCandidate<'_>,
        state: &mut Slot,
    ) -> Result<(), EngineError> {
        let info = Self::checked_read(
            candidate.worker,
            state,
            "/get_project_info",
            &BTreeMap::new(),
        )
        .await?;
        if info.get("has_project") != Some(&Value::Bool(false)) {
            *state = Slot::Uncertain;
            return Err(EngineError::Rejected(
                "An engine worker has an unknown session".into(),
            ));
        }
        Ok(())
    }

    async fn reserve_open(&self, candidate: &OpenCandidate<'_>) {
        let mut routes = self.routes.lock().await;
        candidate.worker.rebind();
        routes
            .assignments
            .insert(candidate.id.into(), candidate.index);
        routes
            .records
            .insert(candidate.id.into(), candidate.project.clone());
    }

    async fn rejected_open(
        &self,
        candidate: &OpenCandidate<'_>,
        state: &mut Slot,
        error: EngineError,
    ) -> Result<Value, EngineError> {
        if matches!(error, EngineError::Queue(_)) || Self::native_idle(candidate.worker).await? {
            self.routes.lock().await.assignments.remove(candidate.id);
            *state = Slot::Idle;
        }
        Err(error)
    }

    async fn dispatch_open(
        &self,
        candidate: &OpenCandidate<'_>,
        state: &mut Slot,
    ) -> Result<Value, EngineError> {
        let body = Arguments::from_iter([("path".into(), json!(candidate.project.path))]);
        match Self::management_post(candidate.worker, "/open_project", &body).await {
            Err(
                error @ (EngineError::Rejected(_)
                | EngineError::CallerRejected(_)
                | EngineError::Queue(_)),
            ) => self.rejected_open(candidate, state, error).await,
            result => result,
        }
    }

    async fn confirm_open(
        candidate: &OpenCandidate<'_>,
        opened: &Value,
    ) -> Result<(), EngineError> {
        if !confirmed_open_result(opened, &candidate.project) {
            return Err(EngineError::OutcomeUnknown);
        }
        let info = candidate
            .worker
            .engine
            .request(NativeCall {
                method: Method::GET,
                path: "/get_project_info",
                query: &BTreeMap::new(),
                body: None,
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await?;
        if !confirmed_open_session(&info, &candidate.project) {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    async fn open_candidate(
        &self,
        candidate: OpenCandidate<'_>,
        state: &mut Slot,
    ) -> Result<Value, EngineError> {
        Self::require_no_open_project(&candidate, state).await?;
        *state = Slot::Uncertain;
        self.reserve_open(&candidate).await;
        let opened = self.dispatch_open(&candidate, state).await?;
        Self::confirm_open(&candidate, &opened).await?;
        *state = Slot::Active(candidate.project.clone());
        touch_worker(candidate.worker);
        self.activity.opened(candidate.id);
        Ok(session_receipt(
            candidate.id,
            candidate.index,
            &candidate.project,
        ))
    }

    fn worker_can_open(worker: &Worker, state: &Slot) -> bool {
        matches!(state, Slot::Idle | Slot::IdleUnavailable)
            && worker.enabled.load(Ordering::Acquire)
    }

    async fn inventory_open_target(
        &self,
        id: &str,
        index: usize,
        state: &mut Slot,
    ) -> Option<Project> {
        let projects = self.inventory(index, state, "").await.ok()?;
        projects
            .into_iter()
            .find(|project| project.id().is_ok_and(|value| value == id))
    }

    async fn open_on_worker(
        &self,
        id: &str,
        index: usize,
        worker: &Worker,
    ) -> Option<Result<Value, EngineError>> {
        let Ok(mut state) = worker.state.try_lock() else {
            return None;
        };
        if !Self::worker_can_open(worker, &state) {
            return None;
        }
        let project = self.inventory_open_target(id, index, &mut state).await?;
        let candidate = OpenCandidate {
            id,
            index,
            worker,
            project,
        };
        Some(self.open_candidate(candidate, &mut state).await)
    }

    pub async fn open_project(&self, id: &str) -> Result<Value, EngineError> {
        let _allocation = self
            .allocation
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Project routing is busy".into()))?;
        let existing = self.routes.lock().await.assignments.get(id).copied();
        if let Some(index) = existing {
            return self.existing_project(id, index).await;
        }
        self.check_project_limit().await?;
        for (index, worker) in self.workers.iter().enumerate() {
            if let Some(result) = self.open_on_worker(id, index, worker).await {
                return result;
            }
        }
        Err(EngineError::Rejected(
            "No idle eligible worker could open this project; call list_projects and inspect workers[].error_code, recovery_required, and pending_operation. Do not retry an unresolved native operation.".into(),
        ))
    }
}
