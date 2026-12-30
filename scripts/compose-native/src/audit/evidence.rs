use super::*;

pub(super) fn config_errors(app: &Application, owner: Option<&Owner>) -> Findings {
    let mut errors = source_location_errors(app);
    errors.extend(watch_path_error(app, owner));
    append_deployment_config_errors(app, &mut errors);
    errors
}

pub(super) fn source_location_errors(app: &Application) -> Findings {
    let mut errors = Vec::new();
    if app.git_branch.as_deref() != Some("v1") {
        errors.push("wrong_branch");
    }
    if app.docker_compose_location.as_deref() != Some("/docker-compose.coolify.yaml") {
        errors.push("wrong_compose_location");
    }
    errors
}

fn watch_path_error(app: &Application, owner: Option<&Owner>) -> Option<&'static str> {
    match owner {
        None => Some("unknown_source_owner"),
        Some(owner) if !rules_match(app, owner) => Some("wrong_watch_paths"),
        _ => None,
    }
}

fn rules_match(app: &Application, owner: &Owner) -> bool {
    watch::Rules::from_owner(owner, app.watch_profile)
        .is_some_and(|rules| app.watch_paths.as_deref() == Some(rules.text().as_str()))
}

fn append_deployment_config_errors(app: &Application, errors: &mut Findings) {
    if app.is_auto_deploy_enabled == Some(false) {
        errors.push("auto_deploy_disabled");
    }
    if !correct_repository(app) {
        errors.push("wrong_repository");
    }
    if app.environment_id.is_none() || app.destination_id.is_none() {
        errors.push("missing_node_identity");
    }
}

struct WebhookEvidence {
    direct: bool,
    possible: bool,
    automatic: Option<bool>,
    webhook: bool,
    complete: bool,
    finished: bool,
}

pub(super) fn history_report(
    history: Option<&History>,
    changes: &Changes,
    impact: &SourceImpact,
    automatic: Option<bool>,
) -> (Findings, Findings, Vec<Value>) {
    let Some(history) = history else {
        return (vec![], vec!["history_unavailable"], vec![]);
    };
    let release = release_deployments(history, &changes.head);
    let evidence = webhook_evidence(history, &release, impact, automatic);
    let (errors, unknown) = webhook_findings(evidence);
    let observed = release
        .iter()
        .map(|d| json!({"status":d.status,"cause":d.cause()}))
        .collect();
    (errors, unknown, observed)
}

fn webhook_evidence(
    history: &History,
    release: &[&Deployment],
    impact: &SourceImpact,
    automatic: Option<bool>,
) -> WebhookEvidence {
    let webhook = release.iter().any(|d| d.is_webhook == Some(true));
    WebhookEvidence {
        direct: impact.direct,
        possible: impact.possible,
        automatic,
        webhook,
        complete: history.complete == Some(true),
        finished: impact.direct && webhook && finished_webhook(release),
    }
}

fn release_deployments<'a>(history: &'a History, head: &str) -> Vec<&'a Deployment> {
    history
        .deployments
        .iter()
        .filter(|d| d.commit.as_deref() == Some(head))
        .collect()
}

fn finished_webhook(release: &[&Deployment]) -> bool {
    release
        .iter()
        .any(|d| d.is_webhook == Some(true) && d.status.as_deref() == Some("finished"))
}

fn webhook_findings(evidence: WebhookEvidence) -> (Findings, Findings) {
    let mut errors = vec![];
    let mut unknown = vec![];
    if evidence.webhook && !evidence.possible {
        errors.push("unexpected_webhook");
    }
    if evidence.direct && !evidence.webhook {
        if evidence.complete && evidence.automatic == Some(true) {
            errors.push("missing_expected_webhook");
        } else {
            unknown.push("expected_webhook_not_verified");
        }
    }
    append_history_uncertainty(&evidence, &mut unknown);
    (errors, unknown)
}

fn append_history_uncertainty(evidence: &WebhookEvidence, unknown: &mut Findings) {
    if evidence.direct && evidence.webhook && !evidence.finished {
        unknown.push("expected_deployment_not_finished");
    }
    if evidence.possible && !evidence.direct {
        unknown.push("range_only_watch_match");
    }
    if !evidence.complete {
        unknown.push("history_not_proven_complete");
    }
}

fn identity_set(items: &[Identity]) -> Result<BTreeSet<(&str, &str)>> {
    ensure!(!items.is_empty(), "Empty runtime identity");
    let mut containers = BTreeSet::new();
    let mut pairs = BTreeSet::new();
    for item in items {
        ensure!(
            !item.container_id.trim().is_empty() && !item.image_id.trim().is_empty(),
            "Empty container or image ID"
        );
        ensure!(
            containers.insert(item.container_id.as_str()),
            "Duplicate runtime container identity"
        );
        pairs.insert((item.container_id.as_str(), item.image_id.as_str()));
    }
    Ok(pairs)
}

type RuntimeFindings = (Findings, Findings, Option<bool>);

pub(super) fn runtime_report(
    runtime: Option<&Runtime>,
    affected: bool,
    expected: Option<&str>,
) -> Result<RuntimeFindings> {
    let Some(runtime) = runtime else {
        return Ok(unverified_runtime());
    };
    let before = runtime.before.as_deref().map(identity_set).transpose()?;
    let after = runtime.after.as_deref().map(identity_set).transpose()?;
    Ok(match (before, after, runtime.window_verified) {
        (Some(a), Some(b), Some(true)) => {
            let mut observed = observed_runtime(&a, &b, affected);
            if let Some(head) = expected {
                check_revision(runtime, head, &mut observed.0, &mut observed.1);
            }
            observed
        }
        _ => unverified_runtime(),
    })
}

// A finished webhook or a replacement container does not identify the
// running code. Only an independently observed revision can attest to it.
fn check_revision(runtime: &Runtime, head: &str, errors: &mut Findings, unknown: &mut Findings) {
    let after = runtime.after.as_deref().unwrap_or_default();
    if after
        .iter()
        .any(|id| id.revision.as_deref().is_none_or(str::is_empty))
    {
        unknown.push("expected_runtime_revision_unverified");
    }
    if after
        .iter()
        .filter_map(|id| id.revision.as_deref())
        .any(|value| !value.is_empty() && value != head)
    {
        errors.push("unexpected_runtime_revision");
    }
}

fn observed_runtime(
    before: &BTreeSet<(&str, &str)>,
    after: &BTreeSet<(&str, &str)>,
    affected: bool,
) -> RuntimeFindings {
    let same = before == after;
    let errors = if !affected && !same {
        vec!["unaffected_runtime_changed"]
    } else {
        vec![]
    };
    (errors, vec![], Some(same))
}

fn unverified_runtime() -> RuntimeFindings {
    (vec![], vec!["runtime_identity_unverified"], None)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unverified_runtime_does_not_hide_a_malformed_identity() {
        let runtime = Runtime {
            before: Some(vec![]),
            after: None,
            window_verified: Some(false),
        };
        assert_eq!(
            runtime_report(Some(&runtime), false, None)
                .unwrap_err()
                .to_string(),
            "Empty runtime identity"
        );
    }

    #[test]
    fn webhook_findings_keep_incomplete_history_after_unfinished_deployment() {
        let evidence = WebhookEvidence {
            direct: true,
            possible: false,
            automatic: Some(true),
            webhook: true,
            complete: false,
            finished: false,
        };
        let (errors, unknown) = webhook_findings(evidence);
        assert_eq!(errors, ["unexpected_webhook"]);
        assert_eq!(
            unknown,
            [
                "expected_deployment_not_finished",
                "history_not_proven_complete"
            ]
        );
    }
}
