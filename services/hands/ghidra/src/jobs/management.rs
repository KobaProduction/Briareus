use super::*;

fn reconcile_record(
    journal: &mut Journal,
    supervisor: Option<&crate::supervisor::Supervisor>,
    mut record: Record,
) -> Result<(), EngineError> {
    match restart_record_confirmed(supervisor, &record) {
        Ok(true) => {
            confirm_termination(&mut record);
            journal.put(record)?;
        }
        Ok(false) => {}
        Err(EngineError::Rejected(reason)) if reason.starts_with("Unconfirmed previous job") => {
            eprintln!(
                "Ghidra job {} remains quarantined during startup: {reason}",
                record.job_id
            );
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

fn copy_worker_indices(record: &Record) -> impl Iterator<Item = usize> + '_ {
    ["worker_source", "worker_destination"]
        .into_iter()
        .filter_map(|stage| {
            record
                .transfer_progress
                .as_ref()?
                .get(stage)?
                .get("worker_index")?
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
        })
}

fn journal_usage(journal: &Journal) -> Value {
    json!({
        "retained_record_count":journal.records.values().filter(|record|
            !record.output_discarded).count(),
        "retained_record_limit":journal.limits.retained,
        "identity_count":journal.records.len(),"identity_limit":journal.limits.identities,
        "retained_output_budget_reserved_bytes":journal.records.values()
            .map(Record::output_budget).sum::<usize>(),
        "retained_output_budget_limit_bytes":journal.limits.output_bytes,
        "project_output_limit_bytes":MAX_PROJECT_OUTPUT,
        "linked_project_output_limit_bytes":MAX_LINK_OUTPUT,
    })
}

fn ordered_jobs<'a>(journal: &'a Journal, project: &str, compact: bool) -> Vec<&'a Record> {
    let mut records: Vec<_> = journal
        .records
        .values()
        .filter(|r| {
            r.project_id == project
                || (compact && r.destination_project_id.as_deref() == Some(project))
        })
        .collect();

    records.sort_by_key(|r| match active_job(r) {
        true => (false, r.sequence, r.job_id),
        false => (true, u64::MAX - r.created_at_ms, r.job_id),
    });
    records
}
fn completed_copies(journal: &Journal, repository: &str) -> Value {
    let mut incoming = 0;
    let mut outgoing = 0;
    let mut incomplete = false;
    for r in journal.records.values() {
        if r.operation != "cross_project_copy" || r.state != State::Succeeded {
            continue;
        }
        let stages = r.transfer_progress.as_ref().unwrap_or(&Value::Null);
        let source = stages["worker_source"]["repository_identity"].as_str();
        let destination = stages["worker_destination"]["repository_identity"].as_str();
        incomplete |= source.is_none() || destination.is_none();
        if destination == Some(repository) {
            incoming += 1;
        } else if source == Some(repository) {
            outgoing += 1;
        }
    }
    json!({"incoming":incoming,"outgoing":outgoing,"incomplete":incomplete})
}

fn listed_job_window(
    journal: &Journal,
    project: &str,
    (offset, limit): (usize, usize),
    compact: bool,
    repository: Option<&str>,
) -> Value {
    let records = ordered_jobs(journal, project, compact);
    let count = records.len();
    let jobs: Vec<_> = records
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|r| if compact { r.summary() } else { r.public() })
        .collect();
    let mut result = json!({"project_id":project,"count":count,"offset":offset,
        "returned":jobs.len(),"next_offset":if offset.saturating_add(jobs.len())<count{
            Some(offset+jobs.len())
        }else{None},"jobs":jobs});
    if let Some(repository) = repository.filter(|_| compact) {
        result["completed_copies"] = completed_copies(journal, repository);
    }
    result
}

#[cfg(test)]
mod copy_tests;

fn job_chunk_end(record: &Record, cursor: usize, max_bytes: usize) -> Result<usize, EngineError> {
    if cursor > record.output.len() || !record.output.is_char_boundary(cursor) {
        return Err(EngineError::Invalid("invalid output cursor"));
    }
    let end = char_boundary(&record.output, cursor.saturating_add(max_bytes));
    if end == cursor && cursor < record.output.len() {
        return Err(EngineError::Invalid(
            "max_bytes too small for next UTF-8 character",
        ));
    }
    Ok(end)
}

impl Jobs {
    /// Close admission under the same lock as record_admission. Only project
    /// analysis can stop at a saved boundary after native dispatch.
    pub fn begin_shutdown(&self) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        journal.stopping = true;
        for (id, sender) in &journal.cancellations {
            if journal
                .records
                .get(id)
                .is_some_and(|r| r.project_spec.is_some())
            {
                sender.send_replace(true);
            }
        }
        Ok(())
    }

    /// execute owns the receiver until it has persisted the final receipt.
    pub async fn drain_for_shutdown(&self, budget: Duration) -> Result<(), EngineError> {
        self.begin_shutdown()?;
        let active = {
            let journal = self.journal.lock().map_err(|_| storage())?;
            journal.cancellations.values().cloned().collect::<Vec<_>>()
        };
        tokio::time::timeout(budget, async {
            for sender in active {
                sender.closed().await;
            }
        })
        .await
        .map_err(|_| EngineError::Rejected("Job shutdown deadline exceeded".into()))?;
        let journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed || !journal.cancellations.is_empty() {
            return Err(storage());
        }
        Ok(())
    }

    pub fn open(
        root: &Path,
        supervisor: Option<crate::supervisor::Supervisor>,
        scripts: bool,
    ) -> Result<Self, EngineError> {
        Ok(Self {
            journal: Arc::new(Mutex::new(Journal::open(root)?)),
            supervisor,
            scripts,
            changed: watch::channel(()).0,
            telemetry: Default::default(),
            script_gate: Arc::new(tokio::sync::Mutex::new(())),
        })
    }
    pub fn capacity_settings(&self) -> Result<Value, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        let mut usage = journal_usage(&journal);
        usage["unlimited_retained_records"] = json!(journal.limits.retained.is_none());
        Ok(usage)
    }
    pub(crate) fn set_capacity_settings(
        &self,
        limits: crate::job_capacity::Limits,
    ) -> Result<Value, EngineError> {
        limits.validate()?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        crate::job_capacity::persist(&journal.dir, limits)?;
        journal.limits = limits;
        drop(journal);
        self.capacity_settings()
    }
    pub fn scripts_enabled(&self) -> bool {
        self.scripts
    }
    pub fn reconcile_restart(&self) -> Result<(), EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let pending = journal
            .records
            .values()
            .filter(|record| unresolved_record(record))
            .cloned()
            .collect::<Vec<_>>();
        for record in pending {
            reconcile_record(&mut journal, self.supervisor.as_ref(), record)?;
        }
        Ok(())
    }

    pub fn unresolved_worker_indices(&self) -> Result<Vec<usize>, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        let mut indices = std::collections::BTreeSet::new();
        for record in journal
            .records
            .values()
            .filter(|record| unresolved_record(record))
        {
            indices.extend(record.worker_index);
            if record.operation == "cross_project_copy" {
                indices.extend(copy_worker_indices(record));
            }
        }
        Ok(indices.into_iter().collect())
    }
    pub fn reserve_idle_close(
        &self,
        project: &str,
    ) -> Result<Option<CloseReservation>, EngineError> {
        self.reserve_close(project, false)
    }

    pub(crate) fn reserve_close(
        &self,
        project: &str,
        recover: bool,
    ) -> Result<Option<CloseReservation>, EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        if Self::busy(&journal, project, recover) || !journal.closing.insert(project.to_owned()) {
            return Ok(None);
        }
        Ok(Some(CloseReservation {
            journal: self.journal.clone(),
            project: project.into(),
        }))
    }

    pub(super) fn unresolved(&self, project: &str) -> Result<bool, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        Ok(Self::busy(&journal, project, false))
    }

    fn busy(journal: &Journal, project: &str, recover: bool) -> bool {
        journal.records.values().any(|record| {
            (record.project_id == project
                || record.destination_project_id.as_deref() == Some(project))
                && active_job(record)
                && !(recover && unresolved_record(record))
        })
    }
    pub fn status(&self, id: &str) -> Result<Value, EngineError> {
        let record = self.stored_record(id)?;
        let mut result = record.public();
        review::attach(&record, &mut result)?;
        Ok(result)
    }

    fn stored_record(&self, id: &str) -> Result<Record, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        journal
            .records
            .get(&job_id(id)?)
            .cloned()
            .ok_or(EngineError::Invalid("unknown job_id"))
    }

    /// Compute a directed closure from a confirmed native relation job.
    pub fn firmware_dependency_closure(
        &self,
        project: &str,
        id: &str,
        roots: &[String],
    ) -> Result<Value, EngineError> {
        unique_dependency_roots(roots)?;
        let record = self.stored_record(id)?;
        let spec = confirmed_relation_job(&record, project)?;
        relation_result(&record, project, id, roots, spec.link_service_evidence)
    }

    fn confirmed_project_record(&self, project: &str, id: &str) -> Result<Record, EngineError> {
        let record = self.stored_record(id)?;
        confirmed_c_export_job(&record, project)?;
        Ok(record)
    }

    async fn audit_project_artifacts(
        &self,
        record: &Record,
        transfers: &crate::transfer::Transfers,
    ) -> Result<Value, EngineError> {
        let progress = record.project_progress.as_ref().ok_or_else(storage)?;
        let checkpoint = ProjectCheckpoint::parse(&record.output)?;
        let paths = checkpoint.paths(progress)?;
        let mut artifacts = ArtifactAudit::default();
        artifacts
            .inspect_all(&paths, &checkpoint, transfers)
            .await?;
        VerificationReport::prepare(record, &checkpoint, progress, &paths, artifacts)
            .report(&record.project_id, &record.job_id.to_string())
    }

    pub async fn verify_project_analysis(
        &self,
        project: &str,
        id: &str,
        transfers: &crate::transfer::Transfers,
    ) -> Result<Value, EngineError> {
        let record = self.confirmed_project_record(project, id)?;
        let mut result = self.audit_project_artifacts(&record, transfers).await?;
        review::attach(&record, &mut result)?;
        result["job_id"] = json!(id);
        Ok(result)
    }

    pub fn discard_output(&self, id: &str, expected_sha256: &str) -> Result<Value, EngineError> {
        let id = job_id(id)?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal
            .records
            .get(&id)
            .cloned()
            .ok_or(EngineError::Invalid("unknown job_id"))?;
        confirmed_discard(&record, expected_sha256)?;
        if !record.output_discarded {
            discarded_record(&mut record);
            journal.put(record.clone())?;
        }
        Ok(record.public())
    }

    pub fn list(&self, project: &str, offset: usize, limit: usize) -> Result<Value, EngineError> {
        self.list_view(project, (offset, limit), false, None)
    }
    pub(crate) fn running_for_statistics(&self, id: &str) -> bool {
        self.journal
            .lock()
            .is_ok_and(|j| !j.failed && Self::busy(&j, id, true))
    }

    pub(crate) fn copy_summary(&self, repository: &str) -> Option<Value> {
        let journal = self.journal.lock().ok()?;
        (!journal.failed).then(|| completed_copies(&journal, repository))
    }

    pub(crate) fn list_view(
        &self,
        project: &str,
        (offset, limit): (usize, usize),
        compact: bool,
        repository: Option<&str>,
    ) -> Result<Value, EngineError> {
        if limit == 0 || limit > 100 {
            return Err(EngineError::Invalid("limit must be 1..100"));
        }
        let journal = self.journal.lock().map_err(|_| storage())?;
        let mut result = listed_job_window(&journal, project, (offset, limit), compact, repository);
        result["journal_healthy"] = json!(!journal.failed);
        result["queue_limit"] = json!(queue::PER_PROJECT);
        let usage = journal_usage(&journal);
        result
            .as_object_mut()
            .ok_or_else(storage)?
            .extend(usage.as_object().ok_or_else(storage)?.clone());
        Ok(result)
    }

    pub fn read(&self, id: &str, cursor: usize, max_bytes: usize) -> Result<Value, EngineError> {
        if max_bytes == 0 || max_bytes > MAX_READ {
            return Err(EngineError::Invalid("max_bytes must be 1..65536"));
        }
        let journal = self.journal.lock().map_err(|_| storage())?;
        let record = journal
            .records
            .get(&job_id(id)?)
            .ok_or(EngineError::Invalid("unknown job_id"))?;
        let end = job_chunk_end(record, cursor, max_bytes)?;
        Ok(json!({"job_id":id,"cursor":cursor,"next_cursor":end,
            "output":&record.output[cursor..end],
            "eof":record.state.terminal()&&end==record.output.len(),
            "state":record.state,"output_truncated":record.output_truncated,
            "output_discarded":record.output_discarded}))
    }
    pub fn cancel(&self, id: &str) -> Result<Value, EngineError> {
        let id = job_id(id)?;
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        let mut record = journal
            .records
            .get(&id)
            .cloned()
            .ok_or(EngineError::Invalid("unknown job_id"))?;
        if record.state.terminal() {
            return Ok(record.public());
        }
        let sender = journal.cancellations.get(&id).ok_or_else(storage)?.clone();
        record.cancel_requested = true;
        record.updated_at_ms = now();
        journal.put(record.clone())?;
        sender.send_replace(true);
        Ok(record.public())
    }
}
