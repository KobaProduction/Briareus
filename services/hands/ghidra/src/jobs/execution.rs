use super::*;

impl Jobs {
    fn measure_execution(&self, started: std::time::Instant, result: &Result<Value, EngineError>) {
        let outcome = result.as_ref().map(|_| ());
        let native_error = EngineError::Rejected("Native job failed".into());

        let failed = result
            .as_ref()
            .is_ok_and(|value| value["success"] == false || value.get("error").is_some());
        self.measure(
            "job_execute",
            started,
            if failed { Err(&native_error) } else { outcome },
        );
    }
    pub(super) async fn execute(
        &self,
        pool: ProjectPool,
        work: Work,
        mut cancel: watch::Receiver<bool>,
    ) {
        let started = std::time::Instant::now();
        let ready = self.await_turn(work.id, &mut cancel).await;
        self.measure("job_queue_wait", started, ready.as_ref().map(|_| ()));
        let started = std::time::Instant::now();
        let ready_to_run = ready.is_ok();
        let result = match ready {
            Ok(()) => self.run(&pool, &work, &mut cancel).await,
            Err(e) => Err(e),
        };
        if ready_to_run {
            self.measure_execution(started, &result);
        }
        let cancelled = *cancel.borrow();
        self.persist_completion(&work, result, cancelled);
        pool.statistics_job_finished();
        if ready_to_run {
            Self::refresh_statistics(&pool, &work);
        }
    }

    fn refresh_statistics(pool: &ProjectPool, work: &Work) {
        if let Some(copy) = &work.cross_copy {
            // Emit only once the copy journal can be read by the panel.
            pool.statistics_changed(&copy.source_project_id);
            pool.statistics_changed(&copy.destination_project_id);
        } else if work.project_analysis.is_some() || work.script {
            pool.statistics_changed(&work.project);
        }
    }

    fn persist_completion(&self, work: &Work, result: Result<Value, EngineError>, cancelled: bool) {
        let Ok(mut journal) = self.journal.lock() else {
            return;
        };
        let Some(record) = journal.records.get(&work.id).cloned() else {
            return;
        };
        let record = finished_record(record, work, result, cancelled);
        if let Err(error) = journal.put(record) {
            if let Some(t) = self.telemetry.get() {
                t.record_background_failure("ghidra.job", "journal_unavailable");
            }
            eprintln!("Managed job completion not persisted: {error}");
        }
        journal.cancellations.remove(&work.id);
        self.project_changed();
    }

    async fn run_analysis(
        &self,
        lease: &mut ProjectLease<'_>,
        work: &Work,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Value, EngineError> {
        self.mark_running(work.id, lease, None)?;
        let export = analysis_export_context(work, cancel)?;
        let selected = selected_analysis(work)?;
        let result = project_analysis::run(
            lease,
            &selected,
            cancel,
            RunResources {
                export,
                transfers: work.transfers.as_ref(),
            },
            |progress, event| self.checkpoint(work.id, progress, event),
        )
        .await;
        confirmed_lease_result(lease, result)
    }

    async fn run_native_job(
        &self,
        lease: &mut ProjectLease<'_>,
        work: &Work,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Value, EngineError> {
        checked_program_for_job(lease, &work.program).await?;
        if *cancel.borrow() {
            return Err(EngineError::Invalid("job cancelled before dispatch"));
        }
        let operation = Uuid::new_v4();
        self.mark_running(work.id, lease, Some(operation))?;
        lease
            .job_operation(&work.request, operation, Some(cancel))
            .await
    }

    fn try_script_permit(
        &self,
        work: &Work,
    ) -> Result<Option<tokio::sync::MutexGuard<'_, ()>>, EngineError> {
        if !work.script {
            return Ok(None);
        }
        let permit = self
            .script_gate
            .try_lock()
            .map_err(|_| EngineError::Invalid("script runtime busy"))?;
        Ok(Some(permit))
    }

    async fn run(
        &self,
        pool: &ProjectPool,
        work: &Work,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Value, EngineError> {
        if *cancel.borrow() {
            return Err(EngineError::Invalid("job cancelled before dispatch"));
        }
        if let Some(copy) = &work.cross_copy {
            return self.run_cross_copy(pool, work, copy, cancel).await;
        }
        let _script = self.try_script_permit(work)?;
        let mut lease = self.acquire(pool, work, cancel).await?;
        if work.project_analysis.is_some() {
            self.run_analysis(&mut lease, work, cancel).await
        } else {
            self.run_native_job(&mut lease, work, cancel).await
        }
    }

    fn running_pid(&self, index: usize) -> Result<Option<u32>, EngineError> {
        self.supervisor
            .as_ref()
            .map(|s| s.pid(index)?.ok_or(EngineError::OutcomeUnknown))
            .transpose()
    }
    fn mark_running(
        &self,
        id: Uuid,
        lease: &ProjectLease<'_>,
        operation: Option<Uuid>,
    ) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal.records.get(&id).cloned().ok_or_else(storage)?;
        record.worker_index = Some(lease.worker_index());
        record.worker_pid = self.running_pid(lease.worker_index())?;
        if record.cancel_requested {
            return Err(EngineError::Queue("cancelled"));
        }
        record.state = State::Running;
        record.read_plan = None;
        record.restored = false;
        record.native_operation_id = operation;
        record.started_at_ms = Some(now());
        record.updated_at_ms = now();
        journal.put(record)
    }

    pub(super) fn checkpoint(
        &self,
        id: Uuid,
        progress: &Progress,
        event: Value,
    ) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal.records.get(&id).cloned().ok_or_else(storage)?;
        checkpoint_record(&mut record, progress, event)?;
        journal.put(record)
    }
}
