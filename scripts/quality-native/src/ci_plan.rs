//! Native GitHub CI work selection. Uses Compose owner/Cargo dependency
//! inventory; never constructs a second deployment catalog.
use anyhow::{Context, Result, bail, ensure};
use briareus_compose::{audit, owner_paths, read};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, io::Write, path::Path};

const FULL_TRIGGERS: &[&str] = &[
    ".github/workflows/",
    ".github/actions/",
    "Dockerfile",
    "scripts/quality-native/",
    "scripts/compose-native/",
    "scripts/local-native/",
    "scripts/brand-native/",
    ".githooks/",
    "tests/",
];
#[derive(Debug, Clone)]
struct Area {
    name: String,
    prefix: String,
}

fn discovery(root: &Path) -> Result<Vec<Area>> {
    owner_paths(&root.join("services"))?
        .iter()
        .map(|file| owner_area(root, file))
        .collect()
}

fn owner_area(root: &Path, file: &Path) -> Result<Area> {
    let directory = file.parent().context("Compose source has no parent")?;
    let relative = directory
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/");
    let model = read(file)?;
    Ok(Area {
        name: owner_name(directory, &model)?,
        prefix: format!("{relative}/"),
    })
}

fn owner_name(directory: &Path, model: &Value) -> Result<String> {
    let services = model["services"]
        .as_object()
        .context("Compose missing services")?;
    ensure!(!services.is_empty(), "Empty Compose owner");
    if services.len() == 1 {
        let key = services.keys().next().expect("checked non-empty");
        return Ok(key.strip_suffix("-mcp-hand").unwrap_or(key).to_owned());
    }
    Ok(directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned())
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    values
        .into_iter()
        .filter(|v| seen.insert(v.clone()))
        .collect()
}
fn matches(path: &str, prefix: &str) -> bool {
    path == prefix || path.starts_with(prefix)
}
fn deployment_changed(path: &str) -> bool {
    path.starts_with("deploy/")
        || (path.starts_with("services/")
            && (path.contains("docker-compose") || path.contains("Dockerfile")))
}
fn area_for<'a>(path: &str, areas: &'a [Area]) -> Option<&'a Area> {
    areas.iter().find(|a| matches(path, &a.prefix))
}

fn normalize_paths(changed: &[String]) -> Vec<String> {
    changed
        .iter()
        .map(|path| path.trim().trim_start_matches("./"))
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect()
}

fn choose_areas(root: &Path, paths: &[String], areas: &[Area]) -> Result<Vec<String>> {
    let mut chosen = Vec::new();
    let mut shared = Vec::new();
    for path in paths {
        if let Some(owner) = area_for(path, areas) {
            if !path.contains("/tests/") {
                chosen.push(owner.name.clone());
            }
        } else if ["shared/", "deploy/templates/", "contracts/"]
            .iter()
            .any(|dir| path.starts_with(dir))
        {
            shared.push(path.as_str());
        }
    }
    if !shared.is_empty() {
        chosen.extend(shared_consumers(root, &shared, areas)?);
    }
    Ok(unique(chosen))
}

// Read each Cargo manifest once per push. The reusable Hand selector uses
// the same dependency rules for every changed path, including mixed pushes.
fn shared_consumers(root: &Path, paths: &[&str], areas: &[Area]) -> Result<Vec<String>> {
    let graph = audit::owners(root)?;
    let mut selected = Vec::new();
    for area in areas {
        let dir = area.prefix.trim_end_matches('/');
        let owner = graph
            .get(dir)
            .context("CI owner absent from dependency graph")?;
        if paths.iter().any(|path| audit::ci::affected(owner, path)) {
            selected.push(area.name.clone());
        }
    }
    Ok(selected)
}

fn needs_full(paths: &[String], force_full: bool) -> bool {
    force_full
        || paths.is_empty()
        || paths.iter().any(|path| {
            path.ends_with(".py")
                || (!path.starts_with("tests/fixtures/provider-extension/")
                    && FULL_TRIGGERS.iter().any(|trigger| matches(path, trigger)))
        })
}

fn needs_postgres(paths: &[String], chosen: &[String]) -> bool {
    chosen
        .iter()
        .any(|s| ["control-panel-api", "skills-manager"].contains(&s.as_str()))
        || paths
            .iter()
            .any(|p| p.starts_with("services/control-panel/api/tests/"))
}

pub fn plan(root: &Path, changed: &[String], force_full: bool) -> Result<Value> {
    let areas = discovery(root)?;
    let paths = normalize_paths(changed);
    let chosen = choose_areas(root, &paths, &areas)?;
    // A reintroduced Python source must select the complete native guard.
    if needs_full(&paths, force_full) {
        return Ok(json!({
            "postgres": true, "full": true, "compose": true,
            "areas": ["full"],
        }));
    }
    Ok(json!({
        "postgres": needs_postgres(&paths, &chosen),
        "full": false,
        "compose": paths.iter().any(|p| deployment_changed(p)),
        "areas": if chosen.is_empty() { vec!["non-code".to_owned()] } else { chosen },
    }))
}

#[derive(Default)]
struct PlanOptions<'a> {
    changed: Vec<String>,
    force: bool,
    github: Option<&'a Path>,
}

fn parse_options(args: &[String]) -> Result<PlanOptions<'_>> {
    let mut options = PlanOptions::default();
    let mut args = args.iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--force-full" => options.force = true,
            "--github-output" => {
                options.github = Some(Path::new(
                    args.next().context("--github-output requires path")?,
                ));
            }
            _ if a.starts_with('-') => bail!("Unknown CI plan option {a}"),
            _ => options.changed.push(a.clone()),
        }
    }
    Ok(options)
}

fn write_github_output(path: &Path, result: &Value) -> Result<()> {
    let mut file = fs::File::create(path)?;
    for (key, value) in result.as_object().context("CI plan must be object")? {
        let rendered = if let Some(b) = value.as_bool() {
            b.to_string()
        } else {
            serde_json::to_string(value)?
        };
        writeln!(file, "{key}={rendered}")?;
    }
    Ok(())
}

pub fn emit(root: &Path, args: &[String]) -> Result<()> {
    let options = parse_options(args)?;
    let result = plan(root, &options.changed, options.force)?;
    if let Some(path) = options.github {
        write_github_output(path, &result)?;
    }
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }
    #[test]
    fn contracts_use_only_declared_consumers() {
        let paths = [
            "contracts/waylane/src/lib.rs",
            "contracts/grafana-extra/src/other.rs",
        ];
        let chosen = shared_consumers(&root(), &paths, &discovery(&root()).unwrap()).unwrap();
        assert_eq!(
            chosen.into_iter().collect::<BTreeSet<_>>(),
            BTreeSet::from(["control-panel-api".into(), "waylane".into()])
        );
    }

    #[test]
    fn full_plan_selects_native_owner_contracts() {
        let root = root();
        let a = plan(&root, &[], true).unwrap();
        assert_eq!(a["postgres"], true);
        assert_eq!(a["compose"], true);
        assert_eq!(a["areas"], json!(["full"]));
        assert_eq!(
            a,
            plan(&root, &["scripts/quality-native/Cargo.lock".into()], false).unwrap()
        );
    }
    #[test]
    fn source_owner_and_native_crate_targets_are_separate() {
        let root = root();
        for (source, expected) in [
            ("services/gateway/src/main.rs", "gateway"),
            (
                "services/control-panel/api/src/main.rs",
                "control-panel-api",
            ),
            ("services/hands/server/src/main.rs", "server"),
            ("services/hands/web/playwright/src/main.rs", "playwright"),
        ] {
            let a = plan(&root, &[source.into()], false).unwrap();
            assert_eq!(a["full"], false);
            assert_eq!(a["areas"], json!([expected]));
        }
    }

    #[test]
    fn foundation_native_crate_selects_real_consumers() {
        let path = "shared/hand-required/hand-core/src/accounts.rs";
        let a = plan(&root(), &[path.into()], false).unwrap();
        assert_eq!(a["full"], false);
        let areas = a["areas"].as_array().unwrap();
        assert!(areas.contains(&json!("github")));
        assert!(areas.contains(&json!("server")));
        assert!(!areas.contains(&json!("gateway")));
        assert!(!areas.contains(&json!("appium")));
    }
    #[test]
    fn scripts_workflows_and_unknown_python_fail_to_full_coverage() {
        let root = root();
        for name in [
            ".github/workflows/ci.yaml",
            "scripts/quality-native/src/main.rs",
            "services/unknown/src/new.py",
        ] {
            assert_eq!(plan(&root, &[name.into()], false).unwrap()["full"], true);
        }
        assert_eq!(
            plan(&root, &["services/unknown/src/new.py".into()], false).unwrap()["full"],
            true
        );
    }
    #[test]
    fn deploy_paths_select_composition_and_owner_contracts() {
        let root = root();
        let a = plan(
            &root,
            &["services/hands/server/docker-compose.yaml".into()],
            false,
        )
        .unwrap();
        assert_eq!(a["full"], false);
        assert_eq!(a["compose"], true);
        assert_eq!(a["areas"], json!(["server"]));
        let a = plan(
            &root,
            &["services/control-panel/api/tests/native_postgres.rs".into()],
            false,
        )
        .unwrap();
        assert_eq!(a["postgres"], true);
        assert_eq!(a["areas"], json!(["non-code"]));
    }
}
