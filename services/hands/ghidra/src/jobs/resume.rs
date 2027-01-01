use super::*;

#[derive(Default)]
struct ExportRecords {
    scope: Option<String>,
    programs: BTreeMap<String, Value>,
}

pub(super) struct SavedAnalysis {
    pub(super) plan: ResumePlan,
    pub(super) selection: Option<DependencySelection>,
}

fn resume_event(
    event: Value,
    scope: &mut Option<String>,
    programs: &mut BTreeMap<String, Value>,
) -> Result<(), EngineError> {
    if event["event"] == "inventory" {
        *scope = event["scope_sha256"].as_str().map(str::to_owned);
    } else if matches!(
        event["event"].as_str(),
        Some("program_verified" | "program_export_checkpoint")
    ) && event["export"].is_object()
    {
        let path = event["path"].as_str().ok_or_else(storage)?.to_owned();
        if programs.insert(path, event["export"].clone()).is_some() {
            return Err(storage());
        }
    }
    Ok(())
}

pub(super) fn failed_progress(progress: &mut Progress, state: State) {
    progress.stage = if state == State::Cancelled {
        "cancelled"
    } else {
        "failed"
    }
    .into();
    if progress.current_program.is_some() {
        progress.failed += 1;
    }
}

fn resume_records(output: &str) -> Result<ExportRecords, EngineError> {
    let mut records = ExportRecords::default();
    for line in output.lines() {
        let event: Value = serde_json::from_str(line).map_err(|_| storage())?;
        resume_event(event, &mut records.scope, &mut records.programs)?;
    }
    Ok(records)
}

impl ExportRecords {
    fn apply_prefix(&mut self, previous: &Record) -> Result<(), EngineError> {
        if let Some(prefix) = &previous.durable_export {
            let path = prefix["path"].as_str().ok_or_else(storage)?.to_owned();
            self.programs
                .entry(path)
                .or_insert_with(|| prefix["export"].clone());
        }
        Ok(())
    }
}

fn resume_plan(previous: &Record, args: &ProjectAnalysisJob) -> Result<ResumePlan, EngineError> {
    if !confirmed_prior_scope(previous, args) {
        return Err(EngineError::Invalid(
            "Resume requires a confirmed terminal C-export job of the same project and scope",
        ));
    }
    let mut records = resume_records(&previous.output)?;
    records.apply_prefix(previous)?;
    Ok(ResumePlan {
        scope_sha256: records
            .scope
            .ok_or(EngineError::Invalid("Resume inventory not available"))?,
        programs: records.programs,
    })
}

pub(super) fn identical_job(record: &Record, fingerprint: &str) -> Result<Value, EngineError> {
    if record.fingerprint != fingerprint {
        return Err(EngineError::Invalid(
            "job_id already belongs to different arguments",
        ));
    }
    Ok(record.public())
}

fn analysis_inventory_request(args: &ProjectAnalysisJob) -> NativeRequest {
    NativeRequest {
        method: Method::GET,
        path: "/list_project_files".into(),
        query: BTreeMap::from([("folder".into(), args.folder.clone())]),
        body: None,
        timeout: Duration::from_secs(args.timeout_seconds),
    }
}

pub(super) fn analysis_work(
    args: &ProjectAnalysisJob,
    id: Uuid,
    transfers: Option<crate::transfer::Transfers>,
) -> Work {
    Work {
        id,
        project: args.project_id.clone(),
        program: String::new(),
        request: analysis_inventory_request(args),
        script: false,
        source: None,
        project_analysis: Some(args.clone()),
        expected_generation: None,
        dependency_selection: None,
        transfers,
        resume: None,
        cross_copy: None,
    }
}

pub(super) fn validate_analysis_request(
    args: &ProjectAnalysisJob,
    transfers: bool,
) -> Result<Uuid, EngineError> {
    args.validate()?;
    if (args.export_c || args.firmware_sha256.is_some()) && !transfers {
        return Err(EngineError::Invalid(
            "Project C export or firmware import requires a configured Server workspace",
        ));
    }
    let id = job_id(&args.job_id)?;
    if args
        .resume_from
        .as_ref()
        .is_some_and(|prior| job_id(prior).ok() == Some(id))
    {
        return Err(EngineError::Invalid("Resume requires a new job UUID"));
    }
    Ok(id)
}

fn prior_record<'a>(
    journal: &'a Journal,
    args: &ProjectAnalysisJob,
) -> Result<Option<&'a Record>, EngineError> {
    let Some(prior) = &args.resume_from else {
        return Ok(None);
    };
    let previous = journal
        .records
        .get(&job_id(prior)?)
        .ok_or(EngineError::Invalid("Unknown resume job"))?;
    Ok(Some(previous))
}

pub(super) fn checkpoint_record(
    record: &mut Record,
    progress: &Progress,
    event: Value,
) -> Result<(), EngineError> {
    if durable_prefix_event(record, progress, &event)? {
        record.durable_export = Some(event);
    } else {
        if matches!(
            event["event"].as_str(),
            Some("program_verified" | "program_export_checkpoint")
        ) && record
            .durable_export
            .as_ref()
            .is_some_and(|prefix| prefix["path"] == event["path"])
        {
            record.durable_export = None;
        }
        record.append_project_event(&event)?;
        record.project_progress = Some(progress.clone());
    }
    record.updated_at_ms = now();
    Ok(())
}

pub(super) fn confirmed_discard(record: &Record, expected: &str) -> Result<(), EngineError> {
    if !record.state.terminal() || !record.native_termination_confirmed {
        return Err(EngineError::Invalid(
            "job is active or native termination unconfirmed",
        ));
    }
    if record.output_sha256 != expected {
        return Err(EngineError::Invalid(
            "output SHA-256 does not match job status",
        ));
    }
    Ok(())
}

pub(super) fn discarded_record(record: &mut Record) {
    record.output.clear();
    record.output_discarded = true;
    record.durable_export = None;
    record.updated_at_ms = now();
}

pub(super) fn analysis_export_context<'a>(
    work: &'a Work,
    cancel: &'a watch::Receiver<bool>,
) -> Result<Option<ExportContext<'a>>, EngineError> {
    let spec = work
        .project_analysis
        .as_ref()
        .ok_or(EngineError::Invalid("project analysis scope required"))?;
    if !spec.export_c {
        return Ok(None);
    }
    Ok(Some(ExportContext {
        transfers: work.transfers.as_ref().ok_or(EngineError::Configuration)?,
        job_id: work.id,
        resume: work.resume.as_ref(),
        cancel,
    }))
}

pub(super) fn worker_pending_records(journal: &Journal, index: usize) -> Vec<Record> {
    journal
        .records
        .values()
        // A managed task drops its worker lease before persisting completion.
        // Preserve the supervisor proof even if that journal write is still pending.
        .filter(|record| {
            record.worker_index == Some(index)
                && record.operation != "cross_project_copy"
                && (unresolved_record(record)
                    || (record.state == State::Running
                        && record.worker_pid.is_some()
                        && !record.native_termination_confirmed))
        })
        .cloned()
        .collect()
}

fn prior_scope_result(
    previous: &Record,
    args: &ProjectAnalysisJob,
) -> Result<SavedAnalysis, EngineError> {
    let plan = resume_plan(previous, args)?;
    let selection = previous.dependency_selection.clone();
    if selection
        .as_ref()
        .is_some_and(|scope| !scope.valid_for(args))
    {
        return Err(EngineError::Invalid("Saved dependency selection differs"));
    }
    Ok(SavedAnalysis { plan, selection })
}

pub(super) fn prior_resume_data(
    journal: &Journal,
    args: &ProjectAnalysisJob,
) -> Result<Option<SavedAnalysis>, EngineError> {
    prior_record(journal, args)?
        .map(|previous| prior_scope_result(previous, args))
        .transpose()
}
