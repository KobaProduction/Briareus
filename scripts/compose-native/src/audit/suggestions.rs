use super::*;

pub(super) fn foundation_suggestions(
    root: &Path,
    snapshot: &Snapshot,
    source: &BTreeMap<String, Owner>,
) -> Result<Value> {
    let ids =
        selected_scope(snapshot)?.context("Watch suggestions require selected_application_ids")?;
    let Ok(proof) = foundation::VerifiedFoundation::check(root, source) else {
        return Ok(
            json!({"status": "manual_review", "reason": "foundation_inventory_or_packaging_drift"}),
        );
    };
    let ambiguous = ambiguous_watch_locations(&snapshot.applications);
    let rows: Vec<_> = snapshot
        .applications
        .iter()
        .filter(|app| ids.contains(app.uuid.as_str()))
        .filter_map(|app| foundation_row(app, source, &ambiguous, &proof))
        .collect();
    Ok(json!({"status": "review_only", "rows": rows}))
}

fn foundation_row(
    app: &Application,
    source: &BTreeMap<String, Owner>,
    ambiguous: &BTreeSet<WatchLocation<'_>>,
    proof: &foundation::VerifiedFoundation,
) -> Option<Value> {
    let owner = source.get(app.base_directory.strip_prefix('/')?)?;
    let additions = proof.patterns(owner);
    if additions.is_empty() {
        return None;
    }
    let baseline = owner.watch();
    if app.watch_paths.as_deref() != Some(&baseline) || !watch_identity_is_verified(app, ambiguous)
    {
        return Some(json!({"uuid": app.uuid, "status": "manual_review"}));
    }
    let mut row =
        json!({"uuid": app.uuid, "status": "ready_for_review", "append_patterns": additions});
    if let Some(pattern) = proof.compact_candidate(owner) {
        row["conditional_compact_pattern"] = json!(pattern);
        row["compaction_requires"] = json!("required_foundation_policy_check");
    }
    Some(row)
}

pub(super) const GRAFANA_CONTRACT: &str = "contracts/grafana";
pub(super) const GRAFANA_WATCH: &str = "contracts/grafana/**";
pub(super) const GRAFANA_OWNERS: [&str; 2] = [
    "services/hands/observability/grafana",
    "services/control-panel/api",
];

fn grafana_watch_applies(owner: &Owner) -> bool {
    GRAFANA_OWNERS.contains(&owner.directory.as_str())
        && owner.dependencies.contains(GRAFANA_CONTRACT)
}

type WatchLocation<'a> = (u64, u64, &'a str);

fn watch_location(app: &Application) -> Option<WatchLocation<'_>> {
    let environment = app.environment_id.as_ref()?.as_u64()?;
    let destination = app.destination_id.as_ref()?.as_u64()?;
    let owner = app.base_directory.strip_prefix('/')?;
    (environment > 0 && destination > 0).then_some((environment, destination, owner))
}

fn ambiguous_watch_locations(applications: &[Application]) -> BTreeSet<WatchLocation<'_>> {
    let mut seen = BTreeSet::new();
    applications
        .iter()
        .filter_map(watch_location)
        .filter(|location| !seen.insert(*location))
        .collect()
}

pub(super) fn watch_suggestions(
    snapshot: &Snapshot,
    source: &BTreeMap<String, Owner>,
) -> Result<Vec<Value>> {
    let ids =
        selected_scope(snapshot)?.context("Watch suggestions require selected_application_ids")?;
    let ambiguous = ambiguous_watch_locations(&snapshot.applications);
    Ok(snapshot
        .applications
        .iter()
        .filter(|app| ids.contains(app.uuid.as_str()))
        .filter_map(|app| watch_suggestion(app, source, &ambiguous))
        .collect())
}

pub(super) fn watch_suggestion(
    app: &Application,
    source: &BTreeMap<String, Owner>,
    ambiguous: &BTreeSet<WatchLocation<'_>>,
) -> Option<Value> {
    let owner = source.get(app.base_directory.strip_prefix('/')?)?;
    if !grafana_watch_applies(owner) {
        return None;
    }
    let baseline = owner.watch();
    let planned = format!("{baseline}\n{GRAFANA_WATCH}");
    if !watch_identity_is_verified(app, ambiguous) {
        return Some(json!({"uuid": app.uuid, "status": "manual_review"}));
    }
    Some(match app.watch_paths.as_deref() {
        Some(saved) if saved == baseline => json!({
            "uuid": app.uuid, "status": "ready_for_review", "ordered_patterns": [baseline, GRAFANA_WATCH]
        }),
        Some(saved) if saved == planned => json!({"uuid": app.uuid, "status": "already_exact"}),
        _ => json!({"uuid": app.uuid, "status": "manual_review"}),
    })
}

fn watch_identity_is_verified(app: &Application, ambiguous: &BTreeSet<WatchLocation<'_>>) -> bool {
    correct_repository(app)
        && evidence::source_location_errors(app).is_empty()
        && watch_location(app).is_some_and(|location| !ambiguous.contains(&location))
        && app.is_auto_deploy_enabled == Some(true)
}
