//! Read-only release audit: saved deployment settings, Git ranges and runtime evidence.
pub mod ci;
mod enrollment;
pub mod watch;
use crate::{deployment_owner_paths, object, read};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Command,
};

#[cfg(test)]
mod config_findings_tests;
mod evidence;
mod foundation;
mod source;
mod suggestions;
use evidence::{config_errors, history_report, runtime_report};
pub use source::{check_foundation_policy, owners, read_changes};
use source::{ensure_safe_paths, matches};
use suggestions::{GRAFANA_CONTRACT, GRAFANA_OWNERS, foundation_suggestions, watch_suggestions};

type Paths = BTreeSet<String>;
const REPOSITORY: &str = "kobaproduction/briareus";
const MAX_COMMITS: usize = 1000;

#[derive(Debug)]
pub struct Owner {
    pub directory: String,
    pub dependencies: Paths,
    pub watch_inputs: Option<watch::Inputs>,
}

impl Owner {
    fn watch(&self) -> String {
        format!("{}/**", self.directory)
    }
}

#[derive(Debug)]
pub struct Changes {
    pub base: String,
    pub head: String,
    pub net: Paths,
    pub introduced: Paths,
}

#[derive(Deserialize)]
struct Application {
    uuid: String,
    name: String,
    git_repository: Option<String>,
    git_branch: Option<String>,
    base_directory: String,
    docker_compose_location: Option<String>,
    watch_paths: Option<String>,
    #[serde(skip)]
    watch_profile: watch::Profile,
    environment_id: Option<Value>,
    destination_id: Option<Value>,
    is_auto_deploy_enabled: Option<bool>,
}

#[derive(Deserialize)]
struct Deployment {
    commit: Option<String>,
    status: Option<String>,
    is_webhook: Option<bool>,
    is_api: Option<bool>,
}
impl Deployment {
    fn cause(&self) -> &'static str {
        if self.is_webhook == Some(true) {
            "webhook"
        } else if self.is_api == Some(true) {
            "api"
        } else {
            "other"
        }
    }
}

#[derive(Deserialize)]
struct History {
    complete: Option<bool>,
    deployments: Vec<Deployment>,
}

#[derive(Deserialize, Eq, PartialEq, Ord, PartialOrd)]
struct Identity {
    container_id: String,
    image_id: String,
    revision: Option<String>,
}

#[derive(Deserialize)]
struct Runtime {
    before: Option<Vec<Identity>>,
    after: Option<Vec<Identity>>,
    window_verified: Option<bool>,
}

#[derive(Deserialize)]
struct Snapshot {
    applications: Vec<Application>,
    selected_application_ids: Option<Vec<String>>,
    inventory_complete: Option<bool>,
    #[serde(default)]
    histories: BTreeMap<String, History>,
    #[serde(default)]
    runtimes: BTreeMap<String, Runtime>,
}

fn correct_repository(app: &Application) -> bool {
    let name = app
        .git_repository
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    let name = name.strip_prefix("https://github.com/").unwrap_or(&name);
    name.strip_suffix(".git").unwrap_or(name) == REPOSITORY
}

type Findings = Vec<&'static str>;

fn selected_scope(snapshot: &Snapshot) -> Result<Option<BTreeSet<&str>>> {
    snapshot
        .selected_application_ids
        .as_ref()
        .map(|ids| {
            let set: BTreeSet<_> = ids.iter().map(String::as_str).collect();
            ensure!(
                !set.is_empty() && !set.contains("") && set.len() == ids.len(),
                "Selected scope empty or ambiguous"
            );
            Ok(set)
        })
        .transpose()
}

type DestinationOwner = (String, String, String);

struct AppLocation {
    environment: String,
    destination: String,
}

struct SourceImpact {
    owner_net: bool,
    owner_introduced: bool,
    managed: bool,
    direct: bool,
    possible: bool,
    consumer: bool,
}

struct AppFindings {
    errors: Findings,
    unknown: Findings,
    observed: Vec<Value>,
    same: Option<bool>,
}

fn app_report(
    app: &Application,
    snapshot: &Snapshot,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
    destinations: &mut BTreeSet<DestinationOwner>,
) -> Result<Value> {
    validate_app_identity(app)?;
    let owner = app
        .base_directory
        .strip_prefix('/')
        .and_then(|base| source.get(base));
    let location = AppLocation {
        environment: saved_identity(app.environment_id.as_ref()),
        destination: saved_identity(app.destination_id.as_ref()),
    };
    let errors = application_config_errors(app, owner, &location, destinations);
    let impact = source_impact(owner, app.watch_profile, changes);
    let findings = app_findings(app, snapshot, changes, &impact, errors)?;
    let mut entry = application_value(app, location, &impact, findings);
    append_watch_evidence(&mut entry, app, owner, &impact);
    Ok(entry)
}

fn validate_app_identity(app: &Application) -> Result<()> {
    ensure!(
        !app.name.trim().is_empty()
            && !app.uuid.trim().is_empty()
            && !app.base_directory.trim().is_empty(),
        "Missing application identity"
    );
    Ok(())
}

fn saved_identity(value: Option<&Value>) -> String {
    value.map(Value::to_string).unwrap_or_default()
}

fn application_config_errors(
    app: &Application,
    owner: Option<&Owner>,
    location: &AppLocation,
    destinations: &mut BTreeSet<DestinationOwner>,
) -> Findings {
    let mut errors = config_errors(app, owner);
    if !destinations.insert((
        location.environment.clone(),
        location.destination.clone(),
        app.base_directory.clone(),
    )) {
        errors.push("duplicate_owner_on_destination");
    }
    errors
}

fn source_impact(
    owner: Option<&Owner>,
    profile: watch::Profile,
    changes: &Changes,
) -> SourceImpact {
    let own = owner
        .map(|o| Paths::from([o.directory.clone()]))
        .unwrap_or_default();
    let rules = owner.and_then(|o| watch::Rules::from_owner(o, profile));
    let hit = |paths: &Paths| {
        rules
            .as_ref()
            .is_some_and(|r| paths.iter().any(|p| r.hits(p)))
    };
    SourceImpact {
        owner_net: matches(&changes.net, &own),
        owner_introduced: matches(&changes.introduced, &own),
        managed: profile != watch::Profile::Owner,
        direct: hit(&changes.net),
        possible: hit(&changes.introduced),
        consumer: owner.is_some_and(|o| matches(&changes.introduced, &o.dependencies)),
    }
}

fn app_findings(
    app: &Application,
    snapshot: &Snapshot,
    changes: &Changes,
    impact: &SourceImpact,
    mut errors: Findings,
) -> Result<AppFindings> {
    let mut unknown = application_uncertainty(app, impact);
    let history = snapshot.histories.get(&app.uuid);
    let (e, u, observed) = history_report(history, changes, impact, app.is_auto_deploy_enabled);
    errors.extend(e);
    unknown.extend(u);
    let runtime = snapshot.runtimes.get(&app.uuid);
    let expected = impact.direct.then_some(changes.head.as_str());
    let affected = impact.possible || (!impact.managed && impact.consumer);
    let (e, u, same) = runtime_report(runtime, affected, expected)?;
    errors.extend(e);
    unknown.extend(u);
    Ok(AppFindings {
        errors,
        unknown,
        observed,
        same,
    })
}

fn application_uncertainty(app: &Application, impact: &SourceImpact) -> Findings {
    let mut unknown = vec![];
    if app.is_auto_deploy_enabled.is_none() {
        unknown.push("auto_deploy_unverified");
    }
    if !impact.managed && impact.consumer && !impact.possible {
        unknown.push("shared_dependency_review_required");
    }
    unknown
}

fn application_value(
    app: &Application,
    location: AppLocation,
    impact: &SourceImpact,
    findings: AppFindings,
) -> Value {
    json!({"name":app.name,"uuid":app.uuid,"environment_id":location.environment,
    "destination_id":location.destination,"owner":app.base_directory,
    "net_owner_change":impact.owner_net,"introduced_owner_change":impact.owner_introduced,
    "dependency_consumer_candidate":impact.consumer,"observed_release_deployments":findings.observed,
    "runtime_identity_match":findings.same,"errors":findings.errors,"unverified":findings.unknown})
}

fn append_watch_evidence(
    entry: &mut Value,
    app: &Application,
    owner: Option<&Owner>,
    impact: &SourceImpact,
) {
    if !impact.managed {
        return;
    }
    let rules = owner.and_then(|o| watch::Rules::from_owner(o, app.watch_profile));
    entry["watch_expectation"] = json!({
        "expected_watch_paths": rules.as_ref().map(watch::Rules::text),
        "net_match": rules.as_ref().map(|_|impact.direct),
        "introduced_match": rules.as_ref().map(|_|impact.possible),
    });
}

#[derive(Default)]
struct InventoryReports<'a> {
    seen: BTreeSet<&'a str>,
    destinations: BTreeSet<DestinationOwner>,
    entries: Vec<Value>,
    excluded: usize,
}

impl<'a> InventoryReports<'a> {
    fn observe(
        &mut self,
        app: &'a Application,
        snapshot: &Snapshot,
        source: &BTreeMap<String, Owner>,
        changes: &Changes,
    ) -> Result<()> {
        ensure!(
            self.seen.insert(app.uuid.as_str()),
            "Duplicate application UUID"
        );
        self.entries.push(app_report(
            app,
            snapshot,
            source,
            changes,
            &mut self.destinations,
        )?);
        Ok(())
    }

    fn findings_total(&self, key: &str) -> usize {
        self.entries
            .iter()
            .map(|r| r[key].as_array().map_or(0, Vec::len))
            .sum()
    }
}

pub fn audit(
    snapshot: Value,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
) -> Result<Value> {
    audit_report(snapshot, source, changes, WatchSuggestion::None, None)
}

pub fn audit_with_watch_suggestions(
    snapshot: Value,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
) -> Result<Value> {
    audit_report(snapshot, source, changes, WatchSuggestion::Basic, None)
}

pub fn audit_with_all_watch_suggestions(
    root: &Path,
    snapshot: Value,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
) -> Result<Value> {
    audit_report(
        snapshot,
        source,
        changes,
        WatchSuggestion::Foundation(root),
        None,
    )
}

/// Apply an explicitly reviewed enrollment policy without changing plain audit semantics.
pub fn audit_with_profiles(
    snapshot: Value,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
    profiles: Option<Value>,
) -> Result<Value> {
    audit_report(snapshot, source, changes, WatchSuggestion::None, profiles)
}

pub fn audit_with_profiles_and_suggestions(
    root: &Path,
    snapshot: Value,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
    profiles: Option<Value>,
) -> Result<Value> {
    audit_report(
        snapshot,
        source,
        changes,
        WatchSuggestion::Foundation(root),
        profiles,
    )
}

enum WatchSuggestion<'a> {
    None,
    Basic,
    Foundation(&'a Path),
}

fn audit_report(
    snapshot: Value,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
    suggest: WatchSuggestion<'_>,
    profiles: Option<Value>,
) -> Result<Value> {
    let mut snapshot: Snapshot =
        serde_json::from_value(snapshot).context("Invalid deployment snapshot")?;
    if let Some(policy) = profiles {
        enrollment::apply(&mut snapshot, policy)?;
        ensure_safe_paths(changes)?;
    }
    let reports = collect_inventory(&snapshot, source, changes)?;
    let mut report = inventory_value(&snapshot, changes, reports);
    if !matches!(suggest, WatchSuggestion::None) {
        report["watch_suggestions"] = json!(watch_suggestions(&snapshot, source)?);
    }
    if let WatchSuggestion::Foundation(root) = suggest {
        report["foundation_watch_suggestions"] = foundation_suggestions(root, &snapshot, source)?;
    }
    Ok(report)
}

fn collect_inventory<'a>(
    snapshot: &'a Snapshot,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
) -> Result<InventoryReports<'a>> {
    let scope = selected_scope(snapshot)?;
    let mut reports = InventoryReports::default();
    for app in &snapshot.applications {
        if is_selected(app, scope.as_ref()) {
            reports.observe(app, snapshot, source, changes)?;
        } else {
            reports.excluded += 1;
        }
    }
    ensure!(
        scope.is_none_or(|s| s == reports.seen),
        "Selected application scope is missing from inventory"
    );
    ensure!(
        !reports.entries.is_empty(),
        "No matching Briareus applications in supplied inventory"
    );
    Ok(reports)
}

fn is_selected(app: &Application, scope: Option<&BTreeSet<&str>>) -> bool {
    scope.map_or_else(
        || correct_repository(app),
        |s| s.contains(app.uuid.as_str()),
    )
}

fn inventory_value(snapshot: &Snapshot, changes: &Changes, reports: InventoryReports<'_>) -> Value {
    let complete = snapshot.inventory_complete == Some(true);
    json!({"base":changes.base,"head":changes.head,"net_changed_paths":changes.net,
        "introduced_changed_paths":changes.introduced,"excluded_other_repositories":reports.excluded,
        "error_count":reports.findings_total("errors"),
        "unverified_count":reports.findings_total("unverified")+usize::from(!complete),
        "inventory_complete":complete,"applications":reports.entries,
        "limitations":["Dependency candidates use current Cargo/Compose closure, not webhook watches.",
            "Range-only matches require provider-specific filtering evidence.",
            "History completeness and runtime identity require independent evidence.",
            "Other repositories require their own owner contracts."]})
}
