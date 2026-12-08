//! Native GitHub CI work selection. Uses Compose owner/Cargo dependency
//! inventory; never constructs a second deployment catalog.
use anyhow::{Context, Result, bail, ensure};
use briareus_compose::{audit, owner_paths, read};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, io::Write, path::Path};

const FULL_TRIGGERS: &[&str] = &[
    ".github/workflows/",
    "Dockerfile",
    "scripts/quality-native/",
    "scripts/compose-native/",
    "scripts/local-native/",
    "scripts/brand-native/",
    ".githooks/",
    "tests/",
    "engines/",
];
// Native deployment contracts run in the Compose and local-native Cargo suites.
const DEPLOYMENT_CONTRACTS: &[&str] = &[];

#[derive(Debug, Clone)]
struct Area {
    name: String,
    prefix: String,
    mypy_paths: Vec<String>,
}

fn discovery(root: &Path) -> Result<Vec<Area>> {
    let mut areas = Vec::new();
    for file in owner_paths(&root.join("services"))? {
        let directory = file.parent().context("Compose source has no parent")?;
        let relative = directory
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        let model = read(&file)?;
        let services = model["services"]
            .as_object()
            .context("Compose missing services")?;
        ensure!(!services.is_empty(), "Empty Compose owner");
        let name = if services.len() == 1 {
            let key = services.keys().next().expect("checked non-empty");
            key.strip_suffix("-mcp-hand").unwrap_or(key).to_owned()
        } else {
            directory
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        };
        let mut mypy_paths = Vec::new();
        if directory.join("pyproject.toml").is_file() {
            let src = directory.join("src");
            if src.is_dir() {
                for entry in fs::read_dir(src)? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() && entry.path().join("__init__.py").is_file() {
                        mypy_paths.push(format!("{relative}/src"));
                        break;
                    }
                }
            }
        }
        areas.push(Area {
            name,
            prefix: format!("{relative}/"),
            mypy_paths,
        });
    }
    Ok(areas)
}

fn contracts_for(_name: &str) -> &'static [&'static str] {
    &[]
}

fn collect_tests(
    root: &Path,
    dir: &Path,
    recursive: bool,
    found: &mut BTreeSet<String>,
) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file = entry.path();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() && recursive && !entry.file_name().to_string_lossy().starts_with('.') {
            collect_tests(root, &file, true, found)?;
        } else if kind.is_file() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("test_") && name.ends_with(".py") {
                ensure!(file.starts_with(root), "Contract outside repository");
                found.insert(name.trim_end_matches(".py").to_string());
            }
        }
    }
    Ok(())
}

pub fn all_contracts(root: &Path) -> Result<Vec<String>> {
    let mut found = BTreeSet::new();
    collect_tests(root, &root.join("tests"), true, &mut found)?;
    for area in discovery(root)? {
        let dir = root.join(area.prefix.trim_end_matches('/'));
        collect_tests(root, &dir.join("tests"), false, &mut found)?;
    }
    collect_tests(root, &root.join("shared"), true, &mut found)?;
    Ok(found.into_iter().collect())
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
fn glob_dir(path: &str, glob: &str) -> bool {
    // All native owner dependency selectors are directory/** patterns.
    if let Some(prefix) = glob.strip_suffix("/**") {
        path.starts_with(&format!("{prefix}/"))
    } else {
        path == glob
    }
}
fn shared_consumers(root: &Path, path: &str, areas: &[Area]) -> Result<Vec<String>> {
    let sources = audit::owners(root)?;
    let mut selected = Vec::new();
    for area in areas {
        let dir = area.prefix.trim_end_matches('/');
        if sources.get(dir).is_some_and(|s| {
            s.dependencies
                .iter()
                .any(|d| glob_dir(path, &format!("{d}/**")))
        }) {
            selected.push(area.name.clone());
        }
    }
    Ok(selected)
}
fn deployment_changed(path: &str) -> bool {
    path.starts_with("deploy/")
        || path.starts_with("scripts/briareus_")
        || (path.starts_with("services/")
            && (path.contains("docker-compose")
                || path.contains("Dockerfile")
                || path.ends_with("requirements.lock")))
}
fn source_roots(root: &Path, areas: &[Area]) -> Result<Vec<String>> {
    let mut all = BTreeSet::new();
    for a in areas {
        all.extend(a.mypy_paths.iter().cloned());
    }
    // Shared Python was removed from V1, but do not mask unexpected new owners.
    fn walk(root: &Path, dir: &Path, depth: usize, output: &mut BTreeSet<String>) -> Result<()> {
        if depth == 0 || !dir.is_dir() {
            return Ok(());
        }
        for item in fs::read_dir(dir)? {
            let item = item?;
            let path = item.path();
            if item.file_type()?.is_dir() {
                if path.join("__init__.py").is_file()
                    && path
                        .parent()
                        .and_then(Path::file_name)
                        .is_some_and(|x| x == "src")
                {
                    output.insert(
                        path.parent()
                            .unwrap()
                            .strip_prefix(root)?
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
                walk(root, &path, depth - 1, output)?;
            }
        }
        Ok(())
    }
    walk(root, &root.join("shared"), 5, &mut all)?;
    Ok(all.into_iter().collect())
}
fn area_for<'a>(path: &str, areas: &'a [Area]) -> Option<&'a Area> {
    areas.iter().find(|a| matches(path, &a.prefix))
}

pub fn plan(root: &Path, changed: &[String], force_full: bool) -> Result<Value> {
    let areas = discovery(root)?;
    let paths: Vec<String> = changed
        .iter()
        .filter_map(|s| {
            let trimmed = s.trim().trim_start_matches("./");
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        })
        .collect();
    let mut chosen = Vec::new();
    let mut unknown_python = false;
    let native_exempt = [
        "shared/hand-core/",
        "shared/mcp-runtime/",
        "shared/service-discovery/",
        "shared/oidc-verifier/",
    ];
    for path in &paths {
        if let Some(owner) = area_for(path, &areas) {
            if !path.contains("/tests/") {
                chosen.push(owner.name.clone());
            }
        } else if path.starts_with("shared/") || path.starts_with("deploy/templates/") {
            if !native_exempt.iter().any(|prefix| path.starts_with(prefix)) {
                chosen.extend(shared_consumers(root, path, &areas)?);
            }
        } else if path.starts_with("services/") && path.ends_with(".py") {
            unknown_python = true;
        }
    }
    let chosen = unique(chosen);
    let global = paths
        .iter()
        .any(|p| FULL_TRIGGERS.iter().any(|trigger| matches(p, trigger)));
    if force_full || paths.is_empty() || unknown_python || global {
        return Ok(json!({
            "postgres": true, "full": true, "compose": true,
            "areas": ["full"],
            "mypy_paths": [],
            "ruff_paths": [],
            "contract_modules": all_contracts(root)?,
        }));
    }
    let deployment = paths.iter().any(|p| deployment_changed(p));
    let postgres = chosen
        .iter()
        .any(|s| ["control-panel-api", "skills-manager"].contains(&s.as_str()))
        || paths
            .iter()
            .any(|p| p.starts_with("services/control-panel/api/tests/"));
    let mut mypy = Vec::new();
    for name in &chosen {
        if let Some(a) = areas.iter().find(|a| &a.name == name) {
            mypy.extend(a.mypy_paths.iter().cloned());
        }
    }
    let all_roots = source_roots(root, &areas)?;
    for candidate in all_roots.iter().filter(|c| c.starts_with("shared/")) {
        if paths
            .iter()
            .any(|p| p.starts_with(&format!("{candidate}/")) && p.ends_with(".py"))
        {
            mypy.push(candidate.clone());
        }
    }
    let ruff = unique(
        paths
            .iter()
            .filter(|p| p.ends_with(".py") && root.join(p).is_file())
            .cloned(),
    );
    let modules = all_contracts(root)?;
    let mut tests = Vec::new();
    for name in &chosen {
        tests.extend(contracts_for(name).iter().map(|s| (*s).to_string()));
        if let Some(area) = areas.iter().find(|a| &a.name == name) {
            collect_tests(
                root,
                &root.join(area.prefix.trim_end_matches('/')).join("tests"),
                false,
                &mut BTreeSet::new(),
            )?;
            let mut tests_in_owner = BTreeSet::new();
            collect_tests(
                root,
                &root.join(area.prefix.trim_end_matches('/')).join("tests"),
                false,
                &mut tests_in_owner,
            )?;
            tests.extend(tests_in_owner);
        }
    }
    for path in &paths {
        let stem = Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if path.ends_with(".py") && modules.iter().any(|m| m == stem) {
            tests.push(stem.into());
        }
    }
    if deployment {
        tests.extend(DEPLOYMENT_CONTRACTS.iter().map(|s| (*s).to_owned()));
    }
    Ok(json!({
        "postgres": postgres, "full": false, "compose": deployment,
        "areas": if chosen.is_empty() { vec!["non-code".to_owned()] } else { chosen },
        "mypy_paths": unique(mypy),
        "ruff_paths": ruff,
        "contract_modules": unique(tests),
    }))
}

pub fn emit(root: &Path, args: &[String]) -> Result<()> {
    let mut changed = Vec::new();
    let mut force = false;
    let mut github: Option<&Path> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--force-full" => force = true,
            "--github-output" => {
                i += 1;
                github = Some(Path::new(
                    args.get(i).context("--github-output requires path")?,
                ));
            }
            _ if a.starts_with('-') => bail!("Unknown CI plan option {a}"),
            _ => changed.push(a.clone()),
        }
        i += 1;
    }
    let result = plan(root, &changed, force)?;
    if let Some(path) = github {
        let mut file = fs::File::create(path)?;
        for (key, value) in result.as_object().context("CI plan must be object")? {
            let rendered = if let Some(b) = value.as_bool() {
                b.to_string()
            } else {
                serde_json::to_string(value)?
            };
            writeln!(file, "{key}={rendered}")?;
        }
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
    fn full_plan_selects_current_real_contracts_and_engine_fixture() {
        let root = root();
        let a = plan(&root, &[], true).unwrap();
        assert_eq!(a["postgres"], true);
        assert_eq!(a["compose"], true);
        assert_eq!(a["areas"], json!(["full"]));
        assert_eq!(a["mypy_paths"], json!([]));
        assert_eq!(a["ruff_paths"], json!([]));
        assert_eq!(a["contract_modules"], json!([]));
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
        let a = plan(&root, &["shared/hand-core/src/accounts.rs".into()], false).unwrap();
        assert_eq!(a["full"], false);
        assert_eq!(a["mypy_paths"], json!([]));
        assert!(a["areas"].as_array().unwrap().len() == 1);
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
        assert_eq!(a["contract_modules"], json!([]));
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
