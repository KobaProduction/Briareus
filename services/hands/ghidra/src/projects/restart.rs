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
    pub fn restart_router(&self, supervisor: Option<Supervisor>, jobs: Option<Jobs>) -> Router {
        let Some(supervisor) = supervisor else {
            return Router::new();
        };
        Router::new()
            .route("/internal/ghidra/v1/restart", post(restart))
            .with_state((self.clone(), supervisor, jobs))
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

type Context = (ProjectPool, Supervisor, Option<Jobs>);

async fn restart(
    State((pool, supervisor, jobs)): State<Context>,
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
    let value = pool
        .control_checked(spec, Some(&input), jobs.as_ref())
        .await
        .map_err(policy::status)?;
    if let Some(jobs) = jobs {
        jobs.reconcile_worker(index).map_err(policy::status)?;
    }
    Ok(Json(value))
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
