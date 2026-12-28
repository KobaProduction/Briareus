use super::*;

fn required_stages_ok(
    record: &Record,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    record.state == State::Succeeded
        && checkpoint
            .summary
            .as_ref()
            .is_some_and(|s| s["success"] == true)
        && progress.verified == planned
        && progress.failed == 0
        && progress.skipped == 0
        && firmware_stages_ok(progress)
}

fn firmware_stages_ok(progress: &Progress) -> bool {
    progress.firmware_failed == 0
        && progress.firmware_mapping_unavailable == 0
        && progress.recovery_incomplete == 0
        && progress.uefi_typing_incomplete == 0
        && progress.uefi_table_incomplete == 0
        && progress.guid_discovery_incomplete == 0
        && !progress.guid_candidate_incomplete
        && !progress.dispatch_incomplete
        && !progress.service_evidence_incomplete
}

fn confirmed_uefi_stages(
    spec: &ProjectAnalysisJob,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    (!spec.apply_uefi_types
        || progress.uefi_typing_verified == planned
            && checkpoint
                .verified
                .values()
                .all(|row| row["uefi_typing"]["complete"] == true))
        && (!spec.propagate_uefi_tables
            || progress.uefi_table_verified == planned
                && checkpoint
                    .verified
                    .values()
                    .all(|row| row["uefi_tables"]["complete"] == true))
}

fn confirmed_guid_stages(
    spec: &ProjectAnalysisJob,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    (!spec.discover_uefi_guids
        || progress.guid_discovery_verified == planned
            && checkpoint
                .verified
                .values()
                .all(|row| row["guid_discovery"]["complete"] == true))
        && (!spec.link_guid_candidates
            || checkpoint
                .relation_summary
                .as_ref()
                .is_some_and(|row| row["complete"] == true))
}

fn confirmed_recovery_stage(spec: &ProjectAnalysisJob, checkpoint: &ProjectCheckpoint) -> bool {
    !(spec.recover_direct_calls || spec.recover_functions)
        || checkpoint
            .verified
            .values()
            .all(|row| row["direct_call_recovery"]["converged"] == true)
}

fn optional_stages_ok(
    spec: &ProjectAnalysisJob,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    confirmed_uefi_stages(spec, checkpoint, progress, planned)
        && confirmed_guid_stages(spec, checkpoint, progress, planned)
        && confirmed_recovery_stage(spec, checkpoint)
}

pub(super) fn confirmed_prior_scope(previous: &Record, args: &ProjectAnalysisJob) -> bool {
    previous.project_id == args.project_id
        && previous.state.terminal()
        && previous.native_termination_confirmed
        && !previous.output_discarded
        && previous.dependency_selection.is_some() == args.dependency_job_id.is_some()
        && previous
            .project_spec
            .as_ref()
            .is_some_and(|spec| matching_export_scope(spec, args))
}
fn matching_export_scope(spec: &ProjectAnalysisJob, args: &ProjectAnalysisJob) -> bool {
    spec.export_c
        && spec.folder == args.folder
        && spec.firmware_sha256 == args.firmware_sha256
        && spec.firmware_existing_folder == args.firmware_existing_folder
        && spec.repair_compact_pe_mappings == args.repair_compact_pe_mappings
        && spec.dependency_job_id == args.dependency_job_id
        && spec.dependency_roots == args.dependency_roots
        && spec.include_conditional_dependencies == args.include_conditional_dependencies
}

pub(super) struct VerificationReport<'a> {
    record: &'a Record,
    spec: &'a ProjectAnalysisJob,
    checkpoint: &'a ProjectCheckpoint,
    artifacts: ArtifactAudit,
    planned: usize,
    complete_c: bool,
    stages: bool,
    firmware: bool,
}

fn confirmed_requested_stages(
    record: &Record,
    checkpoint: &ProjectCheckpoint,
    progress: &Progress,
    planned: usize,
) -> bool {
    let spec = record
        .project_spec
        .as_ref()
        .expect("confirmed C-export spec");
    required_stages_ok(record, checkpoint, progress, planned)
        && optional_stages_ok(spec, checkpoint, progress, planned)
}
impl<'a> VerificationReport<'a> {
    pub(super) fn prepare(
        record: &'a Record,
        checkpoint: &'a ProjectCheckpoint,
        progress: &Progress,
        paths: &std::collections::BTreeSet<String>,
        artifacts: ArtifactAudit,
    ) -> Self {
        let spec = record
            .project_spec
            .as_ref()
            .expect("confirmed C-export spec");
        let planned = paths.len();
        let firmware = checkpoint.firmware_verified(spec, progress, paths);
        let complete_c = artifacts.complete_c(planned, progress);
        let stages = confirmed_requested_stages(record, checkpoint, progress, planned);
        Self {
            record,
            spec,
            checkpoint,
            artifacts,
            planned,
            complete_c,
            stages,
            firmware,
        }
    }

    fn state(&self, project: &str, id: &str) -> Value {
        json!({"job_id":id,"project_id":project,"job_state":self.record.state,
            "journal_verified":true,"native_termination_confirmed":true,
            "planned_programs":self.planned,
            "verified_programs":self.checkpoint.verified.len(),
            "complete_c_coverage":self.complete_c,
            "all_requested_stages_succeeded":self.stages,
            "firmware_source_scope_verified":self.spec.firmware_sha256
                .as_ref().map(|_|self.firmware),
            "complete_requested_scope":self.complete_c&&self.stages&&self.firmware,
            "corpus_complete":false,"current_native_state_verified":false,
            "verification":"historical durable checkpoint and native C artifact readback; not current program state or complete semantic recovery"})
    }

    fn artifacts(&self) -> Value {
        json!({"artifacts_verified":self.artifacts.verified,
            "artifacts_unverified":self.planned-self.artifacts.verified,
            "functions_verified":self.artifacts.functions,
            "external_without_local_body":self.artifacts.external,
            "export_bytes_verified":self.artifacts.bytes,
            "problem_samples":self.artifacts.problems,
            "problem_samples_truncated":self.planned-self.artifacts.verified>32})
    }

    pub(super) fn report(&self, project: &str, id: &str) -> Result<Value, EngineError> {
        let mut result = self.state(project, id);
        let artifacts = self.artifacts();
        result
            .as_object_mut()
            .ok_or_else(storage)?
            .extend(artifacts.as_object().ok_or_else(storage)?.clone());
        Ok(result)
    }
}

pub(super) fn confirmed_relation_state(
    record: &Record,
    project: &str,
    spec: &ProjectAnalysisJob,
) -> bool {
    record.project_id == project
        && spec.project_id == project
        && (record.state == State::Succeeded
            || review::warning_only(record)
            || review::incomplete_export(record))
        && record.native_termination_confirmed
        && !record.output_discarded
        && !record.output_truncated
}

pub(super) fn confirmed_export_state(
    record: &Record,
    project: &str,
    spec: &ProjectAnalysisJob,
) -> bool {
    record.project_id == project
        && spec.project_id == project
        && record.state.terminal()
        && record.native_termination_confirmed
        && !record.output_discarded
        && !record.output_truncated
}

pub(super) fn closure_field(spec: &ProjectAnalysisJob) -> &'static str {
    if spec.include_conditional_dependencies {
        "dependency_paths"
    } else {
        "native_import_paths"
    }
}

pub(super) fn confirmed_lease_result(
    lease: &ProjectLease<'_>,
    result: Result<Value, EngineError>,
) -> Result<Value, EngineError> {
    if lease.confirmed() {
        result
    } else {
        Err(EngineError::OutcomeUnknown)
    }
}
