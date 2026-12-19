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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Flat,
    Grouped,
}

impl Layout {
    fn detect(root: &Path) -> Result<Self> {
        if path_present(&root.join(ROOT))? {
            check_children(root)?;
            reject_flat_members(root)?;
            return Ok(Self::Grouped);
        }
        check_flat_members(root)?;
        Ok(Self::Flat)
    }

    fn parent(self) -> &'static str {
        match self {
            Self::Flat => "shared",
            Self::Grouped => ROOT,
        }
    }

    fn mentions(self, text: &str) -> bool {
        text.contains(ROOT)
            || (self == Self::Flat
                && FULL
                    .iter()
                    .any(|child| text.contains(&format!("shared/{child}/"))))
    }
}

fn path_present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn reject_flat_members(root: &Path) -> Result<()> {
    for child in FULL {
        ensure!(
            !path_present(&root.join("shared").join(child))?,
            "Mixed Hand foundation layouts"
        );
    }
    Ok(())
}

fn check_flat_members(root: &Path) -> Result<()> {
    for child in FULL {
        ensure!(
            root.join("shared")
                .join(child)
                .symlink_metadata()?
                .file_type()
                .is_dir(),
            "Flat Hand foundation member is not a directory"
        );
    }
    Ok(())
}

pub(super) struct VerifiedFoundation {
    layout: Layout,
}

impl VerifiedFoundation {
    pub(super) fn check(root: &Path, owners: &BTreeMap<String, Owner>) -> Result<Self> {
        let layout = Layout::detect(root)?;
        check_memberships(owners, layout)?;
        check_git_build_inputs(root, layout)?;
        for name in FULL_OWNERS.iter().copied().chain([APPIUM, GATEWAY]) {
            check_packaging(root, name, layout)
                .with_context(|| format!("Check Hand foundation packaging for {name}"))?;
        }
        Ok(Self { layout })
    }

    #[cfg(test)]
    pub(super) fn patterns(&self, owner: &Owner) -> Vec<String> {
        expected(&owner.directory)
            .iter()
            .map(|name| format!("{}/{name}/**", self.layout.parent()))
            .collect()
    }

    pub(super) fn compact_candidate(&self, owner: &Owner) -> Option<String> {
        (self.layout == Layout::Grouped && expected(&owner.directory) == FULL)
            .then(|| format!("{ROOT}/**"))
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

fn cargo_children(owner: &Owner, layout: Layout) -> BTreeSet<&str> {
    owner
        .dependencies
        .iter()
        .filter_map(|path| path.strip_prefix(layout.parent()))
        .filter_map(|path| {
            if path.is_empty() {
                Some(path)
            } else {
                path.strip_prefix('/')
            }
        })
        .filter(|child| layout == Layout::Grouped || FULL.contains(child))
        .collect()
}

fn check_memberships(owners: &BTreeMap<String, Owner>, layout: Layout) -> Result<()> {
    for name in FULL_OWNERS.iter().copied().chain([APPIUM, GATEWAY]) {
        ensure!(
            owners.contains_key(name),
            "Foundation deployment owner missing"
        );
    }
    for (name, owner) in owners {
        let expected = expected(name).iter().copied().collect();
        ensure!(
            name == &owner.directory && cargo_children(owner, layout) == expected,
            "Foundation Cargo membership changed"
        );
    }
    Ok(())
}

fn check_packaging(root: &Path, owner: &str, layout: Layout) -> Result<()> {
    let dir = root.join(owner);
    let docker = read_packaging(&dir.join("Dockerfile"))?;
    let ignore = read_packaging(&dir.join("Dockerfile.dockerignore"))?;
    ensure!(
        copy_rules_match(&docker, expected(owner), layout),
        "Foundation Docker membership changed"
    );
    ensure!(
        ignore_rules_match(&ignore, expected(owner), layout),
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

fn check_git_build_inputs(root: &Path, layout: Layout) -> Result<()> {
    let source = read_packaging(&root.join("shared/git/owner_build.rs"))?;
    ensure!(
        git_build_inputs_match(&source, layout),
        "GitHub/GitLab build source list does not match the Hand foundation layout"
    );
    Ok(())
}

fn git_build_inputs_match(source: &str, layout: Layout) -> bool {
    let Some((_, rest)) = source.split_once("const SHARED_INPUTS: &[&str] = &[") else {
        return false;
    };
    let Some((body, _)) = rest.split_once("];") else {
        return false;
    };
    let observed: Vec<_> = body.lines().filter_map(git_foundation_name).collect();
    let mut expected = Vec::new();
    for child in FULL {
        for leaf in ["src", "Cargo.toml"] {
            let path = format!("{}/{child}/{leaf}", layout.parent());
            expected.push(path.strip_prefix("shared/").unwrap().to_string());
        }
    }
    observed == expected
}

fn git_foundation_name(line: &str) -> Option<&str> {
    let path = line.trim().strip_prefix('"')?.strip_suffix("\",")?;
    path.split('/')
        .any(|part| FULL.contains(&part) || part == "hand-required")
        .then_some(path)
}

fn foundation_lines(text: &str, layout: Layout) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .filter(move |line| !line.starts_with('#') && layout.mentions(line))
}

fn copy_rules_match(text: &str, children: &[&str], layout: Layout) -> bool {
    let expected = children
        .iter()
        .flat_map(|child| {
            ["Cargo.toml", "src/"].map(|file| {
                let path = format!("{}/{child}/{file}", layout.parent());
                format!("COPY {path} {path}")
            })
        })
        .collect::<BTreeSet<_>>();
    text.lines().all(known_copy_context) && exact_lines(text, &expected, layout)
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
    id.strip_prefix("id=").is_some_and(normal_relative)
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

fn expected_ignore_rules(children: &[&str], layout: Layout) -> BTreeSet<String> {
    let mut expected = children
        .iter()
        .flat_map(|child| {
            ["", "Cargo.toml", "src/", "src/**"]
                .map(|file| format!("!{}/{child}/{file}", layout.parent()))
        })
        .collect::<BTreeSet<_>>();
    if layout == Layout::Grouped {
        expected.insert(format!("!{ROOT}/"));
    }
    expected
}

fn ignore_rules_match(text: &str, children: &[&str], layout: Layout) -> bool {
    let expected = expected_ignore_rules(children, layout);
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    lines.next() == Some("**")
        && lines.all(known_ignore_context)
        && (layout == Layout::Flat
            || foundation_lines(text, layout).next() == Some("!shared/hand-required/"))
        && exact_lines(text, &expected, layout)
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
    ) || line.strip_prefix('!').is_some_and(known_ignore_include)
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

fn exact_lines(text: &str, expected: &BTreeSet<String>, layout: Layout) -> bool {
    let observed: Vec<_> = foundation_lines(text, layout).collect();
    let expected: BTreeSet<_> = expected.iter().map(String::as_str).collect();
    observed.len() == expected.len() && observed.into_iter().collect::<BTreeSet<_>>() == expected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owners_fixture(layout: Layout) -> BTreeMap<String, Owner> {
        FULL_OWNERS
            .iter()
            .copied()
            .chain([APPIUM, GATEWAY])
            .map(|name| (name.into(), fixture_owner(name, layout)))
            .collect()
    }

    fn fixture_owner(name: &str, layout: Layout) -> Owner {
        let dependencies = expected(name)
            .iter()
            .map(|child| format!("{}/{child}", layout.parent()))
            .collect();
        Owner {
            watch_inputs: None,
            directory: name.into(),
            dependencies,
        }
    }

    #[test]
    fn exact_packaged_foundation_can_propose_only_authorized_patterns() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let layout = Layout::detect(&root).unwrap();
        let owners = owners_fixture(layout);
        let proof = VerifiedFoundation::check(&root, &owners).unwrap();
        assert_eq!(
            proof.patterns(&owners[APPIUM]),
            [
                format!("{}/{MCP}/**", layout.parent()),
                format!("{}/{DISCOVERY}/**", layout.parent())
            ]
        );
        assert_eq!(
            proof.patterns(&owners[GATEWAY]),
            [format!("{}/{DISCOVERY}/**", layout.parent())]
        );
        assert!(proof.compact_candidate(&owners[APPIUM]).is_none());
        assert!(proof.compact_candidate(&owners[GATEWAY]).is_none());
    }

    #[test]
    fn drift_in_foundation_membership_and_unknown_owners_are_rejected() {
        let mut owners = owners_fixture(Layout::Grouped);
        owners
            .get_mut(GATEWAY)
            .unwrap()
            .dependencies
            .insert(format!("{ROOT}/{CORE}"));
        assert!(check_memberships(&owners, Layout::Grouped).is_err());
        let mut owners = owners_fixture(Layout::Grouped);
        let unknown = "services/example".to_owned();
        owners.insert(
            unknown.clone(),
            Owner {
                watch_inputs: None,
                directory: unknown,
                dependencies: BTreeSet::from([format!("{ROOT}/{DISCOVERY}")]),
            },
        );
        assert!(check_memberships(&owners, Layout::Grouped).is_err());
    }

    fn beneath_pattern(path: &str, pattern: &str) -> bool {
        pattern
            .strip_suffix("**")
            .is_some_and(|prefix| path.starts_with(prefix))
    }

    #[test]
    fn exact_prefixes_agree_with_closed_compaction_and_exclude_siblings() {
        let owners = owners_fixture(Layout::Grouped);
        let proof = VerifiedFoundation {
            layout: Layout::Grouped,
        };
        let exact = proof.patterns(&owners[FULL_OWNERS[0]]);
        let compact = proof.compact_candidate(&owners[FULL_OWNERS[0]]).unwrap();
        for child in FULL {
            let path = format!("{ROOT}/{child}/src/nested/lib.rs");
            assert!(exact.iter().any(|pattern| beneath_pattern(&path, pattern)));
            assert!(beneath_pattern(&path, &compact));
        }
        assert_siblings_excluded(&exact, &compact);
    }

    fn assert_siblings_excluded(exact: &[String], compact: &str) {
        for path in [
            "shared/hand-required-extra/src/lib.rs",
            "shared/telemetry/src/lib.rs",
            "contracts/grafana/src/lib.rs",
        ] {
            assert!(!beneath_pattern(path, compact));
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
        assert!(copy_rules_match(&copy, &[DISCOVERY], Layout::Grouped));
        assert!(known_copy_context(
            "RUN --mount=type=cache,id=owner,target=/cache,sharing=locked echo fixture"
        ));
        assert!(!copy_rules_match(
            &format!("{copy}COPY . /src\n"),
            &[DISCOVERY],
            Layout::Grouped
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
        assert!(ignore_rules_match(&ignore, &[DISCOVERY], Layout::Grouped));
        assert!(!ignore_rules_match(
            &format!("{ignore}!{ROOT}/other/**\n"),
            &[DISCOVERY],
            Layout::Grouped
        ));
        assert!(!ignore_rules_match(
            &format!("{ignore}shared/**\n"),
            &[DISCOVERY],
            Layout::Grouped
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

    #[test]
    fn git_build_inputs_forbid_stale_aliases_during_relocation() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let layout = Layout::detect(&root).unwrap();
        let body = read_packaging(&root.join("shared/git/owner_build.rs")).unwrap();
        assert!(git_build_inputs_match(&body, layout));
        let opposite = if layout == Layout::Grouped {
            Layout::Flat
        } else {
            Layout::Grouped
        };
        assert!(!git_build_inputs_match(&body, opposite));
        let alias = "    \"./hand-core/src\",\n];";
        assert!(!git_build_inputs_match(
            &body.replacen("];", alias, 1),
            layout
        ));
    }
}
