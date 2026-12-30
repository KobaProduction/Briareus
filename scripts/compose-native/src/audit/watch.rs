//! Audited source inputs and scoped positive folder watches for enrolled resources.
mod exclusions;
mod runtime;
use super::Owner;
use exclusions::{Exclusion, drop_patterns};
use serde::Deserialize;
use std::{collections::BTreeSet, fs, path::Path};

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    #[default]
    Owner,
    Packaged,
    Relocation,
    Folders,
    Runtime,
}

#[derive(Clone, Debug)]
pub struct Inputs {
    files: BTreeSet<String>,
    runtime: Option<BTreeSet<String>>,
    folders: Option<BTreeSet<String>>,
    python_ignores: bool,
    relocation_safe: bool,
}

const EXCLUDES: &[&str] = &[
    "**/.env",
    "**/.env.*",
    "**/*.pem",
    "**/*.key",
    "**/secrets/**",
    "**/target/**",
];
const PYTHON: &[&str] = &["**/__pycache__", "**/*.py[cod]"];
const RENAMES: &[(&str, &str)] = &[
    (
        "shared/service-discovery/",
        "shared/hand-required/service-discovery/",
    ),
    ("shared/mcp-runtime/", "shared/hand-required/mcp-runtime/"),
    ("shared/hand-core/", "shared/hand-required/hand-core/"),
    ("shared/contracts/grafana/", "contracts/grafana/"),
    ("shared/contracts/skills/", "contracts/skills/"),
];

impl Inputs {
    pub(super) fn bind_grouping(&mut self, verified: bool, compact: Option<String>) {
        if !verified {
            self.folders = None;
        } else if let Some(compact) = compact
            && let Some(folders) = self.folders.as_mut()
        {
            folders.retain(|rule| !descendant(rule, super::foundation::ROOT));
            folders.insert(compact);
        }
    }

    pub(super) fn discover(root: &Path, owner: &Owner) -> Option<Self> {
        let dir = root.join(&owner.directory);
        if owner.directory == runtime::UI {
            return runtime::ui(root, &dir, owner);
        }
        eligible_compose(root, &dir, owner).then_some(())?;
        Self::rust(root, &dir, owner)
    }

    fn rust(root: &Path, dir: &Path, owner: &Owner) -> Option<Self> {
        let dockerfile = fs::read_to_string(dir.join("Dockerfile")).ok()?;
        let ignores = fs::read_to_string(dir.join("Dockerfile.dockerignore")).ok()?;
        let policy = exclusion_policy(&ignores)?;
        let copies = copy_sources(&dockerfile, owner)?;
        let (local, files) = runtime::split(copies, owner);
        let runtime = runtime::rust(root, owner, local, &ignores, policy.tests);
        let folders = package_folders(root, owner, &files);
        (plan_eligible(root, owner, &files)
            && files.iter().all(|p| exposed_by_include(p, &ignores)))
        .then_some(Self {
            files,
            runtime,
            folders,
            python_ignores: policy.python,
            relocation_safe: exclusive_renames(root),
        })
    }
}

fn eligible_compose(root: &Path, dir: &Path, owner: &Owner) -> bool {
    let Some(doc) = crate::read(&dir.join("docker-compose.coolify.yaml")).ok() else {
        return false;
    };
    let Some(services) = doc["services"].as_object() else {
        return false;
    };
    services.len() == 1
        && !any_key(&doc, &["include", "configs", "secrets"])
        && services
            .values()
            .all(|s| isolated_service(s) && root_recipe(&s["build"], root, dir, owner))
}

fn any_key(value: &serde_json::Value, keys: &[&str]) -> bool {
    keys.iter().any(|key| value.get(key).is_some())
}

fn isolated_service(service: &serde_json::Value) -> bool {
    !any_key(
        service,
        &[
            "extends",
            "env_file",
            "label_file",
            "configs",
            "secrets",
            "develop",
        ],
    ) && service["volumes"]
        .as_array()
        .is_none_or(|v| v.iter().all(named_volume))
}

fn named_volume(mount: &serde_json::Value) -> bool {
    if let Some(short) = mount.as_str() {
        let Some((source, target)) = short.split_once(':') else {
            return false;
        };
        return !source.is_empty()
            && source.starts_with(|c: char| c.is_ascii_alphanumeric())
            && source
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
            && target.starts_with('/');
    }
    mount["type"] == "volume" || mount["type"] == "tmpfs"
}

fn root_recipe(build: &serde_json::Value, root: &Path, dir: &Path, owner: &Owner) -> bool {
    let Some(context) = build["context"].as_str() else {
        return false;
    };
    build.as_object().is_some_and(|b| b.len() == 2)
        && dir.join(context).canonicalize().ok().as_deref() == Some(root)
        && build["dockerfile"].as_str() == Some(format!("{}/Dockerfile", owner.directory).as_str())
}

#[derive(Debug, PartialEq)]
struct IgnorePolicy {
    python: bool,
    tests: bool,
}

fn exclusion_policy(source: &str) -> Option<IgnorePolicy> {
    let rules: Vec<_> = source
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .collect();
    if rules.first().copied()? != "**" {
        return None;
    }
    let tail = &rules[1..];
    let start = tail.iter().position(|s| !s.starts_with('!'))?;
    checked_exclusions(&tail[start..])
}

pub(super) fn known_exclusion(line: &str) -> bool {
    EXCLUDES.contains(&line) || PYTHON.contains(&line) || exclusions::RUST_TESTS.contains(&line)
}

fn checked_exclusions(tail: &[&str]) -> Option<IgnorePolicy> {
    let rules = tail.strip_suffix(exclusions::RUST_TESTS);
    let common = rules.unwrap_or(tail);
    let base = common.strip_prefix(PYTHON);
    (base.unwrap_or(common) == EXCLUDES).then_some(IgnorePolicy {
        python: base.is_some(),
        tests: rules.is_some(),
    })
}

fn copy_sources(source: &str, owner: &Owner) -> Option<BTreeSet<String>> {
    let mut files = BTreeSet::new();
    for line in source.lines().map(str::trim) {
        let op = line.split_whitespace().next().unwrap_or("");
        if unsupported_instruction(line, op) {
            return None;
        }
        if !op.eq_ignore_ascii_case("COPY") {
            continue;
        }
        copy_line(line, owner, &mut files)?;
    }
    (!files.is_empty()).then_some(files)
}

fn unsupported_instruction(line: &str, op: &str) -> bool {
    op.eq_ignore_ascii_case("ADD")
        || op.eq_ignore_ascii_case("ONBUILD")
        || is_parser_escape(line)
        || line
            .split_ascii_whitespace()
            .any(|word| word.starts_with("--mount=") && !word.starts_with("--mount=type=cache,"))
}

fn is_parser_escape(line: &str) -> bool {
    line.strip_prefix('#')
        .and_then(|s| s.split_once('='))
        .is_some_and(|(key, _)| key.trim().eq_ignore_ascii_case("escape"))
}

fn copy_line(line: &str, owner: &Owner, files: &mut BTreeSet<String>) -> Option<()> {
    let parts: Vec<_> = line
        .strip_prefix("COPY ")?
        .split_ascii_whitespace()
        .collect();
    if parts.len() < 2 {
        return None;
    }
    if parts[0].starts_with("--from=") {
        return Some(());
    }
    for path in &parts[..parts.len() - 1] {
        add_copy(path, owner, files)?;
    }
    Some(())
}

fn add_copy(path: &str, owner: &Owner, files: &mut BTreeSet<String>) -> Option<()> {
    if !valid_source(path) {
        return None;
    }
    let local = (owner.directory == runtime::UI).then(|| format!("{}/{path}", owner.directory));
    let path = local.as_deref().unwrap_or(path);
    if !descendant(path, &owner.directory) && !under_dependency(path, owner) {
        return None;
    }
    files.insert(if path.ends_with('/') {
        format!("{path}**")
    } else {
        path.to_string()
    });
    Some(())
}

fn valid_source(path: &str) -> bool {
    path.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
        && !path.starts_with('/')
        && !path.starts_with('-')
        && path
            .trim_end_matches('/')
            .split('/')
            .all(|c| !matches!(c, "" | "." | ".."))
}

fn under_dependency(path: &str, owner: &Owner) -> bool {
    (path.starts_with("shared/") || path.starts_with("contracts/"))
        && owner
            .dependencies
            .iter()
            .any(|d| path.strip_prefix(d).is_some_and(|s| s.starts_with('/')))
}

fn exposed_by_include(file: &str, ignores: &str) -> bool {
    ignores
        .lines()
        .map(str::trim)
        .filter_map(|s| s.strip_prefix('!'))
        .any(|allow| {
            let parent = allow.trim_end_matches('/');
            file == allow || file == parent || descendant(file, parent)
        })
}

fn plan_eligible(root: &Path, owner: &Owner, files: &BTreeSet<String>) -> bool {
    if !root.join(&owner.directory).join("Cargo.toml").is_file() {
        return false;
    }
    files.iter().all(|file| {
        let path = root.join(file.trim_end_matches("/**"));
        if file.ends_with("/**") {
            path.is_dir()
        } else {
            path.is_file()
        }
    })
}

fn package_folders(
    root: &Path,
    owner: &Owner,
    files: &BTreeSet<String>,
) -> Option<BTreeSet<String>> {
    files
        .iter()
        .map(|input| package_folder(root, owner, input))
        .collect()
}

fn package_folder(root: &Path, owner: &Owner, input: &str) -> Option<String> {
    let dir = owner
        .dependencies
        .iter()
        .filter(|dir| descendant(input, dir))
        .max_by_key(|dir| dir.len())?;
    if !private_dependency_root(dir) || !regular_repo_directory(root, dir) {
        return None;
    }
    Some(format!("{dir}/**"))
}

fn private_dependency_root(dir: &str) -> bool {
    valid_source(dir) && (dir.starts_with("shared/") || dir.starts_with("contracts/"))
}

fn regular_repo_directory(root: &Path, dir: &str) -> bool {
    let path = root.join(dir);
    path.is_dir() && path.canonicalize().is_ok_and(|real| real == path)
}

#[derive(Debug)]
pub struct Rules {
    owner: Option<String>,
    includes: BTreeSet<String>,
    exclusions: Vec<Exclusion>,
}

impl Rules {
    fn own_directory(owner: &Owner) -> Self {
        Self {
            owner: Some(owner.directory.clone()),
            includes: BTreeSet::new(),
            exclusions: vec![],
        }
    }

    pub fn from_owner(owner: &Owner, profile: Profile) -> Option<Self> {
        let rules = Self::own_directory(owner);
        if profile == Profile::Owner {
            return Some(rules);
        }
        let inputs = owner.watch_inputs.as_ref()?;
        if profile == Profile::Runtime {
            return runtime::rules(inputs, owner);
        }
        Self::legacy(rules, inputs, profile)
    }

    fn legacy(mut rules: Self, inputs: &Inputs, profile: Profile) -> Option<Self> {
        if inputs.files.is_empty() {
            return None;
        }
        if profile == Profile::Folders {
            rules.includes = inputs.folders.clone()?;
            return Some(rules);
        }
        rules.includes = inputs.files.clone();
        if profile == Profile::Relocation {
            rules.add_relocation(inputs)?;
        }
        rules.exclusions = drop_patterns(inputs.python_ignores);
        Some(rules)
    }

    fn add_relocation(&mut self, inputs: &Inputs) -> Option<()> {
        if !inputs.relocation_safe {
            return None;
        }
        self.includes
            .extend(inputs.files.iter().filter_map(|s| alias(s)));
        Some(())
    }

    pub fn text(&self) -> String {
        self.includes
            .iter()
            .cloned()
            .chain(self.exclusions.iter().flat_map(Exclusion::lines))
            .chain(self.owner.iter().map(|dir| format!("{dir}/**")))
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn hits(&self, path: &str) -> bool {
        if self.owner.as_ref().is_some_and(|dir| descendant(path, dir)) {
            return true;
        }
        self.includes.iter().any(|rule| matches_input(rule, path))
            && !self.exclusions.iter().any(|rule| rule.hits(path))
    }
}

fn exclusive_renames(root: &Path) -> bool {
    RENAMES.iter().all(|(old, new)| {
        let old_source =
            root.join(old).join("Cargo.toml").exists() || root.join(old).join("src").exists();
        let new_source =
            root.join(new).join("Cargo.toml").exists() || root.join(new).join("src").exists();
        !(old_source && new_source)
    })
}

fn alias(path: &str) -> Option<String> {
    RENAMES.iter().find_map(|&(old, new)| {
        path.strip_prefix(old)
            .map(|p| format!("{new}{p}"))
            .or_else(|| path.strip_prefix(new).map(|p| format!("{old}{p}")))
    })
}

fn descendant(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|suffix| suffix.starts_with('/'))
}

fn matches_input(rule: &str, path: &str) -> bool {
    rule.strip_suffix("/**")
        .map_or(path == rule, |dir| descendant(path, dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grouped_inputs() -> Inputs {
        Inputs {
            files: BTreeSet::new(),
            runtime: None,
            folders: Some(BTreeSet::from([
                "shared/hand-required/hand-core/**".into(),
                "shared/hand-required/mcp-runtime/**".into(),
                "shared/hand-required/service-discovery/**".into(),
                "shared/telemetry/**".into(),
            ])),
            python_ignores: false,
            relocation_safe: true,
        }
    }

    #[test]
    fn compaction_removes_only_verified_foundation_children() {
        let mut inputs = grouped_inputs();
        inputs.bind_grouping(true, Some("shared/hand-required/**".into()));
        assert_eq!(
            inputs.folders.unwrap(),
            BTreeSet::from([
                "shared/hand-required/**".into(),
                "shared/telemetry/**".into()
            ])
        );
    }

    #[test]
    fn unverified_grouping_has_no_folder_profile() {
        let mut inputs = grouped_inputs();
        inputs.bind_grouping(false, None);
        assert!(inputs.folders.is_none());
    }
}
