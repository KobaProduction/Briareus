use super::*;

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
        || hand_contract_allowed(root, owner, dir)
        || (dir == root.join(GRAFANA_CONTRACT)
            && GRAFANA_OWNERS
                .iter()
                .any(|allowed| owner == root.join(allowed)))
}

// A provider may ship a standalone typed contract with the same name as
// its Compose directory. Only that Hand and the Control Panel can import it.
fn hand_contract_allowed(root: &Path, owner: &Path, dir: &Path) -> bool {
    if dir.parent() != Some(&root.join("contracts"))
        || !dir.join("Cargo.toml").is_file()
        || dir == root.join(GRAFANA_CONTRACT)
        || dir == root.join("contracts/skills")
    {
        return false;
    }
    owner == root.join("services/control-panel/api")
        || (owner.starts_with(root.join("services/hands")) && owner.file_name() == dir.file_name())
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

pub(super) fn matches(paths: &Paths, directories: &Paths) -> bool {
    paths.iter().any(|path| {
        directories
            .iter()
            .any(|dir| path.starts_with(&format!("{dir}/")))
    })
}

pub(super) fn ensure_safe_paths(changes: &Changes) -> Result<()> {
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
mod tests {
    use super::*;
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
}
