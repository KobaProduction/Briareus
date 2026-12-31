use super::*;

pub(super) fn stored_script_source(
    args: &StoredScriptJob,
) -> Result<crate::scripts::ScriptIdentity, EngineError> {
    if args.args.len() > 4096
        || !(1..=1800).contains(&args.timeout_seconds)
        || args.source_sha256.len() != 64
        || !args
            .source_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(EngineError::Invalid(
            "invalid stored script identity or timeout",
        ));
    }
    Ok(crate::scripts::ScriptIdentity {
        script_name: args.script_name.clone(),
        source_sha256: args.source_sha256.clone(),
    })
}

fn stored_script_request(args: &StoredScriptJob) -> NativeRequest {
    NativeRequest {
        method: Method::POST,
        path: "/run_script_inline".into(),
        query: BTreeMap::from([("program".into(), args.program.clone())]),
        body: Some(Arguments::from_iter([
            ("code".into(), json!("")),
            ("args".into(), json!(args.args)),
        ])),
        timeout: Duration::from_secs(args.timeout_seconds),
    }
}

fn behavior_request(args: &BehaviorJob, budget: u64) -> NativeRequest {
    NativeRequest {
        method: Method::GET,
        path: "/decompile_function".into(),
        query: BTreeMap::from([
            ("program".into(), args.program.clone()),
            ("functions".into(), args.actions.clone()),
            ("timeout".into(), args.timeout_seconds.to_string()),
        ]),
        body: None,
        timeout: Duration::from_secs(budget),
    }
}

pub(super) fn stored_script_work(
    args: StoredScriptJob,
    source: crate::scripts::ScriptIdentity,
) -> Result<Work, EngineError> {
    let request = stored_script_request(&args);
    Ok(Work {
        id: job_id(&args.job_id)?,
        project: args.project_id,
        program: args.program.clone(),
        script: true,
        source: Some(source),
        project_analysis: None,
        expected_generation: None,
        dependency_selection: None,
        transfers: None,
        resume: None,
        cross_copy: None,
        request,
    })
}

fn inline_script_request(args: &ScriptJob) -> NativeRequest {
    NativeRequest {
        method: Method::POST,
        path: "/run_script_inline".into(),
        query: BTreeMap::from([("program".into(), args.program.clone())]),
        body: Some(Arguments::from_iter([
            ("code".into(), json!(args.code)),
            ("args".into(), json!(args.args)),
        ])),
        timeout: Duration::from_secs(args.timeout_seconds),
    }
}

fn action_budget(args: &BehaviorJob) -> Result<u64, EngineError> {
    let count = args
        .actions
        .split(',')
        .filter(|action| !action.trim().is_empty())
        .count() as u64;
    if count == 0 || args.actions.len() > MAX_INPUT || !(1..=1800).contains(&args.timeout_seconds) {
        return Err(EngineError::Invalid("invalid action batch or timeout"));
    }
    count
        .checked_mul(args.timeout_seconds)
        .and_then(|seconds| seconds.checked_add(15))
        .filter(|seconds| *seconds <= 1815)
        .ok_or(EngineError::Invalid(
            "action batch exceeds managed job budget",
        ))
}

pub(super) fn script_work(
    args: ScriptJob,
    source: Option<crate::scripts::ScriptIdentity>,
) -> Result<Work, EngineError> {
    let request = inline_script_request(&args);
    Ok(Work {
        id: job_id(&args.job_id)?,
        project: args.project_id,
        program: args.program,
        request,
        script: true,
        source,
        project_analysis: None,
        expected_generation: None,
        dependency_selection: None,
        transfers: None,
        resume: None,
        cross_copy: None,
    })
}

pub(super) fn validate_script(args: &ScriptJob) -> Result<(), EngineError> {
    if args.code.trim().is_empty()
        || args.code.len() > MAX_INPUT
        || args.args.len() > 4096
        || !(1..=1800).contains(&args.timeout_seconds)
    {
        return Err(EngineError::Invalid(
            "invalid script source, args or timeout",
        ));
    }
    Ok(())
}

pub(super) fn behavior_work(args: BehaviorJob) -> Result<Work, EngineError> {
    let budget = action_budget(&args)?;
    let request = behavior_request(&args, budget);
    Ok(Work {
        id: job_id(&args.job_id)?,
        project: args.project_id,
        program: args.program,
        request,
        script: false,
        source: None,
        project_analysis: None,
        expected_generation: None,
        dependency_selection: None,
        transfers: None,
        resume: None,
        cross_copy: None,
    })
}

pub(super) fn confirmed_script_code(
    transfers: &crate::transfer::Transfers,
    work: &Work,
    source: &crate::scripts::ScriptIdentity,
) -> Result<String, EngineError> {
    let snapshot = transfers.read_script(&work.project, &source.script_name)?;
    if snapshot.identity != *source {
        return Err(EngineError::Invalid(
            "stored script source SHA-256 differs from reviewed source",
        ));
    }
    Ok(snapshot.code)
}

pub(super) fn apply_script_code(work: &mut Work, code: String) {
    work.request
        .body
        .as_mut()
        .expect("script body")
        .insert("code".into(), json!(code));
}
