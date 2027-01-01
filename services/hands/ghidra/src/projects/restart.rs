use super::*;
use crate::{jobs::Jobs, supervisor::Supervisor};
use axum::{Json, Router, extract::State, http::StatusCode, routing::post};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Restart {
    worker_index: usize,
    assignment_token: String,
    project_id: Option<String>,
}

pub(super) fn busy() -> EngineError {
    EngineError::CallerRejected(
        "Worker is busy; cancel or finish the active operation first".into(),
    )
}

impl Worker {
    pub(super) async fn restart_slot(
        &self,
        wait: bool,
    ) -> Result<tokio::sync::MutexGuard<'_, Slot>, EngineError> {
        if !wait {
            return self.state.try_lock().map_err(|_| busy());
        }
        tokio::time::timeout(Duration::from_secs(25), self.state.lock())
            .await
            .map_err(|_| busy())
    }

    pub(super) fn rebind(&self) {
        *self.assignment.lock().unwrap_or_else(|e| e.into_inner()) = uuid::Uuid::new_v4();
    }

    pub(super) fn assignment_token(&self, session: &str) -> String {
        let token = self.assignment.lock().unwrap_or_else(|e| e.into_inner());
        // A running call does not constitute a new assignment.
        let phase = if session == "busy" { "active" } else { session };
        format!("{token}-{phase}")
    }
}

impl ProjectPool {
    pub fn restart_router(
        &self,
        supervisor: Option<Supervisor>,
        jobs: Option<Jobs>,
        catalog: crate::catalog::LiveCatalog,
    ) -> Router {
        let Some(supervisor) = supervisor else {
            return Router::new();
        };
        Router::new()
            .route("/internal/ghidra/v1/restart", post(restart))
            .route(
                "/internal/ghidra/v1/emergency-recovery",
                post(emergency_recovery),
            )
            .with_state((self.clone(), supervisor, jobs, catalog))
    }

    async fn restart_project(
        &self,
        index: usize,
        expected: Option<&Restart>,
        session: &str,
    ) -> Result<Option<String>, EngineError> {
        let worker = &self.workers[index];
        let routes = self.routes.lock().await;
        let id = routes
            .assignments
            .iter()
            .find_map(|(id, slot)| (*slot == index).then_some(id));
        if let Some(expected) = expected
            && (expected.project_id.as_ref() != id
                || worker.assignment_token(session) != expected.assignment_token)
        {
            return Err(EngineError::CallerRejected(
                "Worker assignment changed; reload before restarting".into(),
            ));
        }
        if worker.queued.load(Ordering::Acquire) > 0 {
            return Err(busy());
        }
        Ok(id.cloned())
    }
}

type Context = (
    ProjectPool,
    Supervisor,
    Option<Jobs>,
    crate::catalog::LiveCatalog,
);

async fn restart(
    State((pool, supervisor, jobs, catalog)): State<Context>,
    Json(input): Json<Restart>,
) -> Result<Json<Value>, StatusCode> {
    let index = input.worker_index;
    let spec = WorkerControl {
        supervisor: &supervisor,
        index,
        action: "recover",
        heap: None,
        // A cold JVM can spend over 30 seconds scanning classes before the idle probe succeeds.
        timeout: MANAGEMENT_TIMEOUT,
    };
    let mut value = pool
        .control_checked(spec, Some(&input), jobs.as_ref())
        .await
        .map_err(policy::status)?;
    if let Some(jobs) = jobs {
        jobs.reconcile_worker(index).map_err(policy::status)?;
    }
    value["catalog_refreshed"] = json!(catalog.refresh(&pool).await.is_ok());
    Ok(Json(value))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmergencyRecovery {
    worker_index: usize,
    assignment_token: String,
    project_id: Option<String>,
    discard_unsaved: bool,
    operation_id: Option<uuid::Uuid>,
}

async fn emergency_recovery(
    State((pool, _supervisor, jobs, catalog)): State<Context>,
    Json(input): Json<EmergencyRecovery>,
) -> Result<Json<Value>, StatusCode> {
    if !input.discard_unsaved {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    if input.busy(&pool) {
        return recover_busy_pending(pool, jobs, catalog, input)
            .await
            .map(Json);
    }
    if input.operation_id.is_some() {
        return Err(StatusCode::CONFLICT);
    }
    let mut result = recover_uncertain_worker(&pool, jobs.as_ref(), input).await?;
    result["catalog_refreshed"] = json!(catalog.refresh(&pool).await.is_ok());
    Ok(Json(result))
}

type Release = tokio::sync::OwnedMutexGuard<()>;
type Plan = crate::worker_fence::RecoveryPlan;

impl EmergencyRecovery {
    fn worker<'a>(&self, pool: &'a ProjectPool) -> Result<&'a Worker, StatusCode> {
        pool.workers
            .get(self.worker_index)
            .ok_or(StatusCode::UNPROCESSABLE_ENTITY)
    }
    fn busy(&self, pool: &ProjectPool) -> bool {
        self.worker(pool).is_ok_and(|w| w.state.try_lock().is_err())
    }

    async fn validate_assignment(
        &self,
        pool: &ProjectPool,
        worker: &Worker,
    ) -> Result<(), StatusCode> {
        let index = self.worker_index;
        let current = pool
            .routes
            .lock()
            .await
            .assignments
            .iter()
            .find_map(|(id, slot)| (*slot == index).then_some(id.clone()));
        if current != self.project_id || worker.assignment_token("busy") != self.assignment_token {
            return Err(StatusCode::CONFLICT);
        }
        Ok(())
    }

    async fn interrupt(&self, pool: &ProjectPool, worker: &Worker) -> Result<Plan, StatusCode> {
        let _allocation = pool.lifecycle().map_err(policy::status)?;
        let fence = worker.engine.worker_fence().ok_or(StatusCode::CONFLICT)?;
        let expected = fence.pending_http().map_err(policy::status)?;
        if worker.state.try_lock().is_ok() || self.operation_id != Some(expected.0) {
            return Err(StatusCode::CONFLICT);
        }
        self.validate_assignment(pool, worker).await?;
        // Atomically fence precisely the HTTP operation the operator saw.
        // No waiters are cancelled until this transition is durable.
        let plan = fence.interrupt_http(expected).map_err(policy::status)?;
        worker.enabled.store(false, Ordering::Release);
        worker.rebind();
        Ok(plan)
    }
}

struct BusyRecovery {
    pool: ProjectPool,
    jobs: Option<Jobs>,
    catalog: crate::catalog::LiveCatalog,
    index: usize,
    release: Release,
}

impl BusyRecovery {
    fn cancel(&self, project: Option<&str>) -> Result<usize, EngineError> {
        let direct = self.pool.clear_waiters(self.index);
        let managed = match (self.jobs.as_ref(), project) {
            (Some(jobs), Some(project)) => jobs.cancel_waiting(project),
            _ => Ok(0),
        };
        Ok(direct? + managed?)
    }

    fn quarantine(self) {
        tokio::spawn(async move {
            *self.pool.workers[self.index].state.lock().await = Slot::Uncertain;
            drop(self.release);
            self.pool.overview_changed();
        });
    }

    async fn replace(self, plan: Plan) -> Result<Value, StatusCode> {
        let engine = &self.pool.workers[self.index].engine;
        let fence = engine.worker_fence().ok_or(StatusCode::CONFLICT)?;
        let result = fence
            .recover_prepared(engine, Duration::from_secs(90), plan)
            .await;
        match result {
            Ok(receipt) => {
                self.finish();
                Ok(receipt)
            }
            Err(error) => {
                self.quarantine();
                Err(policy::status(error))
            }
        }
    }

    fn finish(self) {
        let Self {
            pool,
            jobs,
            catalog,
            index,
            release,
        } = self;
        tokio::spawn(finish_busy_recovery(pool, jobs, catalog, index, release));
    }
}

// Force recovery never takes an agent's held session mutex. Disable routing,
// persist the interrupted HTTP operation in the fence, and prove a new JVM
// generation before waiting for the old request to unwind. Never replay it.
fn reserve_busy(worker: &Worker) -> Result<Release, StatusCode> {
    worker
        .releasing
        .clone()
        .try_lock_owned()
        .map_err(|_| StatusCode::CONFLICT)
}

async fn recover_busy_pending(
    pool: ProjectPool,
    jobs: Option<Jobs>,
    catalog: crate::catalog::LiveCatalog,
    input: EmergencyRecovery,
) -> Result<Value, StatusCode> {
    let index = input.worker_index;
    let worker = input.worker(&pool)?;
    let release = reserve_busy(worker)?;
    let plan = input.interrupt(&pool, worker).await?;
    let recovery = BusyRecovery {
        pool,
        jobs,
        catalog,
        index,
        release,
    };
    let cancelled = recovery.cancel(input.project_id.as_deref());
    // Finish the persisted command even if the HTTP caller disconnects, or
    // cancellation of a managed waiter failed to write to the journal.
    let receipt = tokio::spawn(recovery.replace(plan))
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)??;
    pending_receipt(receipt, input.project_id, cancelled)
}
fn pending_receipt(
    mut receipt: Value,
    current: Option<String>,
    cancelled: Result<usize, EngineError>,
) -> Result<Value, StatusCode> {
    receipt["recovered"] = json!(false);
    receipt["pending"] = json!(true);
    receipt["previous_project_id"] = json!(current);
    receipt["cancelled_waiting"] = json!(cancelled.map_err(policy::status)?);
    Ok(receipt)
}

async fn finish_busy_recovery(
    pool: ProjectPool,
    jobs: Option<Jobs>,
    catalog: crate::catalog::LiveCatalog,
    index: usize,
    _release: tokio::sync::OwnedMutexGuard<()>,
) {
    let outcome = finalize_slot(&pool, jobs.as_ref(), index).await;
    pool.overview_changed();
    if let Err(error) = outcome {
        eprintln!("Ghidra worker {index} remains quarantined after forced recovery: {error}");
        return;
    }
    if let Err(error) = catalog.refresh(&pool).await {
        eprintln!("Ghidra worker {index} recovered but catalog refresh failed: {error}");
    }
}

async fn finalize_slot(
    pool: &ProjectPool,
    jobs: Option<&Jobs>,
    index: usize,
) -> Result<(), StatusCode> {
    let worker = &pool.workers[index];
    let mut state = worker.state.lock().await;
    *state = Slot::Uncertain;
    reconcile_recovered_jobs(jobs, index)?;
    pool.released_worker_assignment(index).await;
    complete_recovered_slot(worker, &mut state)
}

async fn recover_engine(worker: &Worker) -> Result<Value, StatusCode> {
    worker
        .engine
        .recover_offline(Duration::from_secs(90))
        .await
        .map_err(policy::status)
}
async fn recover_uncertain_worker(
    pool: &ProjectPool,
    jobs: Option<&Jobs>,
    input: EmergencyRecovery,
) -> Result<Value, StatusCode> {
    let index = input.worker_index;
    let worker = input.worker(pool)?;
    let _closing = worker
        .releasing
        .try_lock()
        .map_err(|_| StatusCode::CONFLICT)?;
    let mut state = worker.state.try_lock().map_err(|_| StatusCode::CONFLICT)?;
    let allocation = pool.lifecycle().map_err(policy::status)?;
    let _reservation = recovery_reservation(pool, worker, jobs, &state, &input).await?;
    // The slot and close reservation guard this assignment while the
    // supervisor starts a replacement. Other projects may route normally.
    drop(allocation);
    let mut result = recover_engine(worker).await?;
    reconcile_recovered_jobs(jobs, index)?;
    result["previous_project_id"] = json!(pool.released_worker_assignment(index).await);
    complete_recovered_slot(worker, &mut state)?;
    result["recovered"] = json!(true);
    Ok(result)
}

fn reconcile_recovered_jobs(jobs: Option<&Jobs>, index: usize) -> Result<(), StatusCode> {
    if let Some(jobs) = jobs {
        jobs.reconcile_worker(index).map_err(policy::status)?;
    }
    Ok(())
}

async fn recovery_reservation(
    pool: &ProjectPool,
    worker: &Worker,
    jobs: Option<&Jobs>,
    state: &Slot,
    input: &EmergencyRecovery,
) -> Result<Option<crate::jobs::CloseReservation>, StatusCode> {
    if !matches!(state, Slot::Uncertain | Slot::IdleUnavailable)
        || worker.queued.load(Ordering::Acquire) > 0
    {
        return Err(StatusCode::CONFLICT);
    }
    pool.reserve_restart(
        input.worker_index,
        Some(&Restart {
            worker_index: input.worker_index,
            assignment_token: input.assignment_token.clone(),
            project_id: input.project_id.clone(),
        }),
        jobs,
        state,
    )
    .await
    .map_err(policy::status)
}

fn complete_recovered_slot(worker: &Worker, state: &mut Slot) -> Result<(), StatusCode> {
    worker.engine.bind_project(None);
    worker.rebind();
    worker.enabled.store(true, Ordering::Release);
    *worker
        .pending_control
        .lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)? = None;
    *state = Slot::Idle;
    Ok(())
}

impl ProjectPool {
    pub(super) async fn reserve_restart(
        &self,
        index: usize,
        expected: Option<&Restart>,
        jobs: Option<&Jobs>,
        state: &Slot,
    ) -> Result<Option<crate::jobs::CloseReservation>, EngineError> {
        let phase = match state {
            Slot::Active(_) => "active",
            Slot::Idle => "idle",
            Slot::Uncertain | Slot::IdleUnavailable => "uncertain",
        };
        let project = self.restart_project(index, expected, phase).await?;
        let (Some(jobs), Some(project)) = (jobs, project) else {
            return Ok(None);
        };
        jobs.reserve_close(&project, phase == "uncertain")?
            .map(Some)
            .ok_or_else(busy)
    }
}
