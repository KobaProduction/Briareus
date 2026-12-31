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
}

async fn emergency_recovery(
    State((pool, _supervisor, jobs, catalog)): State<Context>,
    Json(input): Json<EmergencyRecovery>,
) -> Result<Json<Value>, StatusCode> {
    if !input.discard_unsaved {
        return Err(StatusCode::UNPROCESSABLE_ENTITY);
    }
    let result = recover_uncertain_worker(&pool, jobs.as_ref(), input).await?;
    let mut result = result;
    result["catalog_refreshed"] = json!(catalog.refresh(&pool).await.is_ok());
    Ok(Json(result))
}

async fn recover_uncertain_worker(
    pool: &ProjectPool,
    jobs: Option<&Jobs>,
    input: EmergencyRecovery,
) -> Result<Value, StatusCode> {
    let index = input.worker_index;
    let _allocation = pool.lifecycle().map_err(policy::status)?;
    let worker = pool
        .workers
        .get(index)
        .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?;
    let mut state = worker.state.try_lock().map_err(|_| StatusCode::CONFLICT)?;
    let _reservation = recovery_reservation(pool, worker, jobs, &state, &input).await?;
    let mut result = worker
        .engine
        .recover_offline(Duration::from_secs(90))
        .await
        .map_err(policy::status)?;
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

async fn recovery_reservation<'a>(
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
