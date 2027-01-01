//! Admission order is committed under the journal lock before spawning any task.
use super::*;
use briareus_hand_core::{HandError, Telemetry};
use std::time::Instant;

pub(super) const MAX_PENDING: usize = 128;
pub(super) const PER_PROJECT: usize = 32;
pub(super) const WAIT: Duration = Duration::from_secs(120);

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ReadPlan {
    actions: String,
    timeout_seconds: u64,
}

impl ReadPlan {
    pub(super) fn from_work(work: &Work) -> Option<Self> {
        if work_operation(work) != "behavior" {
            return None;
        }
        Some(Self {
            actions: work.request.query.get("functions")?.clone(),
            timeout_seconds: work.request.query.get("timeout")?.parse().ok()?,
        })
    }
}

impl Record {
    fn conflicts(&self, other: &Record) -> bool {
        (self.operation == "script" && other.operation == "script")
            || record_has_conflicting_project(
                other,
                &self.project_id,
                self.destination_project_id.as_deref(),
            )
    }

    pub(super) fn recoverable(&self) -> bool {
        self.state == State::Accepted
            && self.operation == "behavior"
            && self.read_plan.is_some()
            && !self.cancel_requested
            && self.started_at_ms.is_none()
    }

    fn restore(&self) -> Result<Work, EngineError> {
        let plan = self.read_plan.as_ref().ok_or_else(storage)?;
        let work = behavior_work(BehaviorJob {
            job_id: self.job_id.to_string(),
            project_id: self.project_id.clone(),
            program: self.program.clone(),
            actions: plan.actions.clone(),
            timeout_seconds: plan.timeout_seconds,
        })?;
        validate_work(&work)?;
        if work.fingerprint()? != self.fingerprint {
            return Err(storage());
        }
        Ok(work)
    }
}

pub(super) fn admit(journal: &Journal, work: &Work) -> Result<(), EngineError> {
    check_capacity(
        journal,
        &work.project,
        work.cross_copy
            .as_ref()
            .map(|s| s.destination_project_id.as_str()),
        work.script,
    )
}
pub(super) fn check_capacity(
    journal: &Journal,
    project: &str,
    destination: Option<&str>,
    script: bool,
) -> Result<(), EngineError> {
    let mut total = 0;
    let mut local = 0;
    for r in journal.records.values().filter(|r| active_job(r)) {
        total += usize::from(!r.state.terminal());
        if record_has_conflicting_project(r, project, destination)
            || (script && r.operation == "script")
        {
            if unresolved_record(r) {
                return Err(EngineError::Queue("recovery_required"));
            }
            local += 1;
        }
    }
    if total >= MAX_PENDING || local >= PER_PROJECT {
        return Err(EngineError::Queue("queue_full"));
    }
    Ok(())
}

impl Journal {
    fn ready_record(&self, id: Uuid) -> Result<&Record, EngineError> {
        if self.failed {
            return Err(storage());
        }
        let current = self.records.get(&id).ok_or_else(storage)?;
        if current.cancel_requested {
            return Err(EngineError::Queue("cancelled"));
        }

        Ok(current)
    }
    pub(super) fn ready(&self, id: Uuid) -> Result<bool, EngineError> {
        let current = self.ready_record(id)?;
        for r in self
            .records
            .values()
            .filter(|r| r.job_id != id && active_job(r))
        {
            if !current.conflicts(r) {
                continue;
            }
            if unresolved_record(r) {
                return Err(EngineError::Queue("recovery_required"));
            }
            if r.sequence < current.sequence {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Jobs {
    pub fn start_queue(&self, pool: &ProjectPool, telemetry: Telemetry) -> Result<(), EngineError> {
        self.telemetry.set(telemetry).map_err(|_| storage())?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        journal.notify = Some(pool.job_notifier());
        self.restore_queue(pool, &mut journal)
    }
    fn restore_queue(&self, pool: &ProjectPool, journal: &mut Journal) -> Result<(), EngineError> {
        let restored = journal
            .records
            .values()
            .filter(|r| r.recoverable())
            .map(Record::restore)
            .collect::<Result<Vec<_>, _>>()?;
        for work in restored {
            let (tx, rx) = watch::channel(false);
            journal.cancellations.insert(work.id, tx);
            let jobs = self.clone();
            let pool = pool.clone();
            tokio::spawn(async move {
                jobs.execute(pool, work, rx).await;
            });
        }
        Ok(())
    }

    pub(crate) fn project_changed(&self) {
        self.changed.send_replace(());
    }

    pub(crate) fn waiting_for_context(&self, project: &str) -> Result<bool, EngineError> {
        let j = self.journal.lock().map_err(|_| storage())?;
        if j.failed {
            return Err(storage());
        }
        Ok(j.records
            .values()
            .filter(|r| active_job(r) && record_has_conflicting_project(r, project, None))
            .min_by_key(|r| r.sequence)
            .is_some_and(|r| r.restored && r.recoverable()))
    }

    async fn turn(&self, id: Uuid) -> Result<(), EngineError> {
        let mut events = self.changed.subscribe();
        loop {
            if self.journal.lock().map_err(|_| storage())?.ready(id)? {
                return Ok(());
            }
            events.changed().await.map_err(|_| storage())?;
        }
    }

    pub(super) async fn await_turn(
        &self,
        id: Uuid,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(), EngineError> {
        if *cancel.borrow() {
            return Err(EngineError::Queue("cancelled"));
        }
        let result = tokio::select! {
            biased;
            _=cancel.changed()=>Err(EngineError::Queue("cancelled")),
            timed=tokio::time::timeout(WAIT,self.turn(id))=>timed.unwrap_or(Err(EngineError::Queue("queue_timeout"))),
        };
        result
    }

    pub(super) fn measure(
        &self,
        phase: &'static str,
        start: Instant,
        result: Result<(), &EngineError>,
    ) {
        if let Some(t) = self.telemetry.get() {
            let error = result.err().map(crate::mcp::outcome);
            t.record_outcome(
                "ghidra",
                phase,
                start,
                error.as_ref().map_or(Ok(()), Err::<(), &HandError>),
            );
        }
    }
}

impl Jobs {
    fn is_restored(&self, work: &Work) -> Result<bool, EngineError> {
        let restored = self
            .journal
            .lock()
            .map_err(|_| storage())?
            .records
            .get(&work.id)
            .ok_or_else(storage)?
            .restored;

        Ok(restored)
    }
    pub(super) async fn acquire<'a>(
        &self,
        pool: &'a ProjectPool,
        work: &Work,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<ProjectLease<'a>, EngineError> {
        let mut resume = self.is_restored(work)?.then_some(false);
        let deadline = tokio::time::Instant::now() + WAIT;
        let mut events = self.changed.subscribe();
        loop {
            let ready = Self::wait_context(pool, &work.project, &mut events, resume);
            let mut lease = Self::wait_lease(ready, cancel, deadline).await?;
            work.check_session(pool)?;
            if resume.is_none() || Self::program_ready(&mut lease, work, cancel, deadline).await? {
                return Ok(lease);
            }
            resume = Some(true);
        }
    }
    async fn wait_lease<'a>(
        ready: impl std::future::Future<Output = Result<ProjectLease<'a>, EngineError>>,
        cancel: &mut watch::Receiver<bool>,
        deadline: tokio::time::Instant,
    ) -> Result<ProjectLease<'a>, EngineError> {
        Self::check_wait(cancel, deadline)?;
        tokio::select! {
            biased;
            _ = cancel.changed() => Err(EngineError::Queue("cancelled")),
            _ = tokio::time::sleep_until(deadline) => Err(EngineError::Queue("queue_timeout")),
            result = ready => result,
        }
    }
    async fn program_ready(
        lease: &mut ProjectLease<'_>,
        work: &Work,
        cancel: &watch::Receiver<bool>,
        deadline: tokio::time::Instant,
    ) -> Result<bool, EngineError> {
        // Once dispatched, finish the native check before honoring cancellation.
        let result = checked_program_for_job(lease, &work.program).await;
        Self::check_wait(cancel, deadline)?;
        match result {
            Ok(()) => Ok(true),
            Err(EngineError::Invalid("select exactly one open program")) => Ok(false),
            Err(e) => Err(e),
        }
    }
    fn check_wait(
        cancel: &watch::Receiver<bool>,
        deadline: tokio::time::Instant,
    ) -> Result<(), EngineError> {
        if *cancel.borrow() {
            return Err(EngineError::Queue("cancelled"));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(EngineError::Queue("queue_timeout"));
        }

        Ok(())
    }

    async fn wait_context<'a>(
        pool: &'a ProjectPool,
        project: &str,
        events: &mut watch::Receiver<()>,
        resume: Option<bool>,
    ) -> Result<ProjectLease<'a>, EngineError> {
        if let Some(wait_for_event) = resume {
            if wait_for_event {
                events.changed().await.map_err(|_| storage())?;
            }

            while pool.assigned_worker(project).await.is_err() {
                events.changed().await.map_err(|_| storage())?;
            }
        }
        pool.lease_for(project, true).await
    }
}
impl Work {
    // Admission may precede execution by a full queue wait. Check again under
    // the actual project lease before dispatching any native analysis.
    pub(super) fn check_session(&self, pool: &ProjectPool) -> Result<(), EngineError> {
        if self.expected_generation.is_some()
            && self.expected_generation != pool.activity.generation(&self.project)
        {
            return Err(EngineError::CallerRejected(
                "Project session changed".into(),
            ));
        }
        Ok(())
    }
}

impl Journal {
    fn waiting_ids<'a>(&'a self, project: &'a str) -> impl Iterator<Item = Uuid> + 'a {
        self.records
            .values()
            .filter(move |r| {
                r.state == State::Accepted
                    && !r.cancel_requested
                    && record_has_conflicting_project(r, project, None)
            })
            .map(|r| r.job_id)
    }
}

impl Jobs {
    pub(crate) fn cancel_waiting(&self, project: &str) -> Result<usize, EngineError> {
        let mut j = self.journal.lock().map_err(|_| storage())?;
        let ids = j.waiting_ids(project).collect::<Vec<_>>();
        for id in &ids {
            let mut r = j.records.get(id).cloned().ok_or_else(storage)?;
            r.cancel_requested = true;
            j.put(r)?;
            j.cancellations
                .get(id)
                .ok_or_else(storage)?
                .send_replace(true);
        }
        self.project_changed();
        Ok(ids.len())
    }

    pub(crate) fn queue_revision(&self) -> Value {
        let Ok(j) = self.journal.lock() else {
            return json!("unavailable");
        };
        let mut hash = Sha256::new();
        hash.update([u8::from(j.failed)]);
        let mut records = j.records.values().collect::<Vec<_>>();
        records.sort_by_key(|r| r.job_id);
        for r in records {
            hash.update(r.job_id.as_bytes());
            hash.update(r.progress_key());
            hash.update([
                r.state as u8,
                u8::from(r.cancel_requested),
                u8::from(r.native_termination_confirmed),
            ]);
        }
        json!(format!("{:x}", hash.finalize()))
    }
}

impl Record {
    fn progress_key(&self) -> [u8; 17] {
        let mut key = [0; 17];
        if let Some(p) = &self.project_progress {
            key[0] = 1;
            key[1..9].copy_from_slice(&(p.verified as u64).to_le_bytes());
            key[9..].copy_from_slice(&(p.total as u64).to_le_bytes());
        }
        key
    }

    pub(super) fn summary(&self) -> Value {
        json!({"job_id":self.job_id,"operation":self.operation,"state":self.state,
            "folder":self.project_spec.as_ref().map(|spec| &spec.folder),
            "verified":self.project_progress.as_ref().map(|p| p.verified),
            "total":self.project_progress.as_ref().map(|p| p.total),
            "created_at_ms":self.created_at_ms,"started_at_ms":self.started_at_ms,
            "updated_at_ms":self.updated_at_ms,"program":self.program,
            "cancel_requested":self.cancel_requested,"terminal":self.state.terminal(),
            "worker_index":self.worker_index,"error_code":self.error_code,
            "retryable":self.retryable,"restored":self.restored,
            "recovery_required":unresolved_record(self)})
    }
}

impl Jobs {
    pub(crate) fn add_waiters(&self, status: &mut Value) -> Result<(), EngineError> {
        let j = self.journal.lock().map_err(|_| storage())?;
        if let Some(workers) = status["workers"].as_array_mut() {
            for worker in workers {
                let Some(id) = worker["project_id"].as_str() else {
                    continue;
                };
                let managed = j.waiting_ids(id).count();
                worker["queued"] =
                    json!(worker["queued"].as_u64().unwrap_or_default() + managed as u64);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn revision_includes_progress_without_state_transition() {
    let mut record = Record::default();
    let empty = record.progress_key();
    record.project_progress = Some(Progress::default());
    let initial = record.progress_key();
    assert_ne!(empty, initial);
    record.project_progress.as_mut().unwrap().total = 2;
    let started = record.progress_key();
    assert_ne!(initial, started);
    record.project_progress.as_mut().unwrap().verified = 1;
    assert_ne!(started, record.progress_key());
}

#[cfg(test)]
#[test]
fn compact_analysis_summary_exposes_scope_and_counts_without_output() {
    let spec = json!({"job_id":Uuid::new_v4(),"project_id":"p","folder":"/Boot"});
    let record = Record {
        project_spec: Some(serde_json::from_value(spec).unwrap()),
        project_progress: Some(Progress {
            total: 7,
            verified: 3,
            ..Default::default()
        }),
        ..Default::default()
    };
    let summary = record.summary();

    assert_eq!(summary["folder"], "/Boot");
    assert_eq!(summary["verified"], 3);
    assert_eq!(summary["total"], 7);
    assert!(summary.get("project_spec").is_none());
    assert!(summary.get("output").is_none());
}
