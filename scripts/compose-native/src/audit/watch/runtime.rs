//! Exact owner inputs for a single source-built image. Never guess a broad fallback.
use super::{
    Inputs, Owner, Rules, any_key, copy_sources, descendant, exclusions::production_patterns,
    exposed_by_include, isolated_service,
};
use std::{collections::BTreeSet, fs, path::Path};

pub(super) const UI: &str = "services/control-panel/ui";
type Paths = BTreeSet<String>;

pub(super) fn split(copies: Paths, owner: &Owner) -> (Paths, Paths) {
    copies
        .into_iter()
        .partition(|p| descendant(p, &owner.directory))
}

fn complete(root: &Path, owner: &Owner, mut local: Paths) -> Option<Paths> {
    if local.is_empty() || !local.iter().all(|p| valid_copy(root, p)) {
        return None;
    }
    for file in [
        "Dockerfile",
        "Dockerfile.dockerignore",
        "docker-compose.coolify.yaml",
    ] {
        local.insert(format!("{}/{file}", owner.directory));
    }
    Some(local)
}

fn valid_copy(root: &Path, rule: &str) -> bool {
    let path = root.join(rule.trim_end_matches("/**"));
    let expected = if rule.ends_with("/**") {
        path.is_dir()
    } else {
        path.is_file()
    };
    expected && path.canonicalize().is_ok_and(|real| real == path)
}

pub(super) fn rust(
    root: &Path,
    owner: &Owner,
    local: Paths,
    ignores: &str,
    excludes_tests: bool,
) -> Option<Paths> {
    if !excludes_tests || !local.iter().all(|p| exposed_by_include(p, ignores)) {
        return None;
    }
    complete(root, owner, local)
}

fn ui_recipe(dir: &Path) -> bool {
    let Ok(doc) = crate::read(&dir.join("docker-compose.coolify.yaml")) else {
        return false;
    };
    let Some(services) = doc["services"].as_object() else {
        return false;
    };
    let expected = serde_json::json!({"context":".", "dockerfile":"Dockerfile"});
    services.len() == 1
        && !any_key(&doc, &["include", "configs", "secrets"])
        && services
            .values()
            .all(|s| isolated_service(s) && s["build"] == expected)
}

pub(super) fn ui(root: &Path, dir: &Path, owner: &Owner) -> Option<Inputs> {
    ui_recipe(dir).then_some(())?;
    let source = fs::read_to_string(dir.join("Dockerfile")).ok()?;
    let mut local = complete(root, owner, copy_sources(&source, owner)?)?;
    local.insert(format!("{UI}/.dockerignore"));
    Some(Inputs {
        runtime: Some(local),
        files: Paths::new(),
        folders: None,
        python_ignores: false,
        relocation_safe: false,
    })
}

pub(super) fn rules(inputs: &Inputs, owner: &Owner) -> Option<Rules> {
    let mut includes = inputs.runtime.clone()?;
    includes.extend(inputs.files.iter().cloned());
    let exclusions = if owner.directory == UI {
        vec![]
    } else {
        production_patterns(inputs.python_ignores)
    };
    Some(Rules {
        owner: None,
        includes,
        exclusions,
    })
}
