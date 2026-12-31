use super::*;

#[derive(Clone, Copy)]
pub(super) enum StorageAccess {
    Exclusive,
    Rename,
}

impl Worker {
    fn storage_slot(
        &self,
        access: StorageAccess,
    ) -> Result<Option<tokio::sync::MutexGuard<'_, Slot>>, EngineError> {
        match self.state.try_lock() {
            Ok(slot) => Ok(Some(slot)),
            // Rename has already excluded both paths from active assignments.
            // The lifecycle gate excludes restore and all other path changes.
            Err(_)
                if matches!(access, StorageAccess::Rename)
                    && self.project_leased.load(Ordering::Acquire) =>
            {
                Ok(None)
            }
            Err(_) => Err(EngineError::CallerRejected("Worker pool is busy".into())),
        }
    }
}

impl ProjectPool {
    pub(super) async fn prepare_storage(&self, access: StorageAccess) -> Result<(), EngineError> {
        for (index, worker) in self.workers.iter().enumerate() {
            let Some(mut state) = worker.storage_slot(access)? else {
                continue;
            };
            if worker.engine.has_worker_fence()
                && matches!(*state, Slot::Idle | Slot::IdleUnavailable)
                && worker.enabled.load(Ordering::Acquire)
            {
                self.inventory(index, &mut state, "").await?;
            }
        }
        self.require_quiescent(access)
    }

    fn require_quiescent(&self, access: StorageAccess) -> Result<(), EngineError> {
        // A cancelled create/restore may still change storage. Never execute
        // another destructive lifecycle operation while any slot is uncertain.
        for worker in self.workers.iter() {
            let Some(slot) = worker.storage_slot(access)? else {
                continue;
            };
            if matches!(*slot, Slot::Uncertain | Slot::IdleUnavailable) {
                return Err(EngineError::Rejected(
                    "Recover uncertain worker before changing project storage".into(),
                ));
            }
        }
        Ok(())
    }

    pub(super) async fn management_post(
        worker: &Worker,
        path: &str,
        body: &Arguments,
    ) -> Result<Value, EngineError> {
        worker
            .engine
            .request(NativeCall {
                method: Method::POST,
                path,
                query: &BTreeMap::new(),
                body: Some(body),
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await
    }
    fn close_response(
        response: Result<Value, EngineError>,
        state: &mut Slot,
        previous: Slot,
    ) -> Result<Value, EngineError> {
        match response {
            Err(EngineError::Rejected(message))
                if message.starts_with("Project remains open: program save failed") =>
            {
                // The provider refused to close before releasing the project.
                // Keep the assignment, without forwarding a potentially huge receipt.
                *state = previous;
                Err(EngineError::Rejected(
                    "Native save did not succeed; project remains open".into(),
                ))
            }
            Err(error @ EngineError::Queue(_)) => {
                *state = previous;
                Err(error)
            }
            other => other,
        }
    }

    async fn confirmed_native_close(worker: &Worker, state: &mut Slot) -> Result<(), EngineError> {
        let previous = std::mem::replace(state, Slot::Uncertain);
        let response = Self::management_post(worker, "/close_project", &Arguments::new()).await;
        let result = Self::close_response(response, state, previous)?;
        if result.get("success") != Some(&Value::Bool(true)) || !Self::native_idle(worker).await? {
            return Err(EngineError::OutcomeUnknown);
        }
        Ok(())
    }

    pub(super) async fn close_locked(
        &self,
        index: usize,
        state: &mut Slot,
        id: &str,
    ) -> Result<Value, EngineError> {
        if !confirmed_lease_close(state, id) {
            return Err(EngineError::Rejected(
                "Project worker outcome is uncertain; recover explicitly".into(),
            ));
        }
        if self.workers[index].queued.load(Ordering::Acquire) > 0 {
            return Err(EngineError::CallerRejected("Project is busy".into()));
        }
        self.flush_pending(index, state, id).await?;
        Self::confirmed_native_close(&self.workers[index], state).await?;
        self.routes.lock().await.assignments.remove(id);
        self.workers[index].rebind();
        self.workers[index].engine.bind_project(None);
        self.forget_project(id);
        *state = Slot::Idle;
        Ok(json!({"project_id":id,"released":true,"closed":true}))
    }

    pub async fn close_project(&self, id: &str) -> Result<Value, EngineError> {
        let _allocation = self.lifecycle()?;
        let existing = self.routes.lock().await.assignments.get(id).copied();
        let Some(index) = existing else {
            return Ok(json!({"project_id":id,"released":false,"reason":"not_active"}));
        };
        let mut state = self.workers[index]
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Project is busy".into()))?;
        self.close_locked(index, &mut state, id).await
    }

    fn require_recoverable_worker(state: &Slot) -> Result<(), EngineError> {
        if matches!(state, Slot::Uncertain | Slot::IdleUnavailable) {
            return Err(EngineError::Rejected(
                "Worker requires explicit recovery".into(),
            ));
        }
        Ok(())
    }

    async fn close_when_disabling(
        &self,
        index: usize,
        state: &mut Slot,
        policy: WorkerPolicy,
    ) -> Result<(), EngineError> {
        if !policy.enabled
            && let Slot::Active(project) = state
        {
            let id = project.id()?;
            if policy.close {
                self.close_locked(index, state, &id).await?;
            } else {
                self.flush_pending(index, state, &id).await?;
            }
        }
        Ok(())
    }

    fn update_worker_activity(
        &self,
        worker: &Worker,
        state: &Slot,
        policy: WorkerPolicy,
    ) -> Result<(), EngineError> {
        let enabled_before = worker.enabled.swap(policy.enabled, Ordering::AcqRel);
        if policy.enabled
            && !enabled_before
            && let Slot::Active(project) = state
        {
            let elapsed = worker.idle_elapsed();
            self.activity.touch_at(
                &project.id()?,
                briareus_scheduler::now() - elapsed.as_millis() as i64,
            );
        }
        Ok(())
    }
    pub async fn set_worker_enabled(
        &self,
        index: usize,
        policy: WorkerPolicy,
    ) -> Result<Value, EngineError> {
        let _allocation = self.lifecycle()?;
        let worker = self
            .workers
            .get(index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let mut state = worker
            .state
            .try_lock()
            .map_err(|_| EngineError::CallerRejected("Worker is busy".into()))?;
        Self::require_recoverable_worker(&state)?;
        self.close_when_disabling(index, &mut state, policy).await?;
        self.update_worker_activity(worker, &state, policy)?;
        drop(state);
        let routes = self.routes.lock().await;
        let mut status = self.worker_status(&routes).swap_remove(index);
        status["changed"] = json!(true);
        Ok(status)
    }
}
impl ProjectPool {
    fn save_pending(
        worker: &Worker,
        state: &mut Slot,
        spec: &WorkerControl<'_>,
        before: Option<u32>,
    ) -> Result<PendingControl, EngineError> {
        let was_enabled = worker.enabled.swap(false, Ordering::AcqRel);
        worker.rebind();
        *state = Slot::Uncertain;
        let pending = PendingControl {
            action: spec.action.into(),
            heap: spec.heap,
            before,
            was_enabled,
        };
        *worker
            .pending_control
            .lock()
            .map_err(|_| EngineError::OutcomeUnknown)? = Some(pending.clone());
        Ok(pending)
    }

    fn initial_control(
        &self,
        worker: &Worker,
        state: &mut Slot,
        spec: &WorkerControl<'_>,
    ) -> Result<PendingControl, EngineError> {
        let before = spec.supervisor.pid(spec.index)?;
        let stopped = spec.supervisor.stopped(spec.index)?;
        let command = supervisor_command(spec, before, stopped)?;
        let channel = spec.supervisor.command_channel()?;
        let send = worker
            .engine
            .prepare_control(spec.action, spec.heap, before)?;
        let pending = Self::save_pending(worker, state, spec, before)?;
        if send {
            channel.send(spec.index, command)?;
        }
        Ok(pending)
    }

    fn prior_control(worker: &Worker) -> Result<Option<PendingControl>, EngineError> {
        let pending = worker
            .pending_control
            .lock()
            .map_err(|_| EngineError::OutcomeUnknown)?
            .clone();
        if pending.is_some() {
            return Ok(pending);
        }
        // Restore the original generation after a Hand restart.
        Ok(worker
            .engine
            .pending_control()?
            .map(|record| PendingControl {
                action: record.action,
                heap: record.heap,
                before: record.before,
                was_enabled: worker.enabled.load(Ordering::Acquire),
            }))
    }

    fn choose_control(
        &self,
        worker: &Worker,
        state: &mut Slot,
        spec: &WorkerControl<'_>,
    ) -> Result<PendingControl, EngineError> {
        if let Some(pending) = Self::prior_control(worker)? {
            control_matches_pending(&pending, spec)?;
            return Ok(pending);
        }
        self.initial_control(worker, state, spec)
    }

    fn heap_setting_matches(spec: &WorkerControl<'_>) -> Result<bool, EngineError> {
        Ok(spec.action != "heap" || spec.supervisor.heap(spec.index)? == spec.heap)
    }

    async fn observe_control(
        worker: &Worker,
        spec: &WorkerControl<'_>,
        pending: &PendingControl,
        deadline: tokio::time::Instant,
    ) -> Result<(Option<u32>, bool), EngineError> {
        let pid = spec.supervisor.pid(spec.index)?;
        let marker = spec.supervisor.stopped(spec.index)?;
        if spec.action == "stop" {
            return Ok((pid, marker && pid.is_none()));
        }
        let generation = pid.is_some() && pid != pending.before && !marker;
        let heap_ok = Self::heap_setting_matches(spec)?;
        if !generation || !heap_ok {
            return Ok((pid, false));
        }
        Ok((pid, Self::control_idle(worker, deadline).await))
    }

    async fn control_idle(worker: &Worker, deadline: tokio::time::Instant) -> bool {
        let budget = deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .min(Duration::from_secs(2));
        !budget.is_zero() && worker.engine.recovery_idle(budget).await
    }

    pub(super) async fn released_worker_assignment(&self, index: usize) -> Option<String> {
        let mut routes = self.routes.lock().await;
        let previous = routes
            .assignments
            .iter()
            .find_map(|(id, slot)| (*slot == index).then_some(id.clone()));
        if let Some(id) = &previous {
            routes.assignments.remove(id);
            self.forget_project(id);
        }
        previous
    }

    fn worker_control_receipt(
        outcome: &ControlOutcome<'_>,
        previous: Option<String>,
        enabled: bool,
    ) -> Result<Value, EngineError> {
        let spec = outcome.spec;
        Ok(
            json!({"worker_index":spec.index,"previous_project_id":previous,
            "previous_pid":outcome.pending.before,"pid":outcome.pid,
            "enabled":enabled,"recovered":spec.action=="recover",
            "stopped":spec.action=="stop","started":spec.action=="start",
            "configured_max_heap_mb":spec.supervisor.heap(spec.index)?,
            "persisted":spec.action=="heap","restart_method":"native-supervisor",
            "queued":0,"running":false}),
        )
    }

    async fn finish_control(
        &self,
        worker: &Worker,
        state: &mut Slot,
        outcome: ControlOutcome<'_>,
    ) -> Result<Value, EngineError> {
        worker.engine.complete_control(outcome.pid)?;
        let previous = self.released_worker_assignment(outcome.spec.index).await;
        *state = Slot::Idle;
        *worker
            .pending_control
            .lock()
            .map_err(|_| EngineError::OutcomeUnknown)? = None;
        let enabled = outcome.spec.action == "start"
            || (outcome.spec.action != "stop" && outcome.pending.was_enabled);
        worker.enabled.store(enabled, Ordering::Release);
        worker.rebind();
        worker.engine.bind_project(None);
        Self::worker_control_receipt(&outcome, previous, enabled)
    }

    async fn wait_control(
        &self,
        worker: &Worker,
        state: &mut Slot,
        spec: &WorkerControl<'_>,
        pending: &PendingControl,
    ) -> Result<Value, EngineError> {
        let deadline = tokio::time::Instant::now() + spec.timeout;
        loop {
            let (pid, ready) = Self::observe_control(worker, spec, pending, deadline).await?;
            if ready {
                return self
                    .finish_control(worker, state, ControlOutcome { spec, pending, pid })
                    .await;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(EngineError::OutcomeUnknown);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Reconcile the existing supervisor's observed process generation.
    /// A busy worker is not forcibly interrupted by an ordinary control call.
    pub async fn control_worker(
        &self,
        spec: WorkerControl<'_>,
        jobs: Option<&crate::jobs::Jobs>,
    ) -> Result<Value, EngineError> {
        self.control_checked(spec, None, jobs).await
    }

    async fn flush_for_control(
        &self,
        index: usize,
        worker: &Worker,
        state: &mut Slot,
    ) -> Result<(), EngineError> {
        if let Slot::Active(project) = &*state {
            let id = project.id()?;
            // Even manual-save sessions may have unsaved edits. Do not send
            // SIGTERM until the running JVM confirms a successful flush.
            Self::save_verified_project(worker, state).await?;
            self.coverage.saved(&id);
            self.clear_pending(index, &id);
        }
        if worker.queued.load(Ordering::Acquire) > 0 {
            return Err(restart::busy());
        }
        Ok(())
    }

    pub(super) async fn control_checked(
        &self,
        spec: WorkerControl<'_>,
        expected: Option<&restart::Restart>,
        jobs: Option<&crate::jobs::Jobs>,
    ) -> Result<Value, EngineError> {
        let worker = self
            .workers
            .get(spec.index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let _closing = worker.releasing.try_lock().map_err(|_| restart::busy())?;
        let mut state = worker.restart_slot(expected.is_some()).await?;
        let allocation = self.lifecycle()?;
        let _reservation = self
            .reserve_restart(spec.index, expected, jobs, &state)
            .await?;
        // The slot and its assignment stay reserved until idle readback.
        // Saving and starting a JVM must not block other project sessions.
        drop(allocation);
        self.flush_for_control(spec.index, worker, &mut state)
            .await?;
        let pending = self.choose_control(worker, &mut state, &spec)?;
        self.wait_control(worker, &mut state, &spec, &pending).await
    }

    pub async fn worker_heap_settings(
        &self,
        supervisor: &crate::supervisor::Supervisor,
        index: usize,
    ) -> Result<Value, EngineError> {
        self.workers
            .get(index)
            .ok_or(EngineError::Invalid("worker_index"))?;
        let value = supervisor.heap(index)?;
        Ok(
            json!({"worker_index":index,"configured_max_heap_mb":value,"override_present":value.is_some(),
            "note":"Persisted JVM heap ceiling, not measured process RSS."}),
        )
    }
}
