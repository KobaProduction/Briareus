//! Reproducible, source-owned V1 project Skill marketplace.
//! The four declarative templates are immutable build inputs; all references
//! and checksums are generated from the current source checkout.
use anyhow::{Context, Result, bail, ensure};
use briareus_compose::owner_paths;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
};

const PACKAGE: &str = "plugins/briareus-v1";
const SKILL: &str = "plugins/briareus-v1/skills/briareus-v1";
const MANIFEST: &str = ".agents/plugins/marketplace.json";
const LOGO: &str = "assets/brand/base/briareus.svg";
const DEPRECATED: &[&str] = &[
    "briareus-server-workflows",
    "briareus-github-workflows",
    "briareus-gitlab-workflows",
    "briareus-coolify-workflows",
];

fn collect_docs(root: &Path, dir: &Path, paths: &mut BTreeSet<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("Read {}", dir.display()))? {
        collect_doc(root, entry?, paths)?;
    }
    Ok(())
}

fn collect_doc(root: &Path, entry: fs::DirEntry, paths: &mut BTreeSet<PathBuf>) -> Result<()> {
    let path = entry.path();
    let kind = entry.file_type()?;
    ensure!(
        !kind.is_symlink(),
        "Symlink in Briareus documentation: {}",
        path.display()
    );
    let rel = path.strip_prefix(root)?;
    if rel.starts_with("docs/history") || rel.starts_with("docs/refactoring") {
        return Ok(());
    }
    if kind.is_dir() {
        collect_docs(root, &path, paths)?;
    } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "md") {
        paths.insert(path);
    }
    Ok(())
}

fn source_files(root: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut paths = BTreeSet::from([root.join("AGENTS.md"), root.join("README.md")]);
    collect_docs(root, &root.join("docs"), &mut paths)?;
    for owner in owner_paths(&root.join("services"))? {
        paths.insert(
            owner
                .parent()
                .context("Compose owner has no parent")?
                .join("README.md"),
        );
    }
    paths.iter().map(|path| read_source(root, path)).collect()
}

fn read_source(root: &Path, path: &Path) -> Result<(String, Vec<u8>)> {
    let rel = path.strip_prefix(root)?;
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("Missing Briareus source {}", rel.display()))?;
    ensure!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "Missing or unsafe Briareus source: {}",
        rel.display()
    );
    ensure!(
        metadata.len() <= 256 * 1024,
        "Oversized Briareus reference: {}",
        rel.display()
    );
    let bytes = fs::read(path)?;
    std::str::from_utf8(&bytes).with_context(|| format!("Invalid UTF-8: {}", rel.display()))?;
    Ok((rel.to_string_lossy().replace('\\', "/"), bytes))
}

fn link_target(path: &str, raw: &str, bundled: &BTreeSet<String>) -> Result<String> {
    if external_reference(raw) {
        return Ok(raw.to_owned());
    }
    let (target, fragment) = raw.split_once('#').unwrap_or((raw, ""));
    if target.is_empty() {
        return Ok(raw.to_owned());
    }
    let target = crate::native_validation::decode_percent(target);
    let joined = Path::new(path)
        .parent()
        .unwrap_or(Path::new(""))
        .join(target);
    let resolved = resolve_reference(&joined)?;
    if bundled.contains(&resolved) || bundled.contains(&format!("{resolved}/README.md")) {
        return Ok(raw.to_owned());
    }
    Ok(remote_reference(&resolved, raw, fragment))
}

fn external_reference(raw: &str) -> bool {
    ["http:", "https:", "#", "mailto:", "data:", "/"]
        .iter()
        .any(|prefix| raw.starts_with(prefix))
}

fn remote_reference(resolved: &str, raw: &str, fragment: &str) -> String {
    let mut result = format!("https://github.com/KobaProduction/Briareus/blob/v1/{resolved}");
    if raw.contains('#') {
        result.push('#');
        result.push_str(fragment);
    }
    result
}

fn resolve_reference(path: &Path) -> Result<String> {
    let mut segments: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(s) => segments.push(s.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir if !segments.is_empty() => {
                segments.pop();
            }
            _ => bail!("Reference link escaped source root"),
        }
    }
    let resolved = segments.join("/");
    ensure!(!resolved.is_empty(), "Invalid empty Briareus reference");
    Ok(resolved)
}

fn reference_span(content: &str, open: usize) -> Option<(usize, usize)> {
    let prefix = &content[..open];
    let bracket = prefix.rfind('[')?;
    if bracket + 1 == open || prefix[bracket + 1..].contains(']') {
        return None;
    }
    let start = open + 2;
    let end = start + content[start..].find(')')?;
    (!content[start..end].chars().any(char::is_whitespace)).then_some((start, end))
}

fn package_reference(path: &str, data: &[u8], bundled: &BTreeSet<String>) -> Result<Vec<u8>> {
    if !path.ends_with(".md") {
        return Ok(data.to_vec());
    }
    let mut content = std::str::from_utf8(data)?.to_owned();
    let replacements = reference_replacements(path, &content, bundled)?;
    // Backward replacement retains the original byte offsets and nesting.
    for (start, end, new) in replacements.into_iter().rev() {
        content.replace_range(start..end, &new);
    }
    Ok(content.into_bytes())
}

fn reference_replacements(
    path: &str,
    content: &str,
    bundled: &BTreeSet<String>,
) -> Result<Vec<(usize, usize, String)>> {
    let mut replacements = Vec::new();
    for (open, _) in content.match_indices("](") {
        let Some((start, end)) = reference_span(content, open) else {
            continue;
        };
        let raw = &content[start..end];
        let rewritten = link_target(path, raw, bundled)?;
        if rewritten != raw {
            replacements.push((start, end, rewritten));
        }
    }
    Ok(replacements)
}

fn hashes(out: &mut String, data: &BTreeMap<String, Vec<u8>>) {
    // Match pathlib.Path component ordering: a directory's children sort
    // ahead of a similarly prefixed sibling Markdown filename.
    let mut ordered: Vec<_> = data.iter().collect();
    ordered
        .sort_by(|(left, _), (right, _)| Path::new(left.as_str()).cmp(Path::new(right.as_str())));
    for (index, (path, body)) in ordered.iter().enumerate() {
        let hash = format!("{:x}", Sha256::digest(body));
        out.push_str(&format!(
            "    {}: \"{hash}\"{}\n",
            serde_json::to_string(path).expect("source paths are UTF-8"),
            if index + 1 == ordered.len() { "" } else { "," }
        ));
    }
}

fn source_manifest(
    original: &BTreeMap<String, Vec<u8>>,
    packaged: &BTreeMap<String, Vec<u8>>,
) -> Vec<u8> {
    let mut out = String::from(
        "{\n  \"repository\": \"KobaProduction/Briareus\",\n  \"branch\": \"v1\",\n  \"files\": {\n",
    );
    hashes(&mut out, packaged);
    out.push_str("  },\n  \"original_files\": {\n");
    hashes(&mut out, original);
    out.push_str("  }\n}\n");
    out.into_bytes()
}

fn approved_logo(root: &Path) -> Result<Vec<u8>> {
    let logo = root.join(LOGO);
    let meta = fs::symlink_metadata(&logo).context("Approved Briareus logo is missing")?;
    ensure!(
        meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= 5 * 1024 * 1024,
        "Missing or invalid approved Briareus brand logo"
    );
    Ok(fs::read(logo)?)
}

const PLUGIN_TEMPLATES: [(&str, &[u8]); 3] = [
    ("plugin.json", include_bytes!("../templates/plugin.json")),
    (
        ".codex-plugin/plugin.json",
        include_bytes!("../templates/codex-plugin.json"),
    ),
    (
        "skills/briareus-v1/SKILL.md",
        include_bytes!("../templates/SKILL.md"),
    ),
];

fn plugin_templates(logo: Vec<u8>) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::from([
        (
            PathBuf::from(MANIFEST),
            include_bytes!("../templates/marketplace.json").to_vec(),
        ),
        (PathBuf::from(PACKAGE).join("assets/briareus.svg"), logo),
    ]);
    files.extend(
        PLUGIN_TEMPLATES
            .into_iter()
            .map(|(path, bytes)| (PathBuf::from(PACKAGE).join(path), bytes.to_vec())),
    );
    files
}

pub fn generated_files(root: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>> {
    let original = source_files(root)?;
    let bundled: BTreeSet<String> = original.keys().cloned().collect();
    let mut packaged = BTreeMap::new();
    for (name, data) in &original {
        packaged.insert(name.clone(), package_reference(name, data, &bundled)?);
    }
    let mut files = plugin_templates(approved_logo(root)?);
    files.insert(
        PathBuf::from(format!("{SKILL}/SOURCE.json")),
        source_manifest(&original, &packaged),
    );
    let references = PathBuf::from(SKILL).join("references");
    files.extend(
        packaged
            .into_iter()
            .map(|(name, data)| (references.join(name), data)),
    );
    Ok(files)
}

fn scan_managed(root: &Path, dir: &Path, out: &mut BTreeSet<PathBuf>) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    ensure!(
        !fs::symlink_metadata(dir)?.file_type().is_symlink(),
        "Symlink in managed plugin"
    );
    for entry in fs::read_dir(dir)? {
        collect_managed(root, entry?, out)?;
    }
    Ok(())
}

fn collect_managed(root: &Path, entry: fs::DirEntry, out: &mut BTreeSet<PathBuf>) -> Result<()> {
    let path = entry.path();
    let kind = entry.file_type()?;
    ensure!(
        !kind.is_symlink(),
        "Symlink in managed plugin: {}",
        path.display()
    );
    if kind.is_dir() {
        scan_managed(root, &path, out)?;
    } else if kind.is_file() {
        out.insert(path.strip_prefix(root)?.to_path_buf());
    }
    Ok(())
}

fn managed_files(root: &Path) -> Result<BTreeSet<PathBuf>> {
    let mut files = BTreeSet::new();
    for name in DEPRECATED
        .iter()
        .copied()
        .chain(std::iter::once("briareus-v1"))
    {
        scan_managed(root, &root.join("plugins").join(name), &mut files)?;
    }
    if root.join(MANIFEST).is_file() {
        files.insert(PathBuf::from(MANIFEST));
    }
    Ok(files)
}

fn protected_output(root: &Path, path: &Path) -> Result<PathBuf> {
    let mut target = root.to_path_buf();
    for component in path.components() {
        let Component::Normal(segment) = component else {
            bail!("Invalid managed Marketplace destination")
        };
        target.push(segment);
        if let Ok(meta) = fs::symlink_metadata(&target) {
            ensure!(
                !meta.file_type().is_symlink(),
                "Symlink in managed plugin: {}",
                target.display()
            );
        }
    }
    Ok(target)
}

fn delete_empty_dirs(path: &Path) -> Result<()> {
    if !path.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            delete_empty_dirs(&entry.path())?;
        }
    }
    fs::remove_dir(path)?;
    Ok(())
}

fn apply_expected(
    root: &Path,
    expected: &BTreeMap<PathBuf, Vec<u8>>,
    check: bool,
) -> Result<(usize, usize)> {
    let current = managed_files(root)?;
    let changed: Vec<&Path> = expected
        .iter()
        .filter_map(|(path, data)| {
            (fs::read(root.join(path)).ok().as_deref() != Some(data.as_slice()))
                .then_some(path.as_path())
        })
        .collect();
    let stale: Vec<PathBuf> = current
        .into_iter()
        .filter(|path| !expected.contains_key(path))
        .collect();
    if check {
        check_drift(&changed, &stale)?;
    } else {
        write_expected(root, expected, &changed, &stale)?;
    }
    Ok((changed.len(), stale.len()))
}

fn check_drift(changed: &[&Path], stale: &[PathBuf]) -> Result<()> {
    if let Some(first) = changed
        .first()
        .copied()
        .or_else(|| stale.first().map(PathBuf::as_path))
    {
        bail!(
            "Marketplace drift: {} changed, {} stale; first mismatch: {}",
            changed.len(),
            stale.len(),
            first.display()
        );
    }
    Ok(())
}

fn write_expected(
    root: &Path,
    expected: &BTreeMap<PathBuf, Vec<u8>>,
    changed: &[&Path],
    stale: &[PathBuf],
) -> Result<()> {
    for path in stale {
        fs::remove_file(protected_output(root, path)?)?;
    }
    for name in DEPRECATED {
        delete_empty_dirs(&root.join("plugins").join(name))?;
    }
    for path in changed {
        let dst = protected_output(root, path)?;
        fs::create_dir_all(dst.parent().context("Managed output has no parent")?)?;
        fs::write(dst, &expected[*path])?;
    }
    Ok(())
}

pub fn update(root: &Path, check: bool) -> Result<(usize, usize)> {
    let result = apply_expected(root, &generated_files(root)?, check)?;
    println!(
        "{}",
        serde_json::json!({
            "plugins": 1, "skills": 1,
            "changed": result.0, "stale": result.1, "check": check,
        })
    );
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn repository_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf()
    }

    #[test]
    fn exact_existing_source_templates_and_reference_hashes() {
        let root = repository_root();
        let outputs = generated_files(&root).unwrap();
        assert_eq!(
            outputs[&PathBuf::from(MANIFEST)],
            fs::read(root.join(MANIFEST)).unwrap()
        );
        assert_eq!(
            outputs[&PathBuf::from(format!("{PACKAGE}/plugin.json"))],
            fs::read(root.join(format!("{PACKAGE}/plugin.json"))).unwrap()
        );
        assert_source_manifest(&outputs, &root);
        assert_eq!(
            outputs[&PathBuf::from(format!("{SKILL}/SKILL.md"))],
            fs::read(root.join(format!("{SKILL}/SKILL.md"))).unwrap()
        );
    }

    fn assert_source_manifest(outputs: &BTreeMap<PathBuf, Vec<u8>>, root: &Path) {
        let source = generated_json(outputs, &format!("{SKILL}/SOURCE.json"));
        assert_eq!(source["repository"], "KobaProduction/Briareus");
        assert_eq!(
            source["original_files"]["AGENTS.md"],
            format!(
                "{:x}",
                Sha256::digest(fs::read(root.join("AGENTS.md")).unwrap())
            )
        );
    }

    fn generated_json(files: &BTreeMap<PathBuf, Vec<u8>>, path: &str) -> serde_json::Value {
        serde_json::from_slice(&files[Path::new(path)]).unwrap()
    }

    #[test]
    fn percent_links_normalize_and_reject_escape() {
        let bundled = BTreeSet::from(["docs/README.md".to_string()]);
        assert_eq!(
            link_target("docs/core/index.md", "../README.md", &bundled).unwrap(),
            "../README.md"
        );
        assert_eq!(
            link_target(
                "docs/core/index.md",
                "../missing%20file.md#section",
                &bundled
            )
            .unwrap(),
            "https://github.com/KobaProduction/Briareus/blob/v1/docs/missing file.md#section"
        );
        assert!(link_target("docs/core/index.md", "../../../secrets", &bundled).is_err());
    }

    #[test]
    fn managed_generator_detects_drift_and_removes_only_owned_stale_files() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("plugins/briareus-v1")).unwrap();
        let generated = BTreeMap::from([(
            PathBuf::from("plugins/briareus-v1/plugin.json"),
            b"{}".to_vec(),
        )]);
        assert_eq!(apply_expected(root, &generated, false).unwrap(), (1, 0));
        assert_eq!(apply_expected(root, &generated, true).unwrap(), (0, 0));
        assert_detects_drift(root, &generated);
        fs::write(root.join("plugins/briareus-v1/stale"), b"stale").unwrap();
        assert_eq!(apply_expected(root, &generated, false).unwrap(), (1, 1));
        assert!(!root.join("plugins/briareus-v1/stale").exists());
    }
    fn assert_detects_drift(root: &Path, generated: &BTreeMap<PathBuf, Vec<u8>>) {
        fs::write(root.join("plugins/briareus-v1/plugin.json"), b"corrupt").unwrap();
        assert!(
            apply_expected(root, generated, true)
                .unwrap_err()
                .to_string()
                .contains("Marketplace drift")
        );
    }

    #[test]
    fn one_project_plugin_and_approved_logo_are_packaged_exactly() {
        let root = repository_root();
        let files = generated_files(&root).unwrap();
        assert_plugin_manifests(&files);
        assert_plugin_logo(&root, &files);
        assert_plugin_skill(&root, &files);
    }

    fn assert_plugin_manifests(files: &BTreeMap<PathBuf, Vec<u8>>) {
        let plugin = generated_json(files, &format!("{PACKAGE}/plugin.json"));
        let market = generated_json(files, MANIFEST);
        let codex = generated_json(files, &format!("{PACKAGE}/.codex-plugin/plugin.json"));
        assert_eq!(market["plugins"].as_array().unwrap().len(), 1);
        assert_eq!(market["plugins"][0]["name"], "briareus-v1");
        assert_eq!(plugin["name"], "briareus-v1");
        assert_eq!(plugin["skills"], "./skills/");
        assert_eq!(codex["skills"], "./skills/");
        assert_eq!(
            plugin["extensions"]["com.openai"]["interface"]["logo"],
            "./assets/briareus.svg"
        );
        assert_eq!(codex["interface"]["composerIcon"], "./assets/briareus.svg");
    }

    fn assert_plugin_logo(root: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) {
        assert_eq!(
            files[&PathBuf::from(format!("{PACKAGE}/assets/briareus.svg"))],
            fs::read(root.join(LOGO)).unwrap()
        );
        let logo = fs::read_to_string(root.join(LOGO)).unwrap();
        assert!(logo.contains("1024") && logo.contains("viewBox"));
        assert!(fs::metadata(root.join(LOGO)).unwrap().len() < 5 * 1024 * 1024);
        for name in DEPRECATED {
            assert!(!root.join("plugins").join(name).exists());
        }
    }

    fn assert_plugin_skill(root: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) {
        let skill = &files[&PathBuf::from(format!("{SKILL}/SKILL.md"))];
        let skill = std::str::from_utf8(skill).unwrap();
        assert!(skill.len() < 5000 && skill.contains("name: briareus-v1"));
        assert!(skill.contains("any Briareus V1 MCP connection"));
        assert!(skill.contains("Do not require a checkout"));
        assert!(skill.contains("read_project_workflow"));
        assert!(
            !root
                .join("plugins/briareus-v1/skills/ai-agent-git-workflow")
                .exists()
        );
    }

    #[test]
    fn all_owner_sources_and_unchanged_files_match_sha256_provenance() {
        let root = repository_root();
        let files = generated_files(&root).unwrap();
        let source: serde_json::Value =
            serde_json::from_slice(&files[&PathBuf::from(format!("{SKILL}/SOURCE.json"))]).unwrap();
        let original = source["original_files"].as_object().unwrap();
        let packaged = source["files"].as_object().unwrap();
        assert_provenance_sources(&root, original);
        assert_provenance_packaged(&files, packaged);
    }

    fn assert_provenance_sources(
        root: &Path,
        original: &serde_json::Map<String, serde_json::Value>,
    ) {
        for path in owner_paths(&root.join("services")).unwrap() {
            let readme = path.parent().unwrap().join("README.md");
            let path = readme
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            assert!(original.contains_key(&path), "missing owner {path}");
        }
        assert_source_checksums(root, original);
    }

    fn assert_source_checksums(root: &Path, original: &serde_json::Map<String, serde_json::Value>) {
        for (path, hash) in original {
            assert_eq!(
                hash.as_str().unwrap(),
                format!("{:x}", Sha256::digest(fs::read(root.join(path)).unwrap())),
                "source mismatch {path}"
            );
        }
    }

    fn assert_provenance_packaged(
        files: &BTreeMap<PathBuf, Vec<u8>>,
        packaged: &serde_json::Map<String, serde_json::Value>,
    ) {
        for (path, hash) in packaged {
            let generated = files
                .get(&PathBuf::from(SKILL).join("references").join(path))
                .unwrap();
            assert_eq!(
                hash.as_str().unwrap(),
                format!("{:x}", Sha256::digest(generated)),
                "packaged reference mismatch {path}"
            );
        }
    }

    #[test]
    fn operational_guides_and_troubleshooting_remain_independent() {
        let root = repository_root();
        let files = generated_files(&root).unwrap();
        let skill =
            std::str::from_utf8(&files[&PathBuf::from(format!("{SKILL}/SKILL.md"))]).unwrap();
        assert_skill_references(skill);
        assert_troubleshooting_refs(&root, &files);
        assert_analyzer_docs(&root);
        assert!(!skill.contains("skills/terminal-operations.md"));
        assert!(
            !root
                .join("plugins/briareus-v1/skills/briareus-v1/references/skills")
                .exists()
        );
    }

    fn assert_skill_references(skill: &str) {
        for suffix in [
            "docs/hands/server.md",
            "docs/hands/source-control.md",
            "docs/hands/analysis.md",
            "docs/hands/analysis/analyzer-r.md",
            "docs/hands/analysis/analyzer-g.md",
            "docs/hands/analysis/analyzer-g-scripting.md",
            "docs/hands/troubleshooting/README.md",
        ] {
            assert!(
                skill.contains(&format!("references/{suffix}")),
                "missing {suffix}"
            );
        }
    }

    fn assert_troubleshooting_refs(root: &Path, files: &BTreeMap<PathBuf, Vec<u8>>) {
        for name in [
            "README.md",
            "server.md",
            "source-control.md",
            "authentication.md",
            "runtime.md",
            "coolify.md",
        ] {
            let path = format!("docs/hands/troubleshooting/{name}");
            let original = fs::read(root.join(&path)).unwrap();
            assert_eq!(
                files[&PathBuf::from(SKILL).join("references").join(&path)],
                original,
                "{path}"
            );
            assert!(original.len() < 5000);
        }
    }

    fn assert_analyzer_docs(root: &Path) {
        let g = fs::read_to_string(root.join("docs/hands/analysis/analyzer-g.md")).unwrap();
        assert!(g.contains("get_high_level_behavior_view") && g.contains("list_actions"));
        let r = fs::read_to_string(root.join("docs/hands/analysis/analyzer-r.md")).unwrap();
        assert!(r.contains("open_file") && r.contains("-32611"));
        let s =
            fs::read_to_string(root.join("docs/hands/analysis/analyzer-g-scripting.md")).unwrap();
        assert!(s.contains("job_id") && s.contains("Do **not** invent"));
    }

    #[test]
    fn publisher_and_provider_images_remain_independent_of_universal_workflow() {
        let root = repository_root();
        assert_provider_images_independent(&root);
        assert_publish_workflow_independent(&root);
    }

    fn assert_provider_images_independent(root: &Path) {
        for path in [
            "services/hands/svc/github/Dockerfile",
            "services/hands/svc/gitlab/Dockerfile",
            "services/hands/infrastructure/coolify/Dockerfile",
        ] {
            let source = fs::read_to_string(root.join(path)).unwrap();
            assert!(!source.contains("ai-agent-workflow"), "{path}");
            assert!(!source.contains("BRIAREUS_REQUIRE_SYNCED_SKILLS"), "{path}");
            assert!(!source.contains("workflow_sync"), "{path}");
        }
    }

    fn assert_publish_workflow_independent(root: &Path) {
        let workflow =
            fs::read_to_string(root.join(".github/workflows/publish-plugin-marketplace.yml"))
                .unwrap();
        assert!(workflow.contains("branches: [v1]"));
        assert!(workflow.contains("workflow_dispatch:"));
        let push = workflow.find("git push origin HEAD:v1").unwrap();
        let output = workflow
            .find(r#"echo "sha=$(git rev-parse HEAD)" >> "$GITHUB_OUTPUT""#)
            .unwrap();
        assert!(workflow.find("if git diff --cached --quiet").unwrap() < push && push < output);
        assert!(workflow.contains("published_sha: ${{ steps.publish_snapshot.outputs.sha }}"));
        assert!(workflow.contains("if: needs.publish.outputs.published_sha != ''"));
        assert!(workflow.contains("uses: ./.github/workflows/full-quality.yaml"));
        assert!(workflow.contains("revision: ${{ needs.publish.outputs.published_sha }}"));
        let quality = fs::read_to_string(root.join(".github/workflows/full-quality.yaml")).unwrap();
        assert!(quality.contains("workflow_call:"));
        assert!(quality.contains("EXPECTED_SHA: ${{ inputs.revision || github.sha }}"));
        assert!(quality.contains("ref: ${{ env.EXPECTED_SHA }}"));
        assert!(quality.contains(r#"test "$(git rev-parse HEAD)" = "$EXPECTED_SHA""#));
        assert!(quality.contains("--all --tests"));
        assert!(workflow.contains("--marketplace") && workflow.contains("--marketplace-check"));
        assert!(!workflow.contains("scripts/briareus_marketplace.py"));
        assert!(!workflow.contains("BRIAREUS_DISPATCH_TOKEN"));
        assert!(!workflow.contains("ai-agent-workflow"));
        assert!(
            !root
                .join(".github/workflows/ai-agent-workflow-dispatch.yml")
                .exists()
        );
    }
}
