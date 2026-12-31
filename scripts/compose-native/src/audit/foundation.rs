use super::Owner;
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

pub(super) const ROOT: &str = "shared/hand-required";
const CORE: &str = "hand-core";
const MCP: &str = "mcp-runtime";
const DISCOVERY: &str = "service-discovery";
const FULL: &[&str] = &[CORE, MCP, DISCOVERY];
const APPIUM: &str = "services/hands/appium";
const GATEWAY: &str = "services/gateway";
// Regression baseline only. New Hands are discovered from Compose and checked above and beyond this list.
const FULL_OWNERS: &[&str] = &[
    "services/control-panel/api",
    "services/hands/analysis-g",
    "services/hands/analysis-r",
    "services/hands/ghidra",
    "services/hands/infrastructure/coolify",
    "services/hands/infrastructure/waylane",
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
    match owner {
        APPIUM => &[MCP, DISCOVERY],
        GATEWAY => &[DISCOVERY],
        "services/control-panel/api" => FULL,
        path if path.starts_with("services/hands/") => FULL,
        _ => &[],
    }
}

pub(super) struct VerifiedFoundation;

impl VerifiedFoundation {
    pub(super) fn check(root: &Path, owners: &BTreeMap<String, Owner>) -> Result<Self> {
        check_children(root)?;
        check_memberships(owners)?;
        for name in owners.keys().filter(|name| !expected(name).is_empty()) {
            check_packaging(root, name)
                .with_context(|| format!("Check Hand foundation packaging for {name}"))?;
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
    let docker = read_packaging(&dir.join("Dockerfile"))?;
    let ignore = read_packaging(&dir.join("Dockerfile.dockerignore"))?;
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

fn read_packaging(path: &Path) -> Result<String> {
    ensure!(
        path.symlink_metadata()?.file_type().is_file(),
        "Foundation packaging must be a checked-in regular file"
    );
    Ok(fs::read_to_string(path)?)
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
    if let Some(comment) = line.strip_prefix('#') {
        return !has_docker_parser_override(comment);
    }
    let parts: Vec<_> = line.split_ascii_whitespace().collect();
    if parts.first().is_some_and(|op| ambiguous_context_opcode(op)) {
        return false;
    }
    match parts.as_slice() {
        ["COPY", "--from=build", _, dest] => normal_relative(dest.trim_start_matches('/')),
        ["COPY", sources @ .., dest] => copy_sources(sources, dest),
        _ => context_mounts_are_cache(&parts),
    }
}

fn context_mounts_are_cache(parts: &[&str]) -> bool {
    parts
        .iter()
        .filter(|part| part.to_ascii_lowercase().starts_with("--mount="))
        .all(|part| canonical_cache_mount(part))
}

fn canonical_cache_mount(value: &str) -> bool {
    let parts: Vec<_> = value.split(',').collect();
    let ["--mount=type=cache", id, target, "sharing=locked"] = parts.as_slice() else {
        return false;
    };
    id.strip_prefix("id=")
        .is_some_and(|id| normal_relative(&id.replace("${TARGETARCH}", "arch")))
        && target.strip_prefix("target=/").is_some_and(normal_relative)
}

fn has_docker_parser_override(comment: &str) -> bool {
    comment.split_once('=').is_some_and(|(key, _)| {
        ["escape", "syntax"]
            .iter()
            .any(|option| key.trim().eq_ignore_ascii_case(option))
    })
}

fn ambiguous_context_opcode(op: &str) -> bool {
    op.eq_ignore_ascii_case("ADD")
        || op.eq_ignore_ascii_case("ONBUILD")
        || (op.eq_ignore_ascii_case("COPY") && op != "COPY")
}

fn copy_sources(sources: &[&str], dest: &str) -> bool {
    !sources.is_empty()
        && normal_relative(dest.trim_start_matches('/'))
        && sources.iter().all(|source| known_copy_source(source))
}

fn known_copy_source(source: &str) -> bool {
    let path = source.trim_end_matches('/');
    ["shared/", "contracts/", "services/"]
        .iter()
        .any(|prefix| path.starts_with(prefix))
        && normal_relative(path)
}

fn normal_relative(path: &str) -> bool {
    path.trim_end_matches('/').split('/').all(|segment| {
        !matches!(segment, "" | "." | "..")
            && segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    })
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
    lines.next() == Some("**")
        && lines.all(known_ignore_context)
        && foundation_lines(text).next() == Some("!shared/hand-required/")
        && exact_lines(text, &expected)
}

fn known_ignore_context(line: &str) -> bool {
    super::watch::known_exclusion(line) || line.strip_prefix('!').is_some_and(known_ignore_include)
}

fn known_ignore_include(path: &str) -> bool {
    if let Some(directory) = path.strip_suffix("/*.rs") {
        return directory.starts_with("services/") && normal_relative(directory);
    }
    let directory = path.strip_suffix("/**");
    let plain = directory.unwrap_or(path).trim_end_matches('/');
    let root = plain.split('/').next().unwrap_or_default();
    matches!(root, "shared" | "contracts" | "services")
        && (directory.is_none() || plain != root)
        && normal_relative(plain)
}

fn exact_lines(text: &str, expected: &BTreeSet<String>) -> bool {
    let observed: Vec<_> = foundation_lines(text).collect();
    let expected: BTreeSet<_> = expected.iter().map(String::as_str).collect();
    observed.len() == expected.len() && observed.into_iter().collect::<BTreeSet<_>>() == expected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_owner(name: &str) -> (String, Owner) {
        let dependencies = expected(name)
            .iter()
            .map(|child| format!("{ROOT}/{child}"))
            .collect();
        (
            name.into(),
            Owner {
                directory: name.into(),
                dependencies,
                watch_inputs: None,
            },
        )
    }

    fn owners_fixture() -> BTreeMap<String, Owner> {
        FULL_OWNERS
            .iter()
            .copied()
            .chain([APPIUM, GATEWAY])
            .map(fixture_owner)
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
                watch_inputs: None,
            },
        );
        assert!(check_memberships(&owners).is_err());
    }

    #[test]
    fn new_hand_is_checked_without_registry_edits() {
        let mut owners = owners_fixture();
        let (name, mut owner) = fixture_owner("services/hands/fixture-cloud");
        assert_eq!(cargo_children(&owner).len(), FULL.len());
        owners.insert(name.clone(), fixture_owner(&name).1);
        assert!(check_memberships(&owners).is_ok());
        owner.dependencies.remove(&format!("{ROOT}/{CORE}"));
        owners.insert(name, owner);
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
        assert!(known_copy_context(
            "RUN --mount=type=cache,id=owner,target=/cache,sharing=locked echo fixture"
        ));
        assert!(!copy_rules_match(
            &format!("{copy}COPY . /src\n"),
            &[DISCOVERY]
        ));
    }

    #[test]
    fn lowercase_context_and_noncanonical_copy_are_rejected() {
        for line in [
            "copy . /src",
            "COPY shared/ /src",
            "aDd . /src",
            "onbuild COPY . /src",
            "COPY shared/a/../hand-required/file /src",
            "COPY shared/a \\",
            "# EsCaPe=alt",
            "RUN --mount=target=/src,type=bind echo fixture",
            "RUN --mount=type=cache,from=other,id=cache,target=/work,sharing=locked echo fixture",
        ] {
            assert!(!known_copy_context(line), "{line}");
        }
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

    #[test]
    fn broad_or_noncanonical_context_includes_are_rejected() {
        for rule in [
            "!shared/*",
            "!**/hand-required/",
            "!shared/**",
            "!shared/./hand-required/",
            "!shared/sibling/../hand-required/",
            "!/shared/hand-required/",
        ] {
            assert!(!known_ignore_context(rule), "{rule}");
        }
    }
}
