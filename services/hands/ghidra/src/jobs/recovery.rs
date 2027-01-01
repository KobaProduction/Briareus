use super::*;

fn restart_generation_confirmed(
    supervisor: Option<&crate::supervisor::Supervisor>,
    record: &Record,
) -> Result<(), EngineError> {
    let (Some(supervisor), Some(index), Some(old)) =
        (supervisor, record.worker_index, record.worker_pid)
    else {
        return Err(EngineError::Rejected(
            "Unconfirmed previous job requires operator recovery before startup".into(),
        ));
    };
    let pid = supervisor.pid(index)?;
    if pid.is_none_or(|pid| pid == old) {
        return Err(EngineError::Rejected(
            "Unconfirmed previous job: worker generation not changed".into(),
        ));
    }
    Ok(())
}

fn copy_generation_changed(
    supervisor: &crate::supervisor::Supervisor,
    snapshot: &Value,
) -> Result<bool, EngineError> {
    let index = snapshot["worker_index"]
        .as_u64()
        .and_then(|v| usize::try_from(v).ok())
        .ok_or(EngineError::InvalidResponse)?;
    let old = snapshot["worker_pid"]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or(EngineError::InvalidResponse)?;
    let current = supervisor.pid(index)?;
    let stopped = supervisor.stopped(index)?;
    Ok((stopped && current.is_none()) || current.is_some_and(|pid| pid != old))
}

fn cross_copy_generations_confirmed(
    supervisor: Option<&crate::supervisor::Supervisor>,
    record: &Record,
) -> Result<bool, EngineError> {
    let Some(supervisor) = supervisor else {
        return Ok(false);
    };
    let Some(stages) = record.transfer_progress.as_ref().and_then(Value::as_object) else {
        return Ok(false);
    };
    let mut found = false;
    for stage in ["worker_source", "worker_destination"] {
        let Some(snapshot) = stages.get(stage) else {
            continue;
        };
        if !copy_generation_changed(supervisor, snapshot)? {
            return Ok(false);
        }
        found = true;
    }
    Ok(found)
}

pub(super) fn restart_record_confirmed(
    supervisor: Option<&crate::supervisor::Supervisor>,
    record: &Record,
) -> Result<bool, EngineError> {
    if record.operation == "cross_project_copy" {
        return cross_copy_generations_confirmed(supervisor, record);
    }
    restart_generation_confirmed(supervisor, record)?;
    Ok(true)
}

fn reconcile_pending_copies(
    journal: &mut Journal,
    supervisor: &crate::supervisor::Supervisor,
) -> Result<(), EngineError> {
    let pending = journal
        .records
        .values()
        .filter(|r| r.operation == "cross_project_copy" && unresolved_record(r))
        .cloned()
        .collect::<Vec<_>>();
    for mut record in pending {
        if cross_copy_generations_confirmed(Some(supervisor), &record)? {
            confirm_termination(&mut record);
            journal.put(record)?;
        }
    }
    Ok(())
}

pub(super) fn confirm_termination(record: &mut Record) {
    record.native_termination_confirmed = true;
    record.updated_at_ms = now();
}

fn worker_generation_changed(record: &Record, pid: Option<u32>, stopped: bool) -> bool {
    (stopped && pid.is_none())
        || pid.is_some() && record.worker_pid.is_some() && pid != record.worker_pid
}

pub(super) fn unresolved_record(record: &Record) -> bool {
    record.state == State::OutcomeUnknown && !record.native_termination_confirmed
}

impl Jobs {
    pub fn reconcile_worker(&self, index: usize) -> Result<(), EngineError> {
        let Some(supervisor) = &self.supervisor else {
            return Ok(());
        };
        // Observe the PID and the running record in the same critical section
        // as mark_running and persist_completion.
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let pid = supervisor.pid(index)?;
        let stopped = supervisor.stopped(index)?;
        for mut record in worker_pending_records(&journal, index) {
            if worker_generation_changed(&record, pid, stopped) {
                confirm_termination(&mut record);
                journal.put(record)?;
            }
        }
        reconcile_pending_copies(&mut journal, supervisor)
    }

    pub fn ensure_project_available(&self, project: &str) -> Result<(), EngineError> {
        if self.unresolved(project)? {
            return Err(EngineError::CallerRejected(
                "Project has an active or unconfirmed managed job; inspect its status before continuing".into(),
            ));
        }
        Ok(())
    }
}
