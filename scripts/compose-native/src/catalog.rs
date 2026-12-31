//! Native service catalog, dependency closure and private Watch Paths export.
//! Reuse the read-only deployment audit's exact Cargo and Compose owner graph.
use crate::{audit, owner_paths, read};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct ServiceOwner {
    pub name: String,
    pub directory: String,
    pub watch_paths: Vec<String>,
    pub dependencies: BTreeSet<String>,
}

pub fn services(root: &Path) -> Result<Vec<ServiceOwner>> {
    let root = root.canonicalize()?;
    let graph = audit::owners(&root)?;
    let mut result = Vec::new();
    let mut names = BTreeSet::new();
    for file in owner_paths(&root.join("services"))? {
        result.push(catalog_owner(&root, &file, &graph, &mut names)?);
    }
    ensure!(!result.is_empty(), "No source service owners found");
    result.sort_by(|a, b| a.directory.cmp(&b.directory));
    Ok(result)
}

fn catalog_owner(
    root: &Path,
    file: &Path,
    graph: &BTreeMap<String, audit::Owner>,
    names: &mut BTreeSet<String>,
) -> Result<ServiceOwner> {
    let path = file.parent().context("Compose owner missing directory")?;
    let directory = owner_directory(root, path)?;
    let model = read(file)?;
    let name = owner_name(&model, path, file)?;
    ensure!(
        names.insert(name.clone()),
        "Duplicate deployment owner {name}"
    );
    let graph_owner = graph
        .get(&directory)
        .with_context(|| format!("Owner absent from native Cargo/Compose graph: {directory}"))?;
    require_native_owner(path, &directory)?;
    Ok(owner_entry(name, directory, graph_owner))
}

fn owner_directory(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)?
        .to_string_lossy()
        .replace('\\', "/"))
}

fn owner_name(model: &Value, path: &Path, file: &Path) -> Result<String> {
    let sources = model["services"]
        .as_object()
        .context("Compose services missing")?;
    ensure!(
        !sources.is_empty(),
        "Empty deployment owner: {}",
        file.display()
    );
    let name = if sources.len() == 1 {
        let key = sources.keys().next().expect("checked non-empty");
        key.strip_suffix("-mcp-hand").unwrap_or(key).to_string()
    } else {
        path.file_name().unwrap().to_string_lossy().into_owned()
    };
    require_owner_name(&name)?;
    Ok(name)
}

fn require_owner_name(name: &str) -> Result<()> {
    ensure!(
        name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
        "Invalid deployment service name {name}"
    );
    Ok(())
}

fn require_native_owner(path: &Path, directory: &str) -> Result<()> {
    ensure!(
        !path.join("pyproject.toml").exists() || path.join("Cargo.toml").exists(),
        "Legacy Python service requires native Rust cutover: {}",
        directory
    );
    Ok(())
}

fn owner_entry(name: String, directory: String, graph_owner: &audit::Owner) -> ServiceOwner {
    ServiceOwner {
        name,
        directory: directory.clone(),
        watch_paths: vec![format!("{directory}/**")],
        dependencies: graph_owner.dependencies.clone(),
    }
}

pub fn check(root: &Path) -> Result<usize> {
    let owners = services(root)?;
    for owner in &owners {
        ensure!(
            owner.dependencies.contains(&owner.directory),
            "Owner missing from its own dependency closure: {}",
            owner.name
        );
        ensure!(
            owner.watch_paths == [format!("{}/**", owner.directory)],
            "Invalid independent Watch Paths for {}",
            owner.name
        );
    }
    println!("Verified Briareus service ownership and directory watches.");
    Ok(owners.len())
}

pub fn handout(owners: &[ServiceOwner]) -> String {
    let mut lines = vec![
        "Briareus V1 — private Coolify setup handout".to_string(),
        "Branch: v1".into(),
        "Only the owner directory is watched; shared updates require explicit consumer deployment."
            .into(),
    ];
    for owner in owners {
        lines.extend([
            String::new(),
            format!("[{}]", owner.name),
            format!("Base Directory: /{}", owner.directory),
            "Compose Location: /docker-compose.coolify.yaml".into(),
            "Watch Paths:".into(),
            owner.watch_paths.join("\n"),
        ]);
    }
    lines.push(String::new());
    lines.join("\n")
}

pub fn export(root: &Path, output: &Path) -> Result<()> {
    let root = root.canonicalize()?;
    let base = root.join(".local");
    fs::create_dir_all(&base)?;
    let base = base.canonicalize()?;
    let target = export_target(&root, output);
    let parent = target.parent().context("Operator handout has no parent")?;
    fs::create_dir_all(parent)?;
    let parent = parent.canonicalize()?;
    let path = approved_export_path(&base, &parent, &target)?;
    ensure!(
        !path.is_symlink(),
        "Operator handout destination cannot be a symbolic link"
    );
    fs::write(&path, handout(&services(&root)?))?;
    println!("Verified Briareus service ownership and directory watches.");
    Ok(())
}

fn export_target(root: &Path, output: &Path) -> PathBuf {
    if output.is_absolute() {
        output.to_path_buf()
    } else {
        root.join(output)
    }
}

fn approved_export_path(base: &Path, parent: &Path, target: &Path) -> Result<PathBuf> {
    ensure!(
        parent.starts_with(base),
        "Operator handout must stay in ignored .local directory"
    );
    Ok(parent.join(
        target
            .file_name()
            .context("Operator handout name missing")?,
    ))
}

pub type ServiceDependencies = (PathBuf, BTreeSet<String>);

pub fn service_dependencies(root: &Path) -> Result<Vec<ServiceDependencies>> {
    services(root)?
        .into_iter()
        .map(|s| Ok((root.join(&s.directory), s.dependencies)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }
    #[test]
    fn actual_services_are_native_and_watches_do_not_include_shared() {
        let owners = services(&root()).unwrap();
        let files = owner_paths(&root().join("services")).unwrap();
        assert_eq!(owners.len(), files.len());
        let names: BTreeSet<_> = owners.iter().map(|o| o.name.as_str()).collect();
        assert!(names.contains("gateway"));
        assert!(names.contains("server"));
        assert!(names.contains("skills-manager"));
        assert!(names.contains("analysis-g"));
        assert!(names.contains("analysis-r"));
        assert!(names.contains("chromium-provider"));
        assert!(names.contains("waylane"));
        assert_eq!(names.len(), owners.len());
        for owner in &owners {
            assert_eq!(owner.watch_paths, vec![format!("{}/**", owner.directory)]);
            assert!(!owner.watch_paths[0].starts_with("shared/"));
            assert!(owner.dependencies.contains(&owner.directory));
        }
    }
    #[test]
    fn cargo_dependencies_are_for_actual_consumers_only() {
        let owners = services(&root()).unwrap();
        let by_name = |name| owners.iter().find(|o| o.name == name).unwrap();
        let git = by_name("gitlab");
        assert!(git.dependencies.contains("shared/git"));
        assert!(git.dependencies.contains("shared/hand-required/hand-core"));
        let github = by_name("github");
        assert!(github.dependencies.contains("shared/git"));
        assert!(!git.dependencies.contains("services/hands/svc/github"));
        let waylane = by_name("waylane");
        assert!(waylane.dependencies.contains("shared/provider-accounts"));
        assert!(!waylane.dependencies.contains("shared/git"));
        let dep = by_name("dependencies");
        assert_eq!(
            dep.dependencies,
            BTreeSet::from(["services/dependencies".to_string()])
        );
    }
    #[test]
    fn private_handout_matches_native_owner_inventory_and_has_no_credentials() {
        let owners = services(&root()).unwrap();
        let text = handout(&owners);
        assert!(text.starts_with("Briareus V1 — private Coolify setup handout\nBranch: v1\n"));
        assert_eq!(
            text.matches("Compose Location: /docker-compose.coolify.yaml")
                .count(),
            owners.len()
        );
        assert_eq!(text.matches("Watch Paths:\n").count(), owners.len());
        assert!(text.contains("[gateway]\nBase Directory: /services/gateway\n"));
        assert!(text.contains("services/gateway/**\n"));
        assert!(!text.contains("PASSWORD=") && !text.contains("TOKEN="));
    }

    struct CatalogFixture(PathBuf);

    impl CatalogFixture {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "briareus-catalog-fixture-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn write(&self, path: &str, contents: &str) -> PathBuf {
            let output = self.0.join(path);
            fs::create_dir_all(output.parent().unwrap()).unwrap();
            fs::write(&output, contents).unwrap();
            output
        }
    }

    impl Drop for CatalogFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn onboarding_an_extra_owner_needs_no_registry_edit() {
        let fixture = CatalogFixture::new();
        let compose = "services: {fixture-cloud-mcp-hand: {}}";
        let count = owner_paths(&root().join("services")).unwrap().len();
        for n in 0..count {
            let path = format!("services/hands/hand-{n}/docker-compose.yaml");
            fixture.write(&path, &format!("services: {{hand-{n}-mcp-hand: {{}}}}"));
        }
        let before = services(&fixture.0).unwrap();
        let new_path = "services/hands/svc/fixture-cloud/docker-compose.yaml";
        fixture.write(new_path, compose);
        let after = services(&fixture.0).unwrap();
        assert_eq!(after.len(), before.len() + 1);
        assert!(after.iter().any(|o| o.name == "fixture-cloud"));
        for old in before {
            let found = after.iter().find(|o| o.name == old.name).unwrap();
            assert_eq!(found.watch_paths, old.watch_paths);
        }
    }

    fn sample_catalog() -> CatalogFixture {
        let fixture = CatalogFixture::new();
        fixture.write(
            "services/z/docker-compose.yaml",
            "services: {beta-mcp-hand: {}}",
        );
        fixture.write(
            "services/a-multi/docker-compose.yaml",
            "services: {one: {}, two: {}}",
        );
        fixture.write("services/.hidden/docker-compose.yaml", "not: [valid");
        fixture.write("services/node_modules/docker-compose.yaml", "not: [valid");
        fixture
    }

    #[test]
    fn fixture_catalog_keeps_names_order_and_ignored_directories() {
        let fixture = sample_catalog();
        let owners = services(&fixture.0).unwrap();
        let entries: Vec<_> = owners
            .iter()
            .map(|owner| (owner.name.as_str(), owner.directory.as_str()))
            .collect();
        assert_eq!(
            entries,
            [("a-multi", "services/a-multi"), ("beta", "services/z")]
        );
        assert_eq!(owners[0].watch_paths, ["services/a-multi/**"]);
        assert_eq!(
            owners[1].dependencies,
            BTreeSet::from(["services/z".to_owned()])
        );
    }

    #[test]
    fn fixture_catalog_keeps_invalid_name_and_duplicate_errors() {
        let fixture = CatalogFixture::new();
        let first = "services/a/docker-compose.yaml";
        fixture.write(first, "services: {Invalid: {}}");
        fixture.write(
            "services/z/docker-compose.yaml",
            "services: {demo-mcp-hand: {}}",
        );
        assert_eq!(
            services(&fixture.0).unwrap_err().to_string(),
            "Invalid deployment service name Invalid"
        );
        fixture.write(first, "services: {demo: {}}");
        assert_eq!(
            services(&fixture.0).unwrap_err().to_string(),
            "Duplicate deployment owner demo"
        );
    }

    const SAMPLE_HANDOUT: &str = concat!(
        "Briareus V1 — private Coolify setup handout\n",
        "Branch: v1\n",
        "Only the owner directory is watched; shared updates require explicit consumer deployment.\n",
        "\n[a-multi]\n",
        "Base Directory: /services/a-multi\n",
        "Compose Location: /docker-compose.coolify.yaml\n",
        "Watch Paths:\nservices/a-multi/**\n",
        "\n[beta]\n",
        "Base Directory: /services/z\n",
        "Compose Location: /docker-compose.coolify.yaml\n",
        "Watch Paths:\nservices/z/**\n",
    );

    #[test]
    fn export_matches_exact_bytes_for_relative_and_absolute_fixture_targets() {
        let fixture = sample_catalog();
        let relative = Path::new(".local/fixture/relative.txt");
        let absolute = fixture.0.join(".local/absolute.txt");
        for path in [relative, absolute.as_path()] {
            export(&fixture.0, path).unwrap();
            assert_eq!(
                fs::read(fixture.0.join(path)).unwrap(),
                SAMPLE_HANDOUT.as_bytes()
            );
        }
    }

    #[test]
    fn export_rejects_sibling_directory_before_reading_owners() {
        let fixture = CatalogFixture::new();
        let path = Path::new(".local-sibling/fixture.txt");
        assert_eq!(
            export(&fixture.0, path).unwrap_err().to_string(),
            "Operator handout must stay in ignored .local directory"
        );
        assert!(!fixture.0.join(path).exists());
    }

    #[cfg(unix)]
    #[test]
    fn export_rejects_fixture_symlink_without_replacing_its_target() {
        let fixture = CatalogFixture::new();
        let original = fixture.write(".local/original.txt", "untouched");
        let link = fixture.0.join(".local/link.txt");
        std::os::unix::fs::symlink(&original, &link).unwrap();
        assert_eq!(
            export(&fixture.0, &link).unwrap_err().to_string(),
            "Operator handout destination cannot be a symbolic link"
        );
        assert_eq!(fs::read_to_string(original).unwrap(), "untouched");
    }
}
