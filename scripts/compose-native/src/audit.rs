//! Read-only release audit: saved deployment settings, Git ranges and runtime evidence.
use crate::{deployment_owner_paths, object, read};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Command,
};

type Paths = BTreeSet<String>;
const REPOSITORY: &str = "kobaproduction/briareus";
const MAX_COMMITS: usize = 1000;

#[derive(Debug)]
pub struct Owner {
    pub directory: String,
    pub dependencies: Paths,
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
    ensure!(
        full_sha(base) && full_sha(head),
        "Use full lowercase Git commit SHAs"
    );
    ensure!(base != head, "Audit requires a nonempty push range");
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
    let range = format!("{base}..{head}");
    let count = format!("--max-count={}", MAX_COMMITS + 1);
    let rows = String::from_utf8(git(root, &["rev-list", "--parents", &count, &range])?)?;
    ensure!(
        rows.lines().count() <= MAX_COMMITS,
        "Push range exceeds audit bound"
    );
    let net = diff_paths(root, base, head)?;
    let mut introduced = net.clone();
    for row in rows.lines() {
        let mut words = row.split_whitespace();
        let commit = words.next().context("Missing commit")?;
        let parents: Vec<_> = words.collect();
        let mut parent = *parents.first().context("Unexpected root commit")?;
        if parents.len() > 1 {
            for candidate in parents {
                if ancestor(root, base, candidate)? {
                    parent = candidate;
                    break;
                }
            }
        }
        introduced.extend(diff_paths(root, parent, commit)?);
    }
    Ok(Changes {
        base: base.into(),
        head: head.into(),
        net,
        introduced,
    })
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
    let output = Command::new("cargo")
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
        .arg(&manifest)
        .output()?;
    ensure!(
        output.status.success(),
        "Cargo metadata failed for {}",
        relative(root, directory)?
    );
    let data: Value = serde_json::from_slice(&output.stdout)?;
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
        .context("Missing Cargo dependencies")?
        .iter()
        .filter_map(|dep| dep["path"].as_str())
        .map(|path| Ok(Path::new(path).canonicalize()?))
        .collect()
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
            dir.starts_with(owner) || dir.starts_with(root.join("shared")),
            "Cross-owner Cargo dependency"
        );
        if !visited.insert(dir.clone()) {
            continue;
        }
        if !cache.contains_key(&dir) {
            cache.insert(dir.clone(), cargo_paths(root, &dir)?);
        }
        pending.extend(cache[&dir].iter().cloned());
    }
    visited
        .iter()
        .filter(|p| !p.starts_with(owner))
        .map(|p| relative(root, p))
        .collect()
}

pub fn owners(root: &Path) -> Result<BTreeMap<String, Owner>> {
    let root = root.canonicalize()?;
    let mut result = BTreeMap::new();
    let mut cache = BTreeMap::new();
    for compose in deployment_owner_paths(&root)? {
        let directory = compose.parent().context("Missing owner directory")?;
        let name = relative(&root, directory)?;
        let mut dependencies = Paths::from([name.clone()]);
        if directory.join("Cargo.toml").is_file() {
            dependencies.extend(cargo_closure(&root, directory, &mut cache)?);
        } else {
            ensure!(
                !directory.join("pyproject.toml").is_file(),
                "Legacy Python owner requires migration before native audit"
            );
        }
        for service in object(&read(&compose)?["services"])?.values() {
            if let Some(link) = service.get("extends") {
                let path = crate::allowed_reference(
                    &root,
                    &compose,
                    link["file"].as_str().context("Invalid Compose extends")?,
                )?;
                dependencies.insert(relative(
                    &root,
                    path.parent().context("Missing template owner")?,
                )?);
            }
        }
        result.insert(
            name.clone(),
            Owner {
                directory: name,
                dependencies,
            },
        );
    }
    Ok(result)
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
    let mut errors = vec![];
    if app.git_branch.as_deref() != Some("v1") {
        errors.push("wrong_branch");
    }
    if app.docker_compose_location.as_deref() != Some("/docker-compose.coolify.yaml") {
        errors.push("wrong_compose_location");
    }
    match owner {
        None => errors.push("unknown_source_owner"),
        Some(o) if app.watch_paths.as_deref() != Some(&o.watch()) => {
            errors.push("wrong_watch_paths")
        }
        _ => {}
    }
    if app.is_auto_deploy_enabled == Some(false) {
        errors.push("auto_deploy_disabled");
    }
    if !correct_repository(app) {
        errors.push("wrong_repository");
    }
    if app.environment_id.is_none() || app.destination_id.is_none() {
        errors.push("missing_node_identity");
    }
    errors
}

fn history_report(
    history: Option<&History>,
    changes: &Changes,
    direct: bool,
    possible: bool,
    automatic: Option<bool>,
) -> (Findings, Findings, Vec<Value>) {
    let Some(history) = history else {
        return (vec![], vec!["history_unavailable"], vec![]);
    };
    let release: Vec<_> = history
        .deployments
        .iter()
        .filter(|d| d.commit.as_deref() == Some(&changes.head))
        .collect();
    let webhook = release.iter().any(|d| d.is_webhook == Some(true));
    let complete = history.complete == Some(true);
    let mut errors = vec![];
    let mut unknown = vec![];
    if webhook && !possible {
        errors.push("unexpected_webhook");
    }
    if direct && !webhook {
        if complete && automatic == Some(true) {
            errors.push("missing_expected_webhook");
        } else {
            unknown.push("expected_webhook_not_verified");
        }
    }
    if direct
        && webhook
        && !release
            .iter()
            .any(|d| d.is_webhook == Some(true) && d.status.as_deref() == Some("finished"))
    {
        unknown.push("expected_deployment_not_finished");
    }
    if possible && !direct {
        unknown.push("range_only_watch_match");
    }
    if !complete {
        unknown.push("history_not_proven_complete");
    }
    let observed = release
        .iter()
        .map(|d| json!({"status":d.status,"cause":d.cause()}))
        .collect();
    (errors, unknown, observed)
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
        return Ok((vec![], vec!["runtime_identity_unverified"], None));
    };
    let before = runtime.before.as_deref().map(identity_set).transpose()?;
    let after = runtime.after.as_deref().map(identity_set).transpose()?;
    match (before, after, runtime.window_verified) {
        (Some(a), Some(b), Some(true)) => {
            let same = a == b;
            Ok((
                if !affected && !same {
                    vec!["unaffected_runtime_changed"]
                } else {
                    vec![]
                },
                vec![],
                Some(same),
            ))
        }
        _ => Ok((vec![], vec!["runtime_identity_unverified"], None)),
    }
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

fn app_report(
    app: &Application,
    snapshot: &Snapshot,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
    destinations: &mut BTreeSet<(String, String, String)>,
) -> Result<Value> {
    ensure!(
        !app.name.trim().is_empty()
            && !app.uuid.trim().is_empty()
            && !app.base_directory.trim().is_empty(),
        "Missing application identity"
    );
    let owner = app
        .base_directory
        .strip_prefix('/')
        .and_then(|base| source.get(base));
    let env = app
        .environment_id
        .as_ref()
        .map(Value::to_string)
        .unwrap_or_default();
    let dest = app
        .destination_id
        .as_ref()
        .map(Value::to_string)
        .unwrap_or_default();
    let mut errors = config_errors(app, owner);
    if !destinations.insert((env.clone(), dest.clone(), app.base_directory.clone())) {
        errors.push("duplicate_owner_on_destination");
    }
    let mut unknown = vec![];
    if app.is_auto_deploy_enabled.is_none() {
        unknown.push("auto_deploy_unverified");
    }
    let (direct, possible, consumer) = owner.map_or((false, false, false), |o| {
        let own = Paths::from([o.directory.clone()]);
        (
            matches(&changes.net, &own),
            matches(&changes.introduced, &own),
            matches(&changes.introduced, &o.dependencies),
        )
    });
    if consumer && !possible {
        unknown.push("shared_dependency_review_required");
    }
    let (e, u, observed) = history_report(
        snapshot.histories.get(&app.uuid),
        changes,
        direct,
        possible,
        app.is_auto_deploy_enabled,
    );
    errors.extend(e);
    unknown.extend(u);
    let (e, u, same) = runtime_report(snapshot.runtimes.get(&app.uuid), possible || consumer)?;
    errors.extend(e);
    unknown.extend(u);
    Ok(
        json!({"name":app.name,"uuid":app.uuid,"environment_id":env,"destination_id":dest,
        "owner":app.base_directory,"net_owner_change":direct,"introduced_owner_change":possible,
        "dependency_consumer_candidate":consumer,"observed_release_deployments":observed,
        "runtime_identity_match":same,"errors":errors,"unverified":unknown}),
    )
}

pub fn audit(
    snapshot: Value,
    source: &BTreeMap<String, Owner>,
    changes: &Changes,
) -> Result<Value> {
    let snapshot: Snapshot =
        serde_json::from_value(snapshot).context("Invalid deployment snapshot")?;
    let scope = selected_scope(&snapshot)?;
    let mut seen = BTreeSet::new();
    let mut destinations = BTreeSet::new();
    let mut results = vec![];
    let mut excluded = 0;
    for app in &snapshot.applications {
        if !scope.as_ref().map_or_else(
            || correct_repository(app),
            |s| s.contains(app.uuid.as_str()),
        ) {
            excluded += 1;
            continue;
        }
        ensure!(seen.insert(app.uuid.as_str()), "Duplicate application UUID");
        results.push(app_report(
            app,
            &snapshot,
            source,
            changes,
            &mut destinations,
        )?);
    }
    ensure!(
        scope.is_none_or(|s| s == seen),
        "Selected application scope is missing from inventory"
    );
    ensure!(
        !results.is_empty(),
        "No matching Briareus applications in supplied inventory"
    );
    let total = |key: &str| {
        results
            .iter()
            .map(|r| r[key].as_array().map_or(0, Vec::len))
            .sum::<usize>()
    };
    let complete = snapshot.inventory_complete == Some(true);
    Ok(
        json!({"base":changes.base,"head":changes.head,"net_changed_paths":changes.net,
        "introduced_changed_paths":changes.introduced,"excluded_other_repositories":excluded,
        "error_count":total("errors"),"unverified_count":total("unverified")+usize::from(!complete),
        "inventory_complete":complete,"applications":results,
        "limitations":["Dependency candidates use current Cargo/Compose closure, not webhook watches.",
            "Range-only matches require provider-specific filtering evidence.",
            "History completeness and runtime identity require independent evidence.",
            "Other repositories require their own owner contracts."]}),
    )
}
