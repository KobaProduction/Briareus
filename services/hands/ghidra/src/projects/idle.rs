use super::*;
use briareus_scheduler::{Job, Outcome, now};

impl ProjectPool {
    pub(super) async fn native_idle(worker: &Worker) -> Result<bool, EngineError> {
        let info = worker
            .engine
            .request(NativeCall {
                method: Method::GET,
                path: "/get_project_info",
                query: &BTreeMap::new(),
                body: None,
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await?;
        info.get("has_project")
            .and_then(Value::as_bool)
            .map(|value| !value)
            .ok_or(EngineError::InvalidResponse)
    }

    pub(super) fn worker_status(&self, routes: &Routes) -> Vec<Value> {
        self.workers
            .iter()
            .enumerate()
            .map(|(index, worker)| self.worker_status_entry(routes, index, worker))
            .collect()
    }

    fn worker_status_entry(&self, routes: &Routes, index: usize, worker: &Worker) -> Value {
        let project_id = routes
            .assignments
            .iter()
            .find_map(|(id, slot)| (*slot == index).then_some(id));
        let (session, running) = Self::worker_session(worker);
        let pending = worker.engine.pending_diagnostic();
        let has_pending = pending.as_ref().is_ok_and(Option::is_some);
        let recovery_required = !running && (has_pending || session == "uncertain");
        let diagnostic = Self::worker_diagnostic((has_pending, pending.is_err()), session);
        json!({"worker_index":index,"project_id":project_id,"project_name":project_id.and_then(|id|routes.records.get(id)).map(|p|&p.name),
            "assignment_token":worker.assignment_token(session),
            "save_revision":worker.save_revision.load(Ordering::Acquire),
            "state":session,"enabled":worker.enabled.load(Ordering::Acquire),"healthy":if session=="uncertain"{Some(false)}else{None},
            "recovery_required":recovery_required,"error_code":diagnostic,
            "pending_operation":pending.ok().flatten(),
            "operator_action":if recovery_required {Some("Inspect the native save/job outcome; use explicit supervisor recovery only after preserving unsaved analysis. Do not retry the native operation.")} else {None},
            "running":running,"in_flight":usize::from(running),"queued":worker.queued.load(Ordering::Acquire)})
    }

    fn worker_session(worker: &Worker) -> (&'static str, bool) {
        match worker.state.try_lock() {
            Ok(state) => match &*state {
                Slot::Idle => ("idle", false),
                Slot::Active(_) => ("active", false),
                Slot::Uncertain | Slot::IdleUnavailable => ("uncertain", false),
            },
            Err(_) => ("busy", true),
        }
    }

    fn worker_diagnostic(
        (recovery, unreadable): (bool, bool),
        session: &str,
    ) -> Option<&'static str> {
        if recovery {
            Some("unresolved_durable_operation")
        } else if unreadable {
            Some("worker_journal_unreadable")
        } else if session == "uncertain" {
            Some("worker_session_uncertain")
        } else {
            None
        }
    }

    pub async fn update_deadlines(&self) {
        let assignments = self.routes.lock().await.assignments.clone();
        for (id, index) in assignments {
            if let Some(worker) = self.workers.get(index)
                && let Ok(last) = worker.last_used.lock()
            {
                self.activity.touch_at(
                    &id,
                    briareus_scheduler::now() - last.elapsed().as_millis() as i64,
                );
            }
        }
    }

    pub async fn expire_project(
        &self,
        job: &briareus_scheduler::Job,
        policy: Duration,
    ) -> briareus_scheduler::Outcome {
        if policy.is_zero() {
            return Outcome::Cancelled;
        }
        let id = &job.resource_id;
        let Ok(_allocation) = self.lifecycle() else {
            return Outcome::Deferred(now() + 5000);
        };
        let Some(index) = self.routes.lock().await.assignments.get(id).copied() else {
            return Outcome::Cancelled;
        };
        self.expire_assigned(index, job, policy).await
    }

    async fn expire_assigned(&self, index: usize, job: &Job, policy: Duration) -> Outcome {
        let worker = &self.workers[index];
        let Ok(mut state) = worker.state.try_lock() else {
            return Outcome::Deferred(now() + 5000);
        };
        if let Some(result) = self.idle_guard(worker, &state, job, policy) {
            return result;
        }
        match self
            .save_and_close(index, &mut state, &job.resource_id)
            .await
        {
            Ok(()) => Outcome::Done,
            Err(_) if matches!(&*state, Slot::Uncertain) => {
                Outcome::Blocked("native_outcome_unknown")
            }
            Err(_) => Outcome::Retry("native_close"),
        }
    }

    fn idle_guard(
        &self,
        worker: &Worker,
        state: &Slot,
        job: &Job,
        policy: Duration,
    ) -> Option<Outcome> {
        if worker.queued.load(Ordering::Acquire) > 0 {
            return Some(Outcome::Deferred(now() + 5000));
        }
        if matches!(state, Slot::Uncertain) {
            return Some(Outcome::Blocked("native_outcome_unknown"));
        }
        if !self.activity.current(job)
            || unused_active_project(worker, state, Duration::ZERO).as_ref()
                != Some(&job.resource_id)
        {
            return Some(Outcome::Cancelled);
        }
        let elapsed = worker.idle_elapsed();
        let remaining = job.idle_timeout(policy).saturating_sub(elapsed);
        (!remaining.is_zero()).then(|| Outcome::Deferred(now() + remaining.as_millis() as i64 + 1))
    }
    async fn release_idle_worker(&self, index: usize, worker: &Worker, timeout: Duration) -> bool {
        let Ok(mut state) = worker.state.try_lock() else {
            return false;
        };
        let Some(id) = unused_active_project(worker, &state, timeout) else {
            return false;
        };
        self.save_and_close(index, &mut state, &id).await.is_ok()
    }

    /// Reap only confirmed, unused active sessions.
    pub async fn release_idle(&self, timeout: Duration) -> usize {
        if timeout.is_zero() {
            return 0;
        }
        let Ok(_allocation) = self.lifecycle() else {
            return 0;
        };
        let mut released = 0;
        for (index, worker) in self.workers.iter().enumerate() {
            if self.release_idle_worker(index, worker, timeout).await {
                released += 1;
            }
        }
        released
    }

    fn saved_result(
        result: Result<Value, EngineError>,
        state: &mut Slot,
        previous: Slot,
    ) -> Result<(), EngineError> {
        if matches!(
            result,
            Ok(_)
                | Err(EngineError::Rejected(_)
                    | EngineError::CallerRejected(_)
                    | EngineError::Queue(_))
        ) {
            *state = previous;
        }
        let receipt = result?;
        if !autosave::saved(&receipt) {
            return Err(EngineError::Rejected(
                "Native save did not succeed; project remains open".into(),
            ));
        }
        Ok(())
    }

    pub(super) async fn save_verified_project(
        worker: &Worker,
        state: &mut Slot,
    ) -> Result<(), EngineError> {
        let previous = std::mem::replace(state, Slot::Uncertain);
        let result = worker
            .engine
            .request(NativeCall {
                method: Method::GET,
                path: "/save_all_programs",
                query: &BTreeMap::new(),
                body: None,
                timeout: MANAGEMENT_TIMEOUT,
            })
            .await;
        Self::saved_result(result, state, previous)
    }

    async fn save_and_close(
        &self,
        index: usize,
        state: &mut Slot,
        id: &str,
    ) -> Result<(), EngineError> {
        Self::save_verified_project(&self.workers[index], state).await?;
        self.clear_pending(index, id);
        self.close_locked(index, state, id).await?;
        Ok(())
    }

    async fn shutdown_worker(
        &self,
        index: usize,
        worker: &Worker,
    ) -> Result<Option<usize>, String> {
        let Ok(mut state) = worker.state.try_lock() else {
            return Err("busy".into());
        };
        match &*state {
            Slot::Idle => Ok(None),
            Slot::Uncertain | Slot::IdleUnavailable => Err("uncertain".into()),
            Slot::Active(project) => {
                let result = match project.id() {
                    Ok(id) => self.save_and_close(index, &mut state, &id).await,
                    Err(error) => Err(error),
                };
                result
                    .map(|_| Some(index))
                    .map_err(|error| error.to_string())
            }
        }
    }

    fn session_shutdown_result(closed: Vec<usize>, incomplete: Vec<Value>) -> Value {
        json!({"complete":incomplete.is_empty(),"closed_workers":closed,
            "incomplete":incomplete})
    }

    /// Shutdown never claims a timed-out save succeeded. A cancelled native
    /// request retains its durable fence for explicit operator reconciliation.
    pub async fn shutdown_sessions(&self) -> Value {
        self.shutdown_sessions_until(tokio::time::Instant::now() + Duration::from_secs(165))
            .await
    }

    pub async fn shutdown_sessions_until(&self, deadline: tokio::time::Instant) -> Value {
        // A release or disable can still own routing after HTTP grace expires.
        // Leave at least half the remaining budget for verified saves and closes.
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let wait = (remaining / 2).min(MANAGEMENT_TIMEOUT);
        let Ok(_allocation) = tokio::time::timeout(wait, self.allocation.lock()).await else {
            return json!({"complete":false,"reason":"shutdown_routing_timeout"});
        };
        let mut closed = Vec::new();
        let mut incomplete = Vec::new();
        for (index, worker) in self.workers.iter().enumerate() {
            match self.shutdown_before(index, worker, deadline).await {
                Ok(Some(index)) => closed.push(index),
                Ok(None) => {}
                Err(reason) => incomplete.push(json!({"worker_index":index,"reason":reason})),
            }
        }
        Self::session_shutdown_result(closed, incomplete)
    }

    async fn shutdown_before(
        &self,
        index: usize,
        worker: &Worker,
        deadline: tokio::time::Instant,
    ) -> Result<Option<usize>, String> {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("shutdown_deadline_exceeded".into());
        }
        match tokio::time::timeout(remaining, self.shutdown_worker(index, worker)).await {
            Ok(result) => result,
            Err(_) => Err("shutdown_deadline_exceeded".into()),
        }
    }

    pub async fn workers(&self) -> Value {
        let routes = self.routes.lock().await;
        let workers = self.worker_status(&routes);
        let recovery_required = workers
            .iter()
            .filter(|worker| worker["recovery_required"] == true)
            .count();
        let uncertain = workers
            .iter()
            .filter(|worker| worker["state"] == "uncertain")
            .count();
        json!({"workers":workers,"worker_count":self.workers.len(),
            "degraded":uncertain > 0,"uncertain_workers":uncertain,
            "recovery_required_workers":recovery_required})
    }
}
