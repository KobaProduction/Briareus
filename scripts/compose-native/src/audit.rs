//! Read-only release audit: saved deployment settings, Git ranges and runtime evidence.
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

mod foundation;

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

fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = Command::new("git").current_dir(root).args(args).output()?;
    ensure!(output.status.success(), "Git audit command failed");
    Ok(output.stdout)
}

fn ancestor(root: &Path, base: &str, head: &str) -> Result<bool> {
    let status = Command::new("git")
        .current_dir(root)
        .args(["merge-base", "--is-ancestor", base, head])
        .status()?;
    ensure!(
        matches!(status.code(), Some(0 | 1)),
        "Cannot establish Git ancestry"
    );
    Ok(status.success())
}

fn diff_paths(root: &Path, base: &str, head: &str) -> Result<Paths> {
    let bytes = git(
        root,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            base,
            head,
            "--",
        ],
    )?;
    Ok(String::from_utf8(bytes)?
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}

fn full_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn read_changes(root: &Path, base: &str, head: &str) -> Result<Changes> {
    validate_release_range(base, head)?;
    verify_release_checkout(root, base, head)?;
    let rows = read_release_rows(root, base, head)?;
    let net = diff_paths(root, base, head)?;
    let introduced = introduced_paths(root, base, &rows, &net)?;
    Ok(Changes {
        base: base.into(),
        head: head.into(),
        net,
        introduced,
    })
}

fn validate_release_range(base: &str, head: &str) -> Result<()> {
    ensure!(
        full_sha(base) && full_sha(head),
        "Use full lowercase Git commit SHAs"
    );
    ensure!(base != head, "Audit requires a nonempty push range");
    Ok(())
}

fn verify_release_checkout(root: &Path, base: &str, head: &str) -> Result<()> {
    ensure!(
        String::from_utf8(git(root, &["rev-parse", "HEAD"])?)?.trim() == head,
        "Audit source must be checked out at exact release HEAD"
    );
    ensure!(
        git(root, &["status", "--porcelain", "--untracked-files=normal"])?.is_empty(),
        "Audit requires a clean worktree"
    );
    ensure!(
        ancestor(root, base, head)?,
        "Non-fast-forward range requires separate provider review"
    );
    Ok(())
}

fn read_release_rows(root: &Path, base: &str, head: &str) -> Result<String> {
    let range = format!("{base}..{head}");
    let count = format!("--max-count={}", MAX_COMMITS + 1);
    let rows = String::from_utf8(git(root, &["rev-list", "--parents", &count, &range])?)?;
    ensure!(
        rows.lines().count() <= MAX_COMMITS,
        "Push range exceeds audit bound"
    );
    Ok(rows)
}

fn introduced_paths(root: &Path, base: &str, rows: &str, net: &Paths) -> Result<Paths> {
    let mut introduced = net.clone();
    for row in rows.lines() {
        let (commit, parents) = commit_row(row)?;
        let parent = release_parent(root, base, &parents)?;
        introduced.extend(diff_paths(root, parent, commit)?);
    }
    Ok(introduced)
}

fn commit_row(row: &str) -> Result<(&str, Vec<&str>)> {
    let mut words = row.split_whitespace();
    let commit = words.next().context("Missing commit")?;
    Ok((commit, words.collect()))
}

fn release_parent<'a>(root: &Path, base: &str, parents: &[&'a str]) -> Result<&'a str> {
    let first = *parents.first().context("Unexpected root commit")?;
    if parents.len() > 1 {
        for &candidate in parents {
            if ancestor(root, base, candidate)? {
                return Ok(candidate);
            }
        }
    }
    Ok(first)
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .to_str()
        .context("Non-UTF8 owner path")?
        .to_owned())
}

// Ask Cargo itself to interpret dependency tables, aliases and target conditions.
// --no-deps --offline --locked does not resolve or download registry dependencies.
fn cargo_paths(root: &Path, directory: &Path) -> Result<Vec<PathBuf>> {
    let manifest = directory.join("Cargo.toml");
    let output = cargo_metadata(root, &manifest)?;
    ensure!(
        output.status.success(),
        "Cargo metadata failed for {}",
        relative(root, directory)?
    );
    let data: Value = serde_json::from_slice(&output.stdout)?;
    cargo_dependencies(&data, &manifest)?
        .iter()
        .filter_map(|dep| dep["path"].as_str())
        .map(|path| Ok(Path::new(path).canonicalize()?))
        .collect()
}

fn cargo_metadata(root: &Path, manifest: &Path) -> Result<std::process::Output> {
    Ok(Command::new("cargo")
        .current_dir(root)
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(manifest)
        .output()?)
}

fn cargo_dependencies<'a>(data: &'a Value, manifest: &Path) -> Result<&'a [Value]> {
    let packages = data["packages"]
        .as_array()
        .context("Missing Cargo packages")?;
    let package = packages
        .iter()
        .find(|p| {
            p["manifest_path"]
                .as_str()
                .is_some_and(|p| Path::new(p) == manifest)
        })
        .context("Missing owner package in Cargo metadata")?;
    package["dependencies"]
        .as_array()
        .map(Vec::as_slice)
        .context("Missing Cargo dependencies")
}

fn cargo_scope_allows(root: &Path, owner: &Path, dir: &Path) -> bool {
    dir.starts_with(owner)
        || dir.starts_with(root.join("shared"))
        || skills_contract_allowed(root, owner, dir)
        || (dir == root.join(GRAFANA_CONTRACT)
            && GRAFANA_OWNERS
                .iter()
                .any(|allowed| owner == root.join(allowed)))
}

fn skills_contract_allowed(root: &Path, owner: &Path, dir: &Path) -> bool {
    dir == root.join("contracts/skills")
        && [
            "services/gateway",
            "services/control-panel/api",
            "services/hands/skills-manager",
        ]
        .iter()
        .any(|p| owner == root.join(p))
}

fn cargo_closure(
    root: &Path,
    owner: &Path,
    cache: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
) -> Result<Paths> {
    let mut visited = BTreeSet::new();
    let mut pending = vec![owner.to_path_buf()];
    while let Some(dir) = pending.pop() {
        ensure!(
            cargo_scope_allows(root, owner, &dir),
            "Cross-owner Cargo dependency"
        );
        if !visited.insert(dir.clone()) {
            continue;
        }
        pending.extend(cached_cargo_paths(root, &dir, cache)?.iter().cloned());
    }
    visited
        .iter()
        .filter(|p| !p.starts_with(owner))
        .map(|p| relative(root, p))
        .collect()
}

fn cached_cargo_paths<'a>(
    root: &Path,
    directory: &Path,
    cache: &'a mut BTreeMap<PathBuf, Vec<PathBuf>>,
) -> Result<&'a [PathBuf]> {
    if !cache.contains_key(directory) {
        cache.insert(directory.to_path_buf(), cargo_paths(root, directory)?);
    }
    Ok(&cache[directory])
}

pub fn owners(root: &Path) -> Result<BTreeMap<String, Owner>> {
    let root = root.canonicalize()?;
    let mut result = BTreeMap::new();
    let mut cache = BTreeMap::new();
    for compose in deployment_owner_paths(&root)? {
        let owner = compose_owner(&root, &compose, &mut cache)?;
        result.insert(owner.directory.clone(), owner);
    }
    bind_grouped_watch_inputs(&root, &mut result);
    Ok(result)
}

fn bind_grouped_watch_inputs(root: &Path, owners: &mut BTreeMap<String, Owner>) {
    if root.join(foundation::ROOT).symlink_metadata().is_err() {
        return;
    }
    let proof = foundation::VerifiedFoundation::check(root, owners).ok();
    for owner in owners.values_mut() {
        let compact = proof.as_ref().and_then(|p| p.compact_candidate(owner));
        if let Some(inputs) = owner.watch_inputs.as_mut() {
            inputs.bind_grouping(proof.is_some(), compact);
        }
    }
}

/// Validate the exact Hand foundation source and packaging without live deployment state.
pub fn check_foundation_policy(root: &Path) -> Result<()> {
    foundation::VerifiedFoundation::check(root, &owners(root)?).map(|_| ())
}

fn compose_owner(
    root: &Path,
    compose: &Path,
    cache: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
) -> Result<Owner> {
    let directory = compose.parent().context("Missing owner directory")?;
    let name = relative(root, directory)?;
    let mut dependencies = Paths::from([name.clone()]);
    append_cargo_owner_dependencies(root, directory, cache, &mut dependencies)?;
    append_template_dependencies(root, compose, &mut dependencies)?;
    let mut owner = Owner {
        directory: name,
        dependencies,
        watch_inputs: None,
    };
    owner.watch_inputs = watch::Inputs::discover(root, &owner);
    Ok(owner)
}

fn append_cargo_owner_dependencies(
    root: &Path,
    directory: &Path,
    cache: &mut BTreeMap<PathBuf, Vec<PathBuf>>,
    dependencies: &mut Paths,
) -> Result<()> {
    if directory.join("Cargo.toml").is_file() {
        dependencies.extend(cargo_closure(root, directory, cache)?);
    } else {
        ensure!(
            !directory.join("pyproject.toml").is_file(),
            "Legacy Python owner requires migration before native audit"
        );
    }
    Ok(())
}

fn append_template_dependencies(
    root: &Path,
    compose: &Path,
    dependencies: &mut Paths,
) -> Result<()> {
    for service in object(&read(compose)?["services"])?.values() {
        if let Some(link) = service.get("extends") {
            let path = crate::allowed_reference(
                root,
                compose,
                link["file"].as_str().context("Invalid Compose extends")?,
            )?;
            dependencies.insert(relative(
                root,
                path.parent().context("Missing template owner")?,
            )?);
        }
    }
    Ok(())
}

fn matches(paths: &Paths, directories: &Paths) -> bool {
    paths.iter().any(|path| {
        directories
            .iter()
            .any(|dir| path.starts_with(&format!("{dir}/")))
    })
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

fn config_errors(app: &Application, owner: Option<&Owner>) -> Findings {
    let mut errors = source_location_errors(app);
    errors.extend(watch_path_error(app, owner));
    append_deployment_config_errors(app, &mut errors);
    errors
}

fn source_location_errors(app: &Application) -> Findings {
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

fn history_report(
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

fn runtime_report(
    runtime: Option<&Runtime>,
    affected: bool,
) -> Result<(Findings, Findings, Option<bool>)> {
    let Some(runtime) = runtime else {
        return Ok(unverified_runtime());
    };
    let before = runtime.before.as_deref().map(identity_set).transpose()?;
    let after = runtime.after.as_deref().map(identity_set).transpose()?;
    Ok(match (before, after, runtime.window_verified) {
        (Some(a), Some(b), Some(true)) => observed_runtime(&a, &b, affected),
        _ => unverified_runtime(),
    })
}

fn observed_runtime(
    before: &BTreeSet<(&str, &str)>,
    after: &BTreeSet<(&str, &str)>,
    affected: bool,
) -> (Findings, Findings, Option<bool>) {
    let same = before == after;
    let errors = if !affected && !same {
        vec!["unaffected_runtime_changed"]
    } else {
        vec![]
    };
    (errors, vec![], Some(same))
}

fn unverified_runtime() -> (Findings, Findings, Option<bool>) {
    (vec![], vec!["runtime_identity_unverified"], None)
}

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
    let (e, u, same) = runtime_report(
        runtime,
        impact.possible || (!impact.managed && impact.consumer),
    )?;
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

fn foundation_suggestions(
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

const GRAFANA_CONTRACT: &str = "contracts/grafana";
const GRAFANA_WATCH: &str = "contracts/grafana/**";
const GRAFANA_OWNERS: [&str; 2] = [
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

fn watch_suggestions(snapshot: &Snapshot, source: &BTreeMap<String, Owner>) -> Result<Vec<Value>> {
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

fn watch_suggestion(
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
        && source_location_errors(app).is_empty()
        && watch_location(app).is_some_and(|location| !ambiguous.contains(&location))
        && app.is_auto_deploy_enabled == Some(true)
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

fn ensure_safe_paths(changes: &Changes) -> Result<()> {
    ensure!(
        changes
            .net
            .iter()
            .chain(&changes.introduced)
            .all(|p| !p.contains(['\n', '\r'])),
        "Cannot audit watch paths containing line breaks"
    );
    Ok(())
}

#[cfg(test)]
mod config_findings_tests {
    use super::*;

    fn grafana_fixture(owner: &str, saved: Option<&str>) -> (Application, BTreeMap<String, Owner>) {
        let mut app = saved_application();
        app.base_directory = format!("/{owner}");
        app.watch_paths = saved.map(str::to_owned);
        app.is_auto_deploy_enabled = Some(true);
        app.environment_id = Some(json!(1));
        app.destination_id = Some(json!(2));
        let source = BTreeMap::from([(
            owner.into(),
            Owner {
                directory: owner.into(),
                dependencies: Paths::from([GRAFANA_CONTRACT.into()]),
                watch_inputs: None,
            },
        )]);
        (app, source)
    }

    #[test]
    fn grafana_suggestions_match_only_the_two_packaged_owners() {
        for owner in GRAFANA_OWNERS {
            let baseline = format!("{owner}/**");
            let (app, mut source) = grafana_fixture(owner, Some(&baseline));
            let suggestion = watch_suggestion(&app, &source, &BTreeSet::new()).unwrap();
            assert_eq!(
                suggestion["ordered_patterns"],
                json!([baseline, GRAFANA_WATCH])
            );
            let dependencies = &mut source.get_mut(owner).unwrap().dependencies;
            dependencies.clear();
            dependencies.insert("contracts/grafana-extra".into());
            assert!(watch_suggestion(&app, &source, &BTreeSet::new()).is_none());
        }
        let (gateway, source) = grafana_fixture("services/gateway", Some("services/gateway/**"));
        assert!(watch_suggestion(&gateway, &source, &BTreeSet::new()).is_none());
    }

    #[test]
    fn missing_or_noncanonical_saved_rules_do_not_emit_replacements() {
        let owner = GRAFANA_OWNERS[0];
        let negative = format!("{owner}/**\n!contracts/grafana/docs/**");
        for saved in [None, Some(""), Some(negative.as_str())] {
            let (app, source) = grafana_fixture(owner, saved);
            let suggestion = watch_suggestion(&app, &source, &BTreeSet::new()).unwrap();
            assert_eq!(suggestion["status"], "manual_review");
            assert!(suggestion.get("ordered_patterns").is_none());
        }
    }

    #[test]
    fn malformed_watch_locations_are_manual() {
        let owner = GRAFANA_OWNERS[0];
        let saved = format!("{owner}/**");
        for bad in [
            json!(""),
            json!(false),
            json!({}),
            json!(1.5),
            json!(0),
            json!(-1),
            json!("1"),
        ] {
            let (mut app, source) = grafana_fixture(owner, Some(&saved));
            app.environment_id = Some(bad.clone());
            assert_manual_watch(&app, &source);
            app.environment_id = Some(json!(1));
            app.destination_id = Some(bad);
            assert_manual_watch(&app, &source);
        }
    }

    fn assert_manual_watch(app: &Application, source: &BTreeMap<String, Owner>) {
        let suggestion = watch_suggestion(app, source, &BTreeSet::new()).unwrap();
        assert_eq!(suggestion["status"], "manual_review");
        assert!(suggestion.get("ordered_patterns").is_none());
    }

    #[test]
    fn even_an_unselected_duplicate_location_blocks_watch_suggestion() {
        let owner = GRAFANA_OWNERS[0];
        let saved = format!("{owner}/**");
        let (mut selected, source) = grafana_fixture(owner, Some(&saved));
        let (mut duplicate, _) = grafana_fixture(owner, Some(&saved));
        selected.uuid = "selected".into();
        duplicate.uuid = "unselected".into();
        let mut snapshot: Snapshot = serde_json::from_value(json!({"applications": []})).unwrap();
        snapshot.selected_application_ids = Some(vec![selected.uuid.clone()]);
        snapshot.applications = vec![selected, duplicate];
        assert_eq!(
            watch_suggestions(&snapshot, &source).unwrap(),
            [json!({"uuid": "selected", "status": "manual_review"})]
        );
    }

    fn watch_scope_fixture() -> Value {
        json!({"applications": [{
            "uuid": "fixture",
            "name": "Fixture",
            "base_directory": "/services/gateway",
            "git_repository": REPOSITORY
        }]})
    }

    #[test]
    fn suggestions_require_explicit_scope_and_do_not_change_plain_reports() {
        let changes = Changes {
            base: "base".into(),
            head: "head".into(),
            net: Paths::new(),
            introduced: Paths::new(),
        };
        let source = BTreeMap::new();
        let mut snapshot = watch_scope_fixture();
        let baseline = audit(snapshot.clone(), &source, &changes).unwrap();
        assert!(baseline.get("watch_suggestions").is_none());
        assert!(audit_with_watch_suggestions(snapshot.clone(), &source, &changes).is_err());
        snapshot["selected_application_ids"] = json!(["unknown"]);
        assert!(audit_with_watch_suggestions(snapshot.clone(), &source, &changes).is_err());
        snapshot["selected_application_ids"] = json!(["fixture"]);
        let mut opt_in = audit_with_watch_suggestions(snapshot, &source, &changes).unwrap();
        let suggestions = opt_in.as_object_mut().unwrap().remove("watch_suggestions");
        assert_eq!(suggestions, Some(json!([])));
        assert_eq!(opt_in, baseline);
    }

    #[test]
    fn skills_contract_requires_exact_consumer_and_crate_root() {
        let root = Path::new("/repo");
        let contract = root.join("contracts/skills");
        for owner in [
            "services/control-panel/api",
            "services/gateway",
            "services/hands/skills-manager",
        ] {
            assert!(cargo_scope_allows(root, &root.join(owner), &contract));
        }
        let appium = root.join("services/hands/appium");
        assert!(!cargo_scope_allows(root, &appium, &contract));
        let near_owner = root.join("services/hands/skills-manager-extra");
        assert!(!cargo_scope_allows(root, &near_owner, &contract));
        let gateway = root.join("services/gateway");
        assert!(!cargo_scope_allows(root, &gateway, &contract.join("src")));
    }

    #[test]
    fn grafana_contract_is_visible_only_to_its_declared_consumers() {
        let root = Path::new("/fixture");
        let grafana = root.join("services/hands/observability/grafana");
        let panel = root.join("services/control-panel/api");
        let contract = root.join("contracts/grafana");
        assert!(cargo_scope_allows(root, &grafana, &contract));
        assert!(cargo_scope_allows(root, &panel, &contract));
        assert!(!cargo_scope_allows(
            root,
            &root.join("services/gateway"),
            &contract
        ));
        let near_owner = root.join("services/hands/observability/grafana-extra");
        assert!(!cargo_scope_allows(root, &near_owner, &contract));
    }

    #[test]
    fn grafana_contract_exception_leaves_other_source_boundaries_closed() {
        let root = Path::new("/fixture");
        let panel = root.join("services/control-panel/api");
        assert!(cargo_scope_allows(root, &panel, &panel));
        assert!(cargo_scope_allows(
            root,
            &panel,
            &root.join("shared/tool-permissions")
        ));
        for path in [
            "contracts/grafana-extra",
            "contracts/skills-extra",
            "contracts/grafana/src",
        ] {
            assert!(!cargo_scope_allows(root, &panel, &root.join(path)));
        }
    }

    fn owner() -> Owner {
        Owner {
            directory: "services/hands/example".into(),
            dependencies: Paths::new(),
            watch_inputs: None,
        }
    }

    fn saved_application() -> Application {
        serde_json::from_value(json!({
            "uuid": "fixture", "name": "Local fixture",
            "git_repository": "https://github.com/KobaProduction/Briareus.git",
            "git_branch": "v1", "base_directory": "/services/hands/example",
            "docker_compose_location": "/docker-compose.coolify.yaml",
            "watch_paths": "services/hands/example/**",
            "environment_id": "example-environment",
            "destination_id": "example-destination"
        }))
        .unwrap()
    }

    #[test]
    fn config_findings_keep_exact_order_for_known_and_unknown_owners() {
        let bad = serde_json::from_value(json!({
            "uuid": "fixture", "name": "Local fixture",
            "base_directory": "/services/hands/example",
            "is_auto_deploy_enabled": false
        }))
        .unwrap();
        let mut expected = [
            "wrong_branch",
            "wrong_compose_location",
            "wrong_watch_paths",
            "auto_deploy_disabled",
            "wrong_repository",
            "missing_node_identity",
        ];
        assert_eq!(config_errors(&bad, Some(&owner())), expected);
        expected[2] = "unknown_source_owner";
        assert_eq!(config_errors(&bad, None), expected);
    }

    #[test]
    fn config_findings_accept_absent_auto_deploy_and_unchanged_owner_scope() {
        let mut app = saved_application();
        let owner = owner();
        assert!(config_errors(&app, Some(&owner)).is_empty());
        app.is_auto_deploy_enabled = Some(true);
        assert!(config_errors(&app, Some(&owner)).is_empty());
        app.destination_id = None;
        assert_eq!(config_errors(&app, Some(&owner)), ["missing_node_identity"]);
    }

    #[test]
    fn cargo_projection_matches_exact_manifest_and_preserves_dependency_order() {
        let data = json!({"packages": [
            {"manifest_path":"other/Cargo.toml","dependencies":[]},
            {"manifest_path":"owner/Cargo.toml","dependencies":[
                {"path":"shared/z"}, {}, {"path":"shared/a"}
            ]}
        ]});
        let paths = cargo_dependencies(&data, Path::new("owner/Cargo.toml"))
            .unwrap()
            .iter()
            .filter_map(|dep| dep["path"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(paths, ["shared/z", "shared/a"]);
    }

    #[test]
    fn commit_row_keeps_parent_order_and_rejects_missing_commit_or_parent() {
        let (commit, parents) = commit_row("head first second").unwrap();
        assert_eq!(commit, "head");
        assert_eq!(parents, ["first", "second"]);
        assert_eq!(commit_row(" ").unwrap_err().to_string(), "Missing commit");
        let root = Path::new("intentionally-unused");
        assert_eq!(release_parent(root, "base", &["first"]).unwrap(), "first");
        assert_eq!(
            release_parent(root, "base", &[]).unwrap_err().to_string(),
            "Unexpected root commit"
        );
    }

    #[test]
    fn unverified_runtime_does_not_hide_a_malformed_identity() {
        let runtime = Runtime {
            before: Some(vec![]),
            after: None,
            window_verified: Some(false),
        };
        assert_eq!(
            runtime_report(Some(&runtime), false)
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
