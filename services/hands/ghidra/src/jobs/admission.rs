use super::*;

pub(super) fn active_job(record: &Record) -> bool {
    !record.state.terminal()
        || record.state == State::OutcomeUnknown && !record.native_termination_confirmed
}

pub(super) fn capacity_reserved(journal: &Journal, work: &Work) -> bool {
    let retained = journal
        .records
        .values()
        .filter(|record| !record.output_discarded)
        .count();
    let budget = journal
        .records
        .values()
        .map(Record::output_budget)
        .sum::<usize>()
        .saturating_add(output_limit(work.project_analysis.as_ref()));
    journal.records.len() >= journal.limits.identities
        || journal
            .limits
            .retained
            .is_some_and(|limit| retained >= limit)
        || budget > journal.limits.output_bytes
}

fn admit_job_capacity(journal: &Journal, work: &Work) -> Result<(), EngineError> {
    if capacity_reserved(journal, work) {
        return Err(EngineError::Queue("retention_limit"));
    }
    Ok(())
}

pub(super) fn record_has_conflicting_project(
    record: &Record,
    source: &str,
    destination: Option<&str>,
) -> bool {
    let current = record.project_id.as_str();
    let other = record.destination_project_id.as_deref();
    current == source
        || other == Some(source)
        || destination.is_some_and(|target| target == current || other == Some(target))
}

fn admit_work(journal: &Journal, work: &Work) -> Result<(), EngineError> {
    if journal.stopping {
        return Err(EngineError::Queue("shutting_down"));
    }
    admit_job_capacity(journal, work)?;
    queue::admit(journal, work)
}

pub(super) fn validate_work(work: &Work) -> Result<(), EngineError> {
    if work.project.trim().is_empty()
        || (work.project_analysis.is_none() && work.program.trim().is_empty())
        || work.program.len() > 4096
    {
        return Err(EngineError::Invalid("project_id and program required"));
    }
    validate_copy_work(work)
}
fn validate_copy_work(work: &Work) -> Result<(), EngineError> {
    if let Some(copy) = &work.cross_copy {
        validate_copy_spec(copy)?;
        if copy.source_project_id != work.project
            || copy.source_program_path != work.program
            || work.transfers.is_none()
            || work.project_analysis.is_some()
        {
            return Err(EngineError::Invalid("Invalid managed cross-project copy"));
        }
    }
    Ok(())
}

fn accepted_record(work: &Work, fingerprint: String) -> Record {
    let mut record = base_record(work, fingerprint);
    record.script_source = work.source.clone();
    record.project_spec = work.project_analysis.clone();
    record.dependency_selection = work.dependency_selection.clone();
    record.transfer_spec = work.cross_copy.clone();
    record.destination_project_id = work
        .cross_copy
        .as_ref()
        .map(|spec| spec.destination_project_id.clone());
    record.project_progress = work.project_analysis.as_ref().map(|_| Progress {
        stage: "accepted".into(),
        ..Default::default()
    });
    record
}

pub(super) fn work_operation(work: &Work) -> &'static str {
    if work.cross_copy.is_some() {
        "cross_project_copy"
    } else if work.project_analysis.is_some() {
        "project_analysis"
    } else if work.script {
        "script"
    } else {
        "behavior"
    }
}

fn base_record(work: &Work, fingerprint: String) -> Record {
    let operation = work_operation(work).into();
    Record {
        job_id: work.id,
        fingerprint,
        project_id: work.project.clone(),
        program: work.program.clone(),
        operation,
        created_at_ms: now(),
        updated_at_ms: now(),
        ..Default::default()
    }
}

impl Jobs {
    pub async fn start_script(
        &self,
        pool: &ProjectPool,
        args: ScriptJob,
    ) -> Result<Value, EngineError> {
        self.start_script_source(pool, args, None).await
    }

    fn saved_script(&self, work: &Work) -> Result<Option<Value>, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        journal
            .records
            .get(&work.id)
            .map(|record| identical_job(record, &work.fingerprint()?))
            .transpose()
    }

    pub async fn start_stored_script(
        &self,
        pool: &ProjectPool,
        args: StoredScriptJob,
        transfers: &crate::transfer::Transfers,
    ) -> Result<Value, EngineError> {
        if !self.scripts {
            return Err(EngineError::Invalid("managed script execution is disabled"));
        }
        let source = stored_script_source(&args)?;
        let mut work = stored_script_work(args, source.clone())?;
        if let Some(record) = self.saved_script(&work)? {
            return Ok(record);
        }
        let code = confirmed_script_code(transfers, &work, &source)?;
        apply_script_code(&mut work, code);
        self.start(pool, work).await
    }

    async fn start_script_source(
        &self,
        pool: &ProjectPool,
        args: ScriptJob,
        source: Option<crate::scripts::ScriptIdentity>,
    ) -> Result<Value, EngineError> {
        if !self.scripts {
            return Err(EngineError::Invalid("managed script execution is disabled"));
        }
        validate_script(&args)?;
        self.start(pool, script_work(args, source)?).await
    }

    pub async fn start_behavior(
        &self,
        pool: &ProjectPool,
        args: BehaviorJob,
    ) -> Result<Value, EngineError> {
        self.start(pool, behavior_work(args)?).await
    }

    pub async fn start_project_analysis(
        &self,
        pool: &ProjectPool,
        args: ProjectAnalysisJob,
    ) -> Result<Value, EngineError> {
        self.start_project_analysis_with_export(pool, args, None)
            .await
    }

    // Omitted firmware stages on a UUID retry must retain the original plan,
    // even after an engine upgrade. saved_analysis still checks the full fingerprint.
    pub(crate) fn saved_firmware_plan(
        &self,
        spec: &ProjectAnalysisJob,
    ) -> Result<Option<ProjectAnalysisJob>, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        Ok(journal
            .records
            .get(&job_id(&spec.job_id)?)
            .and_then(|record| record.project_spec.as_ref())
            .filter(|prior| {
                prior.project_id == spec.project_id && prior.firmware_sha256 == spec.firmware_sha256
            })
            .cloned())
    }

    fn saved_analysis(
        &self,
        work: &mut Work,
        args: &ProjectAnalysisJob,
    ) -> Result<Option<Value>, EngineError> {
        let journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        if let Some(record) = journal.records.get(&work.id) {
            return identical_job(record, &work.fingerprint()?).map(Some);
        }
        if let Some(saved) = prior_resume_data(&journal, args)? {
            work.dependency_selection = saved.selection;
            work.resume = Some(saved.plan);
        }
        Ok(None)
    }

    pub async fn start_project_analysis_with_export(
        &self,
        pool: &ProjectPool,
        args: ProjectAnalysisJob,
        transfers: Option<crate::transfer::Transfers>,
    ) -> Result<Value, EngineError> {
        self.start_analysis_in_session(pool, args, transfers, None)
            .await
    }

    pub(crate) async fn start_analysis_in_session(
        &self,
        pool: &ProjectPool,
        args: ProjectAnalysisJob,
        transfers: Option<crate::transfer::Transfers>,
        generation: Option<String>,
    ) -> Result<Value, EngineError> {
        let id = validate_analysis_request(&args, transfers.is_some())?;
        let mut work = analysis_work(&args, id, transfers);
        if let Some(existing) = self.saved_analysis(&mut work, &args)? {
            return Ok(existing);
        }
        work.expected_generation = generation;
        work.check_session(pool)?;
        if args.dependency_job_id.is_some() && work.dependency_selection.is_none() {
            work.dependency_selection = Some(self.resolve_dependency_selection(&args)?);
        }
        self.start(pool, work).await
    }

    fn resolve_dependency_selection(
        &self,
        spec: &ProjectAnalysisJob,
    ) -> Result<DependencySelection, EngineError> {
        let source = spec.dependency_job_id.as_ref().ok_or(EngineError::Invalid(
            "A confirmed relation job must be selected",
        ))?;
        let closure =
            self.firmware_dependency_closure(&spec.project_id, source, &spec.dependency_roots)?;
        let paths = confirmed_closure_paths(&closure, spec)?;
        validate_closure_paths(&paths, spec)?;
        frozen_dependency_selection(spec, &closure, source, paths)
    }

    fn require_open_projects(journal: &Journal, work: &Work) -> Result<(), EngineError> {
        if journal.closing.contains(&work.project)
            || work
                .cross_copy
                .as_ref()
                .is_some_and(|copy| journal.closing.contains(&copy.destination_project_id))
        {
            return Err(EngineError::CallerRejected("Project is closing".into()));
        }
        Ok(())
    }

    fn record_admission(
        &self,
        work: &Work,
        fingerprint: String,
        sender: watch::Sender<bool>,
    ) -> Result<Admission, EngineError> {
        let mut journal = self.journal.lock().map_err(|_| storage())?;
        if journal.failed {
            return Err(storage());
        }
        if let Some(record) = journal.records.get(&work.id) {
            return Ok(Admission::Existing(identical_job(record, &fingerprint)?));
        }
        Self::require_open_projects(&journal, work)?;
        admit_work(&journal, work)?;
        let mut record = accepted_record(work, fingerprint);
        journal.sequence = journal.sequence.checked_add(1).ok_or_else(storage)?;
        record.sequence = journal.sequence;
        record.read_plan = queue::ReadPlan::from_work(work);
        journal.put(record.clone())?;
        journal.cancellations.insert(work.id, sender);
        Ok(Admission::New(Box::new(record)))
    }

    pub(super) async fn start(&self, pool: &ProjectPool, work: Work) -> Result<Value, EngineError> {
        validate_work(&work)?;
        let fingerprint = work.fingerprint()?;
        let (sender, receiver) = watch::channel(false);
        let record = match self.record_admission(&work, fingerprint, sender)? {
            Admission::Existing(value) => return Ok(value),
            Admission::New(record) => *record,
        };
        let jobs = self.clone();
        let pool = pool.clone();
        tokio::spawn(async move {
            jobs.execute(pool, work, receiver).await;
        });
        Ok(record.public())
    }
}
