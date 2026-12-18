use super::Owner;
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

const ROOT: &str = "shared/hand-required";
const CORE: &str = "hand-core";
const MCP: &str = "mcp-runtime";
const DISCOVERY: &str = "service-discovery";
const FULL: &[&str] = &[CORE, MCP, DISCOVERY];
const APPIUM: &str = "services/hands/appium";
const GATEWAY: &str = "services/gateway";
const FULL_OWNERS: &[&str] = &[
    "services/control-panel/api",
    "services/hands/analysis-g",
    "services/hands/analysis-r",
    "services/hands/ghidra",
    "services/hands/infrastructure/coolify",
    "services/hands/observability/grafana",
    "services/hands/observability/signoz",
    "services/hands/radare2",
    "services/hands/serena",
    "services/hands/server",
    "services/hands/skills-manager",
    "services/hands/svc/github",
    "services/hands/svc/gitlab",
    "services/hands/web/playwright",
];

fn expected(owner: &str) -> &'static [&'static str] {
    if FULL_OWNERS.contains(&owner) {
        return FULL;
    }
    match owner {
        APPIUM => &[MCP, DISCOVERY],
        GATEWAY => &[DISCOVERY],
        _ => &[],
    }
}

pub(super) struct VerifiedFoundation;

impl VerifiedFoundation {
    pub(super) fn check(root: &Path, owners: &BTreeMap<String, Owner>) -> Result<Self> {
        check_children(root)?;
        check_memberships(owners)?;
        for name in FULL_OWNERS.iter().copied().chain([APPIUM, GATEWAY]) {
            check_packaging(root, name)?;
        }
        Ok(Self)
    }

    pub(super) fn patterns(&self, owner: &Owner) -> Vec<String> {
        expected(&owner.directory)
            .iter()
            .map(|name| format!("{ROOT}/{name}/**"))
            .collect()
    }

    pub(super) fn compact_candidate(&self, owner: &Owner) -> Option<String> {
        (expected(&owner.directory) == FULL).then(|| format!("{ROOT}/**"))
    }
}

fn check_children(root: &Path) -> Result<()> {
    let path = root.join(ROOT);
    ensure!(
        path.symlink_metadata()?.file_type().is_dir(),
        "Foundation root is not a directory"
    );
    let entries = fs::read_dir(path)?
        .map(directory_child)
        .collect::<Result<BTreeSet<_>>>()?;
    ensure!(
        approved_children(&entries),
        "Foundation child inventory changed"
    );
    Ok(())
}

fn directory_child(entry: std::io::Result<fs::DirEntry>) -> Result<String> {
    let item = entry?;
    ensure!(
        item.file_type()?.is_dir(),
        "Unexpected non-directory in foundation root"
    );
    item.file_name()
        .into_string()
        .ok()
        .context("Non-UTF-8 foundation child")
}

fn approved_children(entries: &BTreeSet<String>) -> bool {
    entries.len() == FULL.len() && FULL.iter().all(|child| entries.contains(*child))
}

fn cargo_children(owner: &Owner) -> BTreeSet<&str> {
    owner
        .dependencies
        .iter()
        .filter_map(|path| path.strip_prefix(ROOT))
        .filter_map(|path| {
            if path.is_empty() {
                Some(path)
            } else {
                path.strip_prefix('/')
            }
        })
        .collect()
}

fn check_memberships(owners: &BTreeMap<String, Owner>) -> Result<()> {
    for name in FULL_OWNERS.iter().copied().chain([APPIUM, GATEWAY]) {
        ensure!(
            owners.contains_key(name),
            "Foundation deployment owner missing"
        );
    }
    for (name, owner) in owners {
        let expected = expected(name).iter().copied().collect();
        ensure!(
            name == &owner.directory && cargo_children(owner) == expected,
            "Foundation Cargo membership changed"
        );
    }
    Ok(())
}

fn check_packaging(root: &Path, owner: &str) -> Result<()> {
    let dir = root.join(owner);
    let docker = fs::read_to_string(dir.join("Dockerfile"))?;
    let ignore = fs::read_to_string(dir.join("Dockerfile.dockerignore"))?;
    ensure!(
        copy_rules_match(&docker, expected(owner)),
        "Foundation Docker membership changed"
    );
    ensure!(
        ignore_rules_match(&ignore, expected(owner)),
        "Foundation Docker context changed"
    );
    Ok(())
}

fn foundation_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#') && line.contains(ROOT))
}

fn copy_rules_match(text: &str, children: &[&str]) -> bool {
    let expected = children
        .iter()
        .flat_map(|child| {
            ["Cargo.toml", "src/"].map(|file| {
                let path = format!("{ROOT}/{child}/{file}");
                format!("COPY {path} {path}")
            })
        })
        .collect::<BTreeSet<_>>();
    text.lines().all(known_copy_context) && exact_lines(text, &expected)
}

fn known_copy_context(line: &str) -> bool {
    let line = line.trim();
    if line.starts_with('#') {
        return true;
    }
    let parts: Vec<_> = line.split_ascii_whitespace().collect();
    match parts.as_slice() {
        ["ADD" | "ONBUILD", ..] => false,
        ["COPY", "--from=build", _, _] => true,
        ["COPY", sources @ .., _] => {
            !sources.is_empty() && sources.iter().all(|source| known_copy_source(source))
        }
        _ => !line.contains("--mount=type=bind"),
    }
}

fn known_copy_source(source: &str) -> bool {
    let path = source.trim_end_matches('/');
    ["shared/", "contracts/", "services/"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
        && !source.contains(['*', '?', '[', ']', '\\'])
}

fn ignore_rules_match(text: &str, children: &[&str]) -> bool {
    let mut expected = children
        .iter()
        .flat_map(|child| {
            ["", "Cargo.toml", "src/", "src/**"].map(|file| format!("!{ROOT}/{child}/{file}"))
        })
        .collect::<BTreeSet<_>>();
    expected.insert(format!("!{ROOT}/"));
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    lines.next() == Some("**") && lines.all(known_ignore_context) && exact_lines(text, &expected)
}

fn known_ignore_context(line: &str) -> bool {
    matches!(
        line,
        "**/.env"
            | "**/.env.*"
            | "**/*.pem"
            | "**/*.key"
            | "**/secrets/**"
            | "**/target/**"
            | "**/__pycache__"
            | "**/*.py[cod]"
    ) || line
        .strip_prefix('!')
        .is_some_and(|path| !matches!(path.trim_end_matches('/'), "shared/**" | "**"))
}

fn exact_lines(text: &str, expected: &BTreeSet<String>) -> bool {
    let observed: Vec<_> = foundation_lines(text).collect();
    let expected: BTreeSet<_> = expected.iter().map(String::as_str).collect();
    observed.len() == expected.len() && observed.into_iter().collect::<BTreeSet<_>>() == expected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owners_fixture() -> BTreeMap<String, Owner> {
        FULL_OWNERS
            .iter()
            .copied()
            .chain([APPIUM, GATEWAY])
            .map(|name| {
                let dependencies = expected(name)
                    .iter()
                    .map(|child| format!("{ROOT}/{child}"))
                    .collect();
                (
                    name.into(),
                    Owner {
                        directory: name.into(),
                        dependencies,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn exact_packaged_foundation_can_propose_only_authorized_patterns() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let owners = owners_fixture();
        let proof = VerifiedFoundation::check(&root, &owners).unwrap();
        assert_eq!(
            proof.patterns(&owners[APPIUM]),
            [
                "shared/hand-required/mcp-runtime/**",
                "shared/hand-required/service-discovery/**"
            ]
        );
        assert_eq!(
            proof.patterns(&owners[GATEWAY]),
            ["shared/hand-required/service-discovery/**"]
        );
        assert!(proof.compact_candidate(&owners[APPIUM]).is_none());
        assert!(proof.compact_candidate(&owners[GATEWAY]).is_none());
    }

    #[test]
    fn drift_in_foundation_membership_and_unknown_owners_are_rejected() {
        let mut owners = owners_fixture();
        owners
            .get_mut(GATEWAY)
            .unwrap()
            .dependencies
            .insert(format!("{ROOT}/{CORE}"));
        assert!(check_memberships(&owners).is_err());
        let mut owners = owners_fixture();
        let unknown = "services/example".to_owned();
        owners.insert(
            unknown.clone(),
            Owner {
                directory: unknown,
                dependencies: BTreeSet::from([format!("{ROOT}/{DISCOVERY}")]),
            },
        );
        assert!(check_memberships(&owners).is_err());
    }

    fn beneath_pattern(path: &str, pattern: &str) -> bool {
        pattern
            .strip_suffix("**")
            .is_some_and(|prefix| path.starts_with(prefix))
    }

    #[test]
    fn exact_prefixes_agree_with_closed_compaction_and_exclude_siblings() {
        let owners = owners_fixture();
        let proof = VerifiedFoundation;
        let exact = proof.patterns(&owners[FULL_OWNERS[0]]);
        let compact = proof.compact_candidate(&owners[FULL_OWNERS[0]]).unwrap();
        for child in FULL {
            let path = format!("{ROOT}/{child}/src/nested/lib.rs");
            assert!(exact.iter().any(|pattern| beneath_pattern(&path, pattern)));
            assert!(beneath_pattern(&path, &compact));
        }
        for path in [
            "shared/hand-required-extra/src/lib.rs",
            "shared/telemetry/src/lib.rs",
            "contracts/grafana/src/lib.rs",
        ] {
            assert!(!beneath_pattern(path, &compact));
            assert!(exact.iter().all(|pattern| !beneath_pattern(path, pattern)));
        }
    }

    #[test]
    fn foundation_child_inventory_rejects_unrecognized_directories() {
        let mut children = FULL.iter().map(|child| (*child).to_owned()).collect();
        assert!(approved_children(&children));
        children.insert("unexpected".into());
        assert!(!approved_children(&children));
    }

    #[test]
    fn extra_context_patterns_and_broad_copy_are_rejected() {
        let copy = format!(
            "COPY {ROOT}/{DISCOVERY}/Cargo.toml {ROOT}/{DISCOVERY}/Cargo.toml\nCOPY {ROOT}/{DISCOVERY}/src/ {ROOT}/{DISCOVERY}/src/\n"
        );
        assert!(copy_rules_match(&copy, &[DISCOVERY]));
        assert!(!copy_rules_match(
            &format!("{copy}COPY . /src\n"),
            &[DISCOVERY]
        ));
    }

    #[test]
    fn changed_dockerignore_foundation_context_is_rejected() {
        let ignore = format!(
            "**\n!{ROOT}/\n!{ROOT}/{DISCOVERY}/\n!{ROOT}/{DISCOVERY}/Cargo.toml\n!{ROOT}/{DISCOVERY}/src/\n!{ROOT}/{DISCOVERY}/src/**\n"
        );
        assert!(ignore_rules_match(&ignore, &[DISCOVERY]));
        assert!(!ignore_rules_match(
            &format!("{ignore}!{ROOT}/other/**\n"),
            &[DISCOVERY]
        ));
        assert!(!ignore_rules_match(
            &format!("{ignore}shared/**\n"),
            &[DISCOVERY]
        ));
    }
}
