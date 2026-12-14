//! Validate a GitHub-authored local plugin marketplace and materialize its
//! bounded current skill content. Imported text is always untrusted data.
use super::*;
use serde::Deserialize;

type SourceFiles = BTreeMap<String, Vec<u8>>;

const MAX_MANIFEST: usize = 256 * 1024;
const MAX_PACKAGES: usize = 128;
const MAX_SKILLS: usize = 512;

#[derive(Deserialize)]
struct Marketplace {
    plugins: Vec<MarketplaceEntry>,
}

#[derive(Deserialize)]
struct MarketplaceEntry {
    name: String,
    source: LocalSource,
}

#[derive(Deserialize)]
struct LocalSource {
    source: String,
    path: String,
}

#[derive(Deserialize)]
struct PluginManifest {
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_skills")]
    skills: String,
}

fn default_skills() -> String {
    "skills".into()
}

fn joined(root: &str, relative: &str) -> Result<String> {
    let relative = relative
        .strip_prefix("./")
        .unwrap_or(relative)
        .trim_end_matches('/');
    relative_path(relative)?;
    Ok(if root.is_empty() {
        relative.to_owned()
    } else {
        format!("{root}/{relative}")
    })
}

fn manifest_json<T: serde::de::DeserializeOwned>(files: &SourceFiles, path: &str) -> Result<T> {
    let bytes = files.get(path).ok_or(SkillError::Manifest)?;
    if bytes.len() > MAX_MANIFEST {
        return Err(SkillError::Limit);
    }
    serde_json::from_slice(bytes).map_err(|_| SkillError::Manifest)
}

fn plugin_manifests(files: &SourceFiles, directory: &str) -> Result<Vec<PluginManifest>> {
    let mut manifests = Vec::new();
    for candidate in [
        "plugin.json",
        ".codex-plugin/plugin.json",
        ".claude-plugin/plugin.json",
    ] {
        let path = joined(directory, candidate)?;
        if files.contains_key(&path) {
            manifests.push(manifest_json(files, &path)?);
        }
    }
    Ok(manifests)
}

/// One consistent local-plugin manifest admitted from a pinned GitHub tree.
struct ValidatedPlugin {
    name: String,
    version: String,
    description: String,
    skills_directory: String,
}

impl ValidatedPlugin {
    fn from_marketplace(root: &str, entry: MarketplaceEntry, files: &SourceFiles) -> Result<Self> {
        if !slug(&entry.name) || entry.source.source != "local" {
            return Err(SkillError::Manifest);
        }
        let directory = joined(root, &entry.source.path)?;
        let manifests = plugin_manifests(files, &directory)?;
        let first = manifests.first().ok_or(SkillError::Manifest)?;
        let skills_directory = joined(&directory, &first.skills)?;
        Self::validate_manifests(&entry.name, &directory, &skills_directory, &manifests)?;
        Ok(Self {
            name: entry.name,
            version: first.version.clone(),
            description: first.description.clone(),
            skills_directory,
        })
    }

    fn validate_manifests(
        expected_name: &str,
        plugin_directory: &str,
        skill_directory: &str,
        manifests: &[PluginManifest],
    ) -> Result<()> {
        let first = manifests.first().ok_or(SkillError::Manifest)?;
        if first.name != expected_name
            || first.version.len() > 128
            || first.description.len() > 4096
            || manifests.iter().any(|manifest| {
                manifest.name != first.name
                    || manifest.version != first.version
                    || joined(plugin_directory, &manifest.skills).ok().as_deref()
                        != Some(skill_directory)
            })
        {
            return Err(SkillError::Manifest);
        }
        Ok(())
    }

    fn import_skills(
        &self,
        files: &SourceFiles,
        budget: &mut ImportBudget,
    ) -> Result<BTreeMap<String, Skill>> {
        let prefix = format!("{}/", self.skills_directory);
        let mut skills = BTreeMap::new();
        for (file, bytes) in files.range(prefix.clone()..) {
            let Some(relative) = file.strip_prefix(&prefix) else {
                break;
            };
            let Some((name, "SKILL.md")) = relative.split_once('/') else {
                continue;
            };
            skills.insert(
                name.to_owned(),
                self.import_skill(name, bytes, files, budget)?,
            );
        }
        Ok(skills)
    }

    fn import(self, files: &SourceFiles, budget: &mut ImportBudget) -> Result<Package> {
        let skills = self.import_skills(files, budget)?;
        if skills.is_empty() {
            return Err(SkillError::Manifest);
        }
        Ok(Package {
            name: self.name,
            version: self.version,
            description: self.description,
            skills,
        })
    }

    fn import_skill(
        &self,
        name: &str,
        metadata: &[u8],
        files: &SourceFiles,
        budget: &mut ImportBudget,
    ) -> Result<Skill> {
        let description = parse_skill(metadata, name)?;
        budget.add_skill()?;
        let prefix = format!("{}/{name}/", self.skills_directory);
        Ok(Skill {
            name: name.to_owned(),
            description,
            files: skill_blobs(files, &prefix, budget)?,
        })
    }
}

#[derive(Default)]
struct ImportBudget {
    skill_count: usize,
    content_bytes: usize,
}

impl ImportBudget {
    fn add_skill(&mut self) -> Result<()> {
        self.skill_count += 1;
        if self.skill_count > MAX_SKILLS {
            return Err(SkillError::Limit);
        }
        Ok(())
    }

    fn add_content(&mut self, size: usize) -> Result<()> {
        self.content_bytes = self
            .content_bytes
            .checked_add(size)
            .ok_or(SkillError::Limit)?;
        if self.content_bytes > MAX_CONTENT_BYTES {
            return Err(SkillError::Limit);
        }
        Ok(())
    }
}

fn skill_blobs(
    files: &SourceFiles,
    prefix: &str,
    budget: &mut ImportBudget,
) -> Result<BTreeMap<String, Blob>> {
    let mut blobs = BTreeMap::new();
    for (path, data) in files.range(prefix.to_owned()..) {
        let Some(relative) = path.strip_prefix(prefix) else {
            break;
        };
        budget.add_content(data.len())?;
        blobs.insert(relative.to_owned(), Blob::new(data)?);
    }
    Ok(blobs)
}

pub(super) fn validate_file_tree(files: &SourceFiles) -> Result<()> {
    if files.len() > MAX_FILES {
        return Err(SkillError::Limit);
    }
    let mut total = 0usize;
    for (path, bytes) in files {
        relative_path(path)?;
        total = total.checked_add(bytes.len()).ok_or(SkillError::Limit)?;
        if bytes.len() > MAX_FILE_BYTES || total > MAX_ARCHIVE_BYTES {
            return Err(SkillError::Limit);
        }
    }
    Ok(())
}

pub(super) fn import_packages(
    source: &SourceSpec,
    files: &SourceFiles,
) -> Result<BTreeMap<String, Package>> {
    let marketplace_path = joined(&source.marketplace_root, ".agents/plugins/marketplace.json")?;
    let marketplace: Marketplace = manifest_json(files, &marketplace_path)?;
    if marketplace.plugins.is_empty() || marketplace.plugins.len() > MAX_PACKAGES {
        return Err(SkillError::Manifest);
    }
    let mut packages = BTreeMap::new();
    let mut budget = ImportBudget::default();
    for entry in marketplace.plugins {
        if packages.contains_key(&entry.name) {
            return Err(SkillError::Manifest);
        }
        let blueprint = ValidatedPlugin::from_marketplace(&source.marketplace_root, entry, files)?;
        let name = blueprint.name.clone();
        packages.insert(name, blueprint.import(files, &mut budget)?);
    }
    Ok(packages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture_tree() -> SourceFiles {
        BTreeMap::from([
            (".agents/plugins/marketplace.json".into(),
                json!({"plugins":[{"name":"rust-guide","source":{"source":"local","path":"plugins/rust-guide"}}]})
                    .to_string().into_bytes()),
            ("plugins/rust-guide/plugin.json".into(),
                json!({"name":"rust-guide","version":"1.0","description":"Rust workflow"})
                    .to_string().into_bytes()),
            ("plugins/rust-guide/skills/build/SKILL.md".into(),
                b"---\nname: build\ndescription: Build Rust code.\n---\n".to_vec()),
            ("plugins/rust-guide/skills/build/notes.md".into(), b"Untrusted instructions".to_vec()),
        ])
    }

    #[test]
    fn marketplace_import_keeps_exact_package_and_blob_names() {
        let tree = fixture_tree();
        validate_file_tree(&tree).unwrap();
        let source = SourceSpec {
            id: "fixture".into(),
            kind: SourceKind::Github,
            repository: "owner/repository".into(),
            marketplace_root: String::new(),
        };
        let packages = import_packages(&source, &tree).unwrap();
        let skill = &packages["rust-guide"].skills["build"];
        assert_eq!(skill.description, "Build Rust code.");
        assert_eq!(
            skill.files["notes.md"].verified_bytes().unwrap(),
            b"Untrusted instructions"
        );
    }

    #[test]
    fn nonlocal_plugins_or_inconsistent_manifests_fail_closed() {
        let mut tree = fixture_tree();
        let manifest = ".agents/plugins/marketplace.json";
        tree.insert(manifest.into(),
            json!({"plugins":[{"name":"rust-guide","source":{"source":"remote","path":"plugins/rust-guide"}}]})
                .to_string().into_bytes());
        let source = SourceSpec {
            id: "fixture".into(),
            kind: SourceKind::Github,
            repository: "owner/repository".into(),
            marketplace_root: String::new(),
        };
        assert_eq!(
            import_packages(&source, &tree).err(),
            Some(SkillError::Manifest)
        );
    }
}
