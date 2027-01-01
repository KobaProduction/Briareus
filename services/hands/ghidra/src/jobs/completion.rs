use super::*;

#[cfg(all(test, unix))]
#[path = "completion_tests.rs"]
mod tests;

pub(super) fn partial_analysis(progress: &Progress, export_c: bool) -> bool {
    progress.stage == "finished"
        && progress.total > 0
        && progress.verified == progress.total
        && no_primary_failures(progress, export_c)
        && incomplete_secondary_evidence(progress)
}

fn no_primary_failures(p: &Progress, export_c: bool) -> bool {
    p.failed == 0
        && p.skipped == 0
        && p.firmware_failed == 0
        && p.firmware_mapping_unavailable == 0
        && p.export_incomplete == 0
        && (!export_c || p.export_complete == p.total)
        && p.functions_unknown == 0
        && p.functions_failed == 0
        && p.functions_not_attempted == 0
}

fn incomplete_secondary_evidence(p: &Progress) -> bool {
    p.recovery_incomplete > 0
        || p.uefi_typing_incomplete > 0
        || p.uefi_table_incomplete > 0
        || p.guid_discovery_incomplete > 0
        || p.guid_candidate_incomplete
        || p.dispatch_incomplete
        || p.service_evidence_incomplete
}

pub(super) fn complete_success(record: &mut Record, work: &Work, value: Value) {
    let project_job = work.project_analysis.is_some();
    let state = completion_state(record, work, &value);
    record.error_code = match state {
        State::Failed => Some("native_failure".into()),
        State::Cancelled => Some("cancelled".into()),
        State::Partial => Some("partial_result".into()),
        _ => None,
    };
    record.finish(
        state,
        if project_job { None } else { Some(value) },
        None,
        true,
    );
}

fn completion_state(record: &Record, work: &Work, value: &Value) -> State {
    if work.project_analysis.is_some() && value["cancelled"] == true {
        return State::Cancelled;
    }
    if summary_is_partial(record, work, value) {
        return State::Partial;
    }
    let failed = value.get("success") == Some(&Value::Bool(false))
        || value.get("error").is_some()
        || (work.script && value.get("success") != Some(&Value::Bool(true)));
    if failed {
        State::Failed
    } else {
        State::Succeeded
    }
}

fn summary_is_partial(record: &Record, work: &Work, value: &Value) -> bool {
    if value["event"] != "summary" || value["success"] != false || value.get("error").is_some() {
        return false;
    }
    let (Some(spec), Some(progress)) = (&work.project_analysis, &record.project_progress) else {
        return false;
    };
    partial_analysis(progress, spec.export_c)
        || (spec.export_c
            && progress.functions_succeeded > 0
            && review::finished_with_missing_functions(progress))
}

fn failure_state(record: &Record, error: &EngineError, cancelled: bool) -> State {
    let dispatched = record.state == State::Running;
    let ambiguous = dispatched && matches!(error, EngineError::OutcomeUnknown);
    if ambiguous {
        State::OutcomeUnknown
    } else if matches!(error, EngineError::Queue("cancelled")) || (cancelled && !dispatched) {
        State::Cancelled
    } else {
        State::Failed
    }
}
fn complete_failure(record: &mut Record, error: EngineError, cancelled: bool) {
    let state = failure_state(record, &error, cancelled);
    let code = match state {
        State::Cancelled => "cancelled",
        _ => error.code(),
    };
    record.error_code = Some(code.into());
    record.retryable = error.retryable() && !cancelled;
    record.read_plan = None;
    record.restored = false;
    // A verified worker recovery may have observed Running after the lease
    // dropped. Termination is known even though the operation outcome is not.
    let terminated = state != State::OutcomeUnknown || record.native_termination_confirmed;
    record.finish(state, None, Some(error.to_string()), terminated);
}

fn final_progress(record: &mut Record) {
    if let Some(progress) = record.project_progress.as_mut() {
        if record.state == State::OutcomeUnknown {
            progress.stage = "outcome_unknown".into();
        } else if record.error.is_some() {
            failed_progress(progress, record.state);
        }
    }
}

pub(super) fn finished_record(
    mut record: Record,
    work: &Work,
    result: Result<Value, EngineError>,
    cancelled: bool,
) -> Record {
    match result {
        Ok(value) => complete_success(&mut record, work, value),
        Err(error) => complete_failure(&mut record, error, cancelled),
    }
    final_progress(&mut record);
    record
}

pub(super) fn durable_prefix_event(
    record: &Record,
    progress: &Progress,
    event: &Value,
) -> Result<bool, EngineError> {
    if event["event"] != "durable_export_prefix" {
        return Ok(false);
    }
    if record.state != State::Running
        || event["path"].as_str() != progress.current_program.as_deref()
    {
        return Err(storage());
    }
    Ok(true)
}
