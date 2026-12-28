use super::*;

fn confirmed_program_selection(value: &Value, program: &str) -> Result<(), EngineError> {
    let list = value
        .get("programs")
        .and_then(Value::as_array)
        .ok_or(EngineError::InvalidResponse)?;
    let count = list
        .iter()
        .filter(|item| {
            item["name"].as_str() == Some(program) || item["path"].as_str() == Some(program)
        })
        .count();
    if count != 1 {
        return Err(EngineError::Invalid("select exactly one open program"));
    }
    Ok(())
}

pub(super) async fn checked_program_for_job(
    lease: &mut ProjectLease<'_>,
    program: &str,
) -> Result<(), EngineError> {
    let programs = lease
        .request(crate::projects::ProjectCall {
            method: Method::GET,
            path: "/list_open_programs",
            query: &BTreeMap::new(),
            body: None,
            timeout: Duration::from_secs(30),
        })
        .await?;
    confirmed_program_selection(&programs, program)
}

pub(super) fn selected_analysis(work: &Work) -> Result<ProjectAnalysisJob, EngineError> {
    let mut selected = work
        .project_analysis
        .clone()
        .ok_or(EngineError::Invalid("project analysis scope required"))?;
    if let Some(scope) = &work.dependency_selection {
        selected.program_paths = scope.program_paths.clone();
    }
    Ok(selected)
}

pub(super) fn confirmed_output_digest(record: &Record) -> Result<(), EngineError> {
    if record.output.len() != record.output_bytes
        || format!("{:x}", Sha256::digest(record.output.as_bytes())) != record.output_sha256
    {
        return Err(storage());
    }
    Ok(())
}

pub(super) fn unique_dependency_roots(roots: &[String]) -> Result<(), EngineError> {
    if roots.is_empty()
        || roots.len() > project_analysis::MAX_PROGRAMS
        || roots.iter().any(|root| !project_analysis::valid_path(root))
        || roots
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != roots.len()
    {
        return Err(EngineError::Invalid(
            "Unique exact dependency root paths required",
        ));
    }
    Ok(())
}

pub(super) fn confirmed_relation_job<'a>(
    record: &'a Record,
    project: &str,
) -> Result<&'a ProjectAnalysisJob, EngineError> {
    let spec = record
        .project_spec
        .as_ref()
        .filter(|spec| spec.link_guid_candidates)
        .ok_or(EngineError::Invalid(
            "A managed native relation job is required",
        ))?;
    if !spec.refresh_link_paths.is_empty() || !confirmed_relation_state(record, project, spec) {
        return Err(EngineError::Invalid(
            "Confirmed retained relation evidence for selected project required",
        ));
    }
    confirmed_output_digest(record)?;
    Ok(spec)
}

pub(super) fn confirmed_c_export_job(record: &Record, project: &str) -> Result<(), EngineError> {
    let spec = record
        .project_spec
        .as_ref()
        .filter(|spec| spec.export_c)
        .ok_or(EngineError::Invalid(
            "C-export project analysis job required",
        ))?;
    if record.project_id != project || spec.project_id != project {
        return Err(EngineError::Invalid(
            "job does not belong to selected project",
        ));
    }
    if !confirmed_export_state(record, project, spec) {
        return Err(EngineError::Invalid(
            "verification requires retained, confirmed terminal job output",
        ));
    }
    confirmed_output_digest(record)
}

pub(super) fn relation_result(
    record: &Record,
    project: &str,
    id: &str,
    roots: &[String],
    include_service: bool,
) -> Result<Value, EngineError> {
    let mut result = crate::project_relations::dependency_closure(
        &record.output,
        record.project_progress.as_ref().ok_or_else(storage)?,
        roots,
        include_service,
    )?;
    result["job_id"] = json!(id);
    result["project_id"] = json!(project);
    result["journal_sha256"] = json!(record.output_sha256);
    result["source_job_state"] = json!(record.state);
    result["read_only_partial_graph"] = json!(record.state != State::Succeeded);
    if record.state != State::Succeeded {
        result["complete_for_recorded_graph"] = json!(false);
        result["warning"] = json!(
            "Incomplete semantic evidence. Only retained verified edges are shown. Missing edges do not establish absence."
        );
    }
    Ok(result)
}

pub(super) fn confirmed_closure_paths(
    closure: &Value,
    spec: &ProjectAnalysisJob,
) -> Result<Vec<String>, EngineError> {
    require_complete_graph(closure, spec)?;
    closure[closure_field(spec)]
        .as_array()
        .ok_or(EngineError::InvalidResponse)?
        .iter()
        .map(|row| {
            row.as_str()
                .map(str::to_owned)
                .ok_or(EngineError::InvalidResponse)
        })
        .collect()
}

fn require_complete_graph(closure: &Value, spec: &ProjectAnalysisJob) -> Result<(), EngineError> {
    if closure["read_only_partial_graph"] != false || closure["complete_for_recorded_graph"] != true
    {
        return Err(EngineError::Invalid(
            "Partial graph is read-only and cannot select a new job",
        ));
    }
    if spec.include_conditional_dependencies && closure["service_evidence_included"] != true {
        return Err(EngineError::Invalid(
            "Selected relation job lacks conditional service evidence",
        ));
    }
    Ok(())
}

pub(super) fn validate_closure_paths(
    paths: &[String],
    spec: &ProjectAnalysisJob,
) -> Result<(), EngineError> {
    if paths.is_empty()
        || paths.len() > spec.max_programs
        || paths.iter().any(|path| {
            !project_analysis::valid_path(path)
                || path == "/"
                || (spec.folder != "/" && !path.starts_with(&format!("{}/", spec.folder)))
        })
    {
        return Err(EngineError::Invalid(
            "Dependency closure exceeds selected folder or program limit",
        ));
    }
    Ok(())
}

pub(super) fn frozen_dependency_selection(
    spec: &ProjectAnalysisJob,
    closure: &Value,
    source: &str,
    paths: Vec<String>,
) -> Result<DependencySelection, EngineError> {
    let selected = DependencySelection {
        source_job_id: source.into(),
        source_journal_sha256: closure["journal_sha256"]
            .as_str()
            .ok_or(EngineError::InvalidResponse)?
            .into(),
        source_scope_sha256: closure["scope_sha256"]
            .as_str()
            .ok_or(EngineError::InvalidResponse)?
            .into(),
        roots: spec.dependency_roots.clone(),
        program_paths: paths,
        include_conditional_dependencies: spec.include_conditional_dependencies,
    };
    if !selected.valid_for(spec) {
        return Err(EngineError::InvalidResponse);
    }
    Ok(selected)
}
