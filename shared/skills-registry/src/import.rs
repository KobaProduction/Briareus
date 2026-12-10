//! Import a pinned, bounded GitHub archive. No extraction to disk and no execution.
use super::*;
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::io::{Cursor, Read};
use yaml_rust2::{
    YamlLoader,
    scanner::{Scanner, TokenType},
};

const MAX_COMPRESSED: usize = 16 * 1024 * 1024;
const MAX_MANIFEST: usize = 256 * 1024;
const MAX_FRONTMATTER: usize = 16 * 1024;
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

fn json<T: serde::de::DeserializeOwned>(
    files: &BTreeMap<String, Vec<u8>>,
    path: &str,
) -> Result<T> {
    let bytes = files.get(path).ok_or(SkillError::Manifest)?;
    if bytes.len() > MAX_MANIFEST {
        return Err(SkillError::Limit);
    }
    serde_json::from_slice(bytes).map_err(|_| SkillError::Manifest)
}

pub(super) fn parse_skill(bytes: &[u8], name: &str) -> Result<String> {
    let text = std::str::from_utf8(bytes).map_err(|_| SkillError::Metadata)?;
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some("---") {
        return Err(SkillError::Metadata);
    }
    let mut yaml = String::new();
    let mut closed = false;
    for line in lines {
        if line.trim_end() == "---" {
            closed = true;
            break;
        }
        if yaml.len() + line.len() > MAX_FRONTMATTER {
            return Err(SkillError::Limit);
        }
        yaml.push_str(line);
    }
    if !closed {
        return Err(SkillError::Metadata);
    }
    // Reject aliases/anchors/tags before loading to avoid expansion and ambiguity.
    let mut scanner = Scanner::new(yaml.chars());
    let mut tokens = 0;
    for token in scanner.by_ref() {
        tokens += 1;
        if tokens > 1024
            || matches!(
                token.1,
                TokenType::Alias(_) | TokenType::Anchor(_) | TokenType::Tag(_, _)
            )
        {
            return Err(SkillError::Metadata);
        }
    }
    if scanner.get_error().is_some() {
        return Err(SkillError::Metadata);
    }
    let docs = YamlLoader::load_from_str(&yaml).map_err(|_| SkillError::Metadata)?;
    if docs.len() != 1 || docs[0].as_hash().is_none() {
        return Err(SkillError::Metadata);
    }
    let actual = docs[0]["name"].as_str().ok_or(SkillError::Metadata)?;
    let desc = docs[0]["description"]
        .as_str()
        .ok_or(SkillError::Metadata)?;
    if actual != name || !slug(actual) || desc.trim().is_empty() || desc.chars().count() > 1024 {
        return Err(SkillError::Metadata);
    }
    Ok(desc.to_owned())
}

/// Trusted transport provides a pinned source archive; reject unsafe paths and
/// types without writing any files. Archive root is stripped exactly once.
pub fn import_archive(source: SourceSpec, commit: String, compressed: &[u8]) -> Result<Snapshot> {
    source.validate()?;
    if source.kind != SourceKind::Github || !git_commit(&commit) {
        return Err(SkillError::InvalidSource);
    }
    if compressed.len() > MAX_COMPRESSED {
        return Err(SkillError::Limit);
    }
    let mut raw = Vec::new();
    GzDecoder::new(compressed)
        .take(MAX_ARCHIVE_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| SkillError::Manifest)?;
    if raw.len() > MAX_ARCHIVE_BYTES {
        return Err(SkillError::Limit);
    }
    let mut archive = tar::Archive::new(Cursor::new(raw));
    let mut root: Option<String> = None;
    let mut files = BTreeMap::new();
    let mut count = 0usize;
    for entry in archive.entries().map_err(|_| SkillError::Manifest)? {
        let mut entry = entry.map_err(|_| SkillError::Manifest)?;
        let ty = entry.header().entry_type();
        if ty.is_pax_global_extensions() {
            continue;
        }
        count += 1;
        if count > MAX_FILES {
            return Err(SkillError::Limit);
        }
        let path = std::str::from_utf8(&entry.path_bytes())
            .map_err(|_| SkillError::InvalidSource)?
            .trim_end_matches('/')
            .to_owned();
        relative_path(&path)?;
        let (prefix, rest) = path.split_once('/').unwrap_or((&path, ""));
        match &root {
            Some(r) if r != prefix => return Err(SkillError::InvalidSource),
            None => root = Some(prefix.to_owned()),
            _ => {}
        }
        if ty.is_dir() {
            continue;
        }
        if !ty.is_file() || rest.is_empty() {
            return Err(SkillError::InvalidSource);
        }
        if entry.size() > MAX_FILE_BYTES as u64 {
            return Err(SkillError::Limit);
        }
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|_| SkillError::Manifest)?;
        if data.len() > MAX_FILE_BYTES || files.insert(rest.to_owned(), data).is_some() {
            return Err(SkillError::Manifest);
        }
    }
    import_files(source, commit, files)
}

/// Parse a bounded regular-file tree. Local fixtures use the same path/manifest
/// validation as the archive adapter. No caller path is opened by this function.
pub fn import_files(
    source: SourceSpec,
    commit: String,
    files: BTreeMap<String, Vec<u8>>,
) -> Result<Snapshot> {
    source.validate()?;
    if source.kind != SourceKind::Github || !git_commit(&commit) {
        return Err(SkillError::InvalidSource);
    }
    if files.len() > MAX_FILES {
        return Err(SkillError::Limit);
    }
    let mut total = 0usize;
    for (p, b) in &files {
        relative_path(p)?;
        total = total.checked_add(b.len()).ok_or(SkillError::Limit)?;
        if b.len() > MAX_FILE_BYTES || total > MAX_ARCHIVE_BYTES {
            return Err(SkillError::Limit);
        }
    }
    let manifest = joined(&source.marketplace_root, ".agents/plugins/marketplace.json")?;
    let marketplace: Marketplace = json(&files, &manifest)?;
    if marketplace.plugins.is_empty() || marketplace.plugins.len() > MAX_PACKAGES {
        return Err(SkillError::Manifest);
    }
    let mut packages = BTreeMap::new();
    let mut skill_count = 0usize;
    let mut content_total = 0usize;
    for entry in marketplace.plugins {
        if !slug(&entry.name)
            || entry.source.source != "local"
            || packages.contains_key(&entry.name)
        {
            return Err(SkillError::Manifest);
        }
        let path = joined(&source.marketplace_root, &entry.source.path)?;
        let mut manifests = Vec::new();
        for candidate in [
            "plugin.json",
            ".codex-plugin/plugin.json",
            ".claude-plugin/plugin.json",
        ] {
            let p = joined(&path, candidate)?;
            if files.contains_key(&p) {
                manifests.push(json::<PluginManifest>(&files, &p)?);
            }
        }
        let plugin = manifests.first().ok_or(SkillError::Manifest)?;
        let skills_root = joined(&path, &plugin.skills)?;
        if plugin.name != entry.name
            || plugin.version.len() > 128
            || plugin.description.len() > 4096
            || manifests.iter().any(|m| {
                m.name != plugin.name
                    || m.version != plugin.version
                    || joined(&path, &m.skills).ok().as_deref() != Some(&skills_root)
            })
        {
            return Err(SkillError::Manifest);
        }
        let prefix = format!("{skills_root}/");
        let mut skills = BTreeMap::new();
        for (file, bytes) in files.range(prefix.clone()..) {
            let Some(rest) = file.strip_prefix(&prefix) else {
                break;
            };
            let Some((name, "SKILL.md")) = rest.split_once('/') else {
                continue;
            };
            let description = parse_skill(bytes, name)?;
            skill_count += 1;
            if skill_count > MAX_SKILLS {
                return Err(SkillError::Limit);
            }
            let skill_prefix = format!("{prefix}{name}/");
            let mut blobs = BTreeMap::new();
            for (p, data) in files.range(skill_prefix.clone()..) {
                let Some(relative) = p.strip_prefix(&skill_prefix) else {
                    break;
                };
                content_total = content_total
                    .checked_add(data.len())
                    .ok_or(SkillError::Limit)?;
                if content_total > MAX_CONTENT_BYTES {
                    return Err(SkillError::Limit);
                }
                blobs.insert(relative.to_owned(), Blob::new(data)?);
            }
            skills.insert(
                name.to_owned(),
                Skill {
                    name: name.to_owned(),
                    description,
                    files: blobs,
                },
            );
        }
        if skills.is_empty() {
            return Err(SkillError::Manifest);
        }
        packages.insert(
            entry.name.clone(),
            Package {
                name: entry.name,
                version: plugin.version.clone(),
                description: plugin.description.clone(),
                skills,
            },
        );
    }
    Ok(Snapshot {
        source,
        commit: Some(commit),
        parent_revision: None,
        packages,
    })
}

/// Only public, immutable GitHub archives in the initial adapter. The caller
/// must explicitly stage and approve the resulting digest. No credentials,
/// redirects, user-controlled host, arbitrary URL, or automatic activation.
pub async fn fetch_github_archive(source: SourceSpec, commit: String) -> Result<Snapshot> {
    source.validate()?;
    if source.kind != SourceKind::Github || !git_commit(&commit) {
        return Err(SkillError::InvalidSource);
    }
    let url = format!(
        "https://codeload.github.com/{}/tar.gz/{}",
        source.repository, commit
    );
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|_| SkillError::Unavailable)?;
    let mut response = client
        .get(url)
        .header("User-Agent", "Briareus-Skills-Manager")
        .send()
        .await
        .map_err(|_| SkillError::Unavailable)?;
    if !response.status().is_success() {
        return Err(SkillError::Unavailable);
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_COMPRESSED as u64)
    {
        return Err(SkillError::Limit);
    }
    let mut compressed = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| SkillError::Unavailable)?
    {
        if chunk.len() > MAX_COMPRESSED.saturating_sub(compressed.len()) {
            return Err(SkillError::Limit);
        }
        compressed.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || import_archive(source, commit, &compressed))
        .await
        .map_err(|_| SkillError::Unavailable)?
}

/// Read the default branch HEAD through GitHub's fixed raw-SHA representation.
/// No user-supplied host/ref, redirects, credentials or automatic import.
pub(super) async fn fetch_github_head(source: &SourceSpec) -> Result<String> {
    fetch_github_head_ref(source, "HEAD").await
}

/// Resolve the configured branch for a source-scoped GitHub webhook.
pub(super) async fn fetch_github_head_ref(source: &SourceSpec, reference: &str) -> Result<String> {
    if reference != "HEAD" && !super::webhook_config::valid_branch(reference) {
        return Err(SkillError::InvalidSource);
    }
    source.validate()?;
    if source.kind != SourceKind::Github {
        return Err(SkillError::InvalidSource);
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|_| SkillError::Unavailable)?;
    let mut url = reqwest::Url::parse(&format!(
        "https://api.github.com/repos/{}/commits/HEAD",
        source.repository
    ))
    .map_err(|_| SkillError::InvalidSource)?;
    url.path_segments_mut()
        .map_err(|_| SkillError::InvalidSource)?
        .pop()
        .push(reference);
    let mut response = client
        .get(url)
        .header("User-Agent", "Briareus-Skills-Manager")
        .header("Accept", "application/vnd.github.sha")
        .send()
        .await
        .map_err(|_| SkillError::Unavailable)?;
    if !response.status().is_success() {
        return Err(SkillError::Unavailable);
    }
    if response.content_length().is_some_and(|n| n > 128) {
        return Err(SkillError::Limit);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| SkillError::Unavailable)?
    {
        if chunk.len() > 128usize.saturating_sub(body.len()) {
            return Err(SkillError::Limit);
        }
        body.extend_from_slice(&chunk);
    }
    let sha = std::str::from_utf8(&body)
        .map_err(|_| SkillError::Unavailable)?
        .trim();
    if !git_commit(sha) {
        return Err(SkillError::Unavailable);
    }
    Ok(sha.to_owned())
}
