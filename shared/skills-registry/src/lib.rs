//! Hand-owned current GitHub skills catalog. No drafts or revision history.
//! Imported files are data, never executed or treated as server instructions.
pub mod database;
mod import;
pub mod polling;
mod registry;
pub mod routes;
mod store;
pub mod sync_observer;
pub mod webhook_config;
pub mod webhook_queue;

pub use briareus_skills_contracts::*;
pub use import::{fetch_github_archive, import_archive, import_files};
pub use registry::*;
pub use store::SkillStore;

use base64::{Engine, engine::general_purpose::STANDARD};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_CONTENT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_FILES: usize = 8192;
pub const MAX_CHUNK_BYTES: usize = 16 * 1024;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SkillError {
    #[error("skills management access denied")]
    Denied,
    #[error("invalid skill source or path")]
    InvalidSource,
    #[error("invalid or unsupported marketplace manifest")]
    Manifest,
    #[error("invalid skill metadata")]
    Metadata,
    #[error("source or file exceeds configured limits")]
    Limit,
    #[error("skill registry storage unavailable")]
    Storage,
    #[error("source download unavailable")]
    Unavailable,
    #[error("revision content failed integrity validation")]
    Integrity,
    #[error("skill or revision not found")]
    NotFound,
    #[error("source configuration changed; reload before editing")]
    Conflict,
    #[error("skill or source is not enabled and approved")]
    Disabled,
    #[error("invalid read offset or chunk size")]
    Range,
}

pub type Result<T> = std::result::Result<T, SkillError>;

pub fn slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !value.starts_with('-')
        && !value.ends_with('-')
        && !value.contains("--")
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub fn relative_path(value: &str) -> Result<&str> {
    if value.is_empty()
        || value.len() > 512
        || value.contains('\\')
        || value
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == ".." || p.eq_ignore_ascii_case(".git"))
        || value.chars().any(|c| c.is_control())
    {
        return Err(SkillError::InvalidSource);
    }
    Ok(value)
}

fn repository_part(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 100
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

pub fn git_commit(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    #[default]
    Github,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SourceSpec {
    /// Stable operator-assigned identifier, independent of upstream branch names.
    pub id: String,
    #[serde(default)]
    pub kind: SourceKind,
    /// Explicit public GitHub owner/repository.
    #[serde(default)]
    pub repository: String,
    /// Empty for a repository-root marketplace.
    #[serde(default)]
    pub marketplace_root: String,
}
impl SourceSpec {
    pub fn validate(&self) -> Result<()> {
        if !slug(&self.id) {
            return Err(SkillError::InvalidSource);
        }
        let Some((owner, repo)) = self.repository.split_once('/') else {
            return Err(SkillError::InvalidSource);
        };
        if !repository_part(owner) || !repository_part(repo) {
            return Err(SkillError::InvalidSource);
        }
        if !self.marketplace_root.is_empty() {
            relative_path(&self.marketplace_root)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Blob {
    pub size: usize,
    pub sha256: String,
    // Preserve binary resources exactly, without lossy conversion.
    content_base64: String,
}
impl Blob {
    fn new(data: &[u8]) -> Result<Self> {
        if data.len() > MAX_FILE_BYTES {
            return Err(SkillError::Limit);
        }
        Ok(Self {
            size: data.len(),
            sha256: sha256(data),
            content_base64: STANDARD.encode(data),
        })
    }
    fn verified_bytes(&self) -> Result<Vec<u8>> {
        if self.size > MAX_FILE_BYTES || self.content_base64.len() > MAX_FILE_BYTES.div_ceil(3) * 4
        {
            return Err(SkillError::Limit);
        }
        let bytes = STANDARD
            .decode(&self.content_base64)
            .map_err(|_| SkillError::Integrity)?;
        if bytes.len() != self.size || sha256(&bytes) != self.sha256 {
            return Err(SkillError::Integrity);
        }
        Ok(bytes)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub files: BTreeMap<String, Blob>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub description: String,
    pub skills: BTreeMap<String, Skill>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub source: SourceSpec,
    /// Original upstream commit, not a claim that edited bytes exist in Git.
    pub commit: Option<String>,
    pub packages: BTreeMap<String, Package>,
}
fn validate_package(name: &str, p: &Package) -> Result<()> {
    if !slug(name) || p.name != name || p.version.len() > 128 || p.description.len() > 4096 {
        return Err(SkillError::Metadata);
    }
    Ok(())
}
/// Validate the complete published snapshot independently of imported file
/// transport. A saved snapshot must never exceed registry read limits.
#[derive(Default)]
struct SnapshotBudget {
    skill_count: usize,
    file_count: usize,
    content_bytes: usize,
}

impl SnapshotBudget {
    fn record_skill(&mut self) -> Result<()> {
        self.skill_count += 1;
        if self.skill_count > 512 {
            return Err(SkillError::Metadata);
        }
        Ok(())
    }

    fn record_file(&mut self, size: usize) -> Result<()> {
        self.file_count += 1;
        self.content_bytes = self
            .content_bytes
            .checked_add(size)
            .ok_or(SkillError::Limit)?;
        if self.file_count > MAX_FILES || self.content_bytes > MAX_CONTENT_BYTES {
            return Err(SkillError::Limit);
        }
        Ok(())
    }
}

fn validate_skill(name: &str, skill: &Skill, budget: &mut SnapshotBudget) -> Result<()> {
    if !slug(name) || skill.name != name {
        return Err(SkillError::Metadata);
    }
    let head = skill
        .files
        .get("SKILL.md")
        .ok_or(SkillError::Metadata)?
        .verified_bytes()?;
    if import::parse_skill(&head, name)? != skill.description {
        return Err(SkillError::Metadata);
    }
    for (path, blob) in &skill.files {
        relative_path(path)?;
        budget.record_file(blob.verified_bytes()?.len())?;
    }
    Ok(())
}

fn validate_package_skills(
    name: &str,
    package: &Package,
    budget: &mut SnapshotBudget,
) -> Result<()> {
    validate_package(name, package)?;
    for (name, skill) in &package.skills {
        budget.record_skill()?;
        validate_skill(name, skill, budget)?;
    }
    Ok(())
}

impl Snapshot {
    pub(crate) fn validate(&self) -> Result<()> {
        self.source.validate()?;
        if !self.commit.as_deref().is_some_and(git_commit) {
            return Err(SkillError::InvalidSource);
        }
        if self.packages.is_empty() || self.packages.len() > 128 {
            return Err(SkillError::Metadata);
        }
        let mut budget = SnapshotBudget::default();
        for (name, package) in &self.packages {
            validate_package_skills(name, package, &mut budget)?;
        }
        if budget.skill_count == 0 {
            Err(SkillError::Metadata)
        } else {
            Ok(())
        }
    }
    pub fn digest(&self) -> Result<String> {
        Ok(sha256(
            &serde_json::to_vec(self).map_err(|_| SkillError::Integrity)?,
        ))
    }

    pub fn skill(&self, package: &str, name: &str) -> Result<&Skill> {
        self.packages
            .get(package)
            .and_then(|p| p.skills.get(name))
            .ok_or(SkillError::NotFound)
    }
}

struct EncodedChunk {
    end: usize,
    encoding: Encoding,
    data: String,
}

fn utf8_chunk(text: &str, offset: usize, mut end: usize) -> Result<EncodedChunk> {
    if !text.is_char_boundary(offset) {
        return Err(SkillError::Range);
    }
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Ok(EncodedChunk {
        end,
        encoding: Encoding::Utf8,
        data: text[offset..end].to_owned(),
    })
}

fn bounded_chunk(bytes: &[u8], offset: usize, limit: usize) -> Result<EncodedChunk> {
    if offset > bytes.len() {
        return Err(SkillError::Range);
    }
    let end = offset.saturating_add(limit).min(bytes.len());
    match std::str::from_utf8(bytes) {
        Ok(text) => utf8_chunk(text, offset, end),
        Err(_) => Ok(EncodedChunk {
            end,
            encoding: Encoding::Base64,
            data: STANDARD.encode(&bytes[offset..end]),
        }),
    }
}

impl Skill {
    pub fn list_files(&self) -> Vec<FileInfo> {
        self.files
            .iter()
            .map(|(path, b)| FileInfo {
                path: path.clone(),
                size: b.size,
                sha256: b.sha256.clone(),
            })
            .collect()
    }
    pub fn read(
        &self,
        revision: &str,
        path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ReadChunk> {
        relative_path(path)?;
        if !(4..=MAX_CHUNK_BYTES).contains(&limit) {
            return Err(SkillError::Range);
        }
        let blob = self.files.get(path).ok_or(SkillError::NotFound)?;
        let bytes = blob.verified_bytes()?;
        let chunk = bounded_chunk(&bytes, offset, limit)?;
        Ok(ReadChunk {
            revision: revision.to_owned(),
            path: path.to_owned(),
            sha256: blob.sha256.clone(),
            total_bytes: bytes.len(),
            offset,
            next_offset: (chunk.end < bytes.len()).then_some(chunk.end),
            encoding: chunk.encoding,
            data: chunk.data,
        })
    }
}

#[cfg(test)]
mod chunk_read_tests {
    use super::*;

    fn skill_with_file(path: &str, data: &[u8]) -> Skill {
        Skill {
            name: "fixture".into(),
            description: String::new(),
            files: BTreeMap::from([(path.to_owned(), Blob::new(data).unwrap())]),
        }
    }

    #[test]
    fn empty_package_snapshot_retains_its_validation_error() {
        let mut snapshot = empty_package_snapshot();
        assert_eq!(snapshot.validate(), Err(SkillError::Metadata));
        snapshot.commit = None;
        assert_eq!(snapshot.validate(), Err(SkillError::InvalidSource));
    }

    fn empty_package_snapshot() -> Snapshot {
        let source = SourceSpec {
            id: "fixture".into(),
            kind: SourceKind::Github,
            repository: "Example/Workflow".into(),
            marketplace_root: String::new(),
        };
        let package = Package {
            name: "bundle".into(),
            version: "1".into(),
            description: String::new(),
            skills: BTreeMap::new(),
        };
        Snapshot {
            source,
            commit: Some("a".repeat(40)),
            packages: BTreeMap::from([("bundle".into(), package)]),
        }
    }

    #[test]
    fn utf8_chunks_preserve_scalar_boundaries_and_exact_offsets() {
        let skill = skill_with_file("SKILL.md", "αβγ".as_bytes());
        let first = skill.read("revision", "SKILL.md", 0, 4).unwrap();
        assert_eq!(first.data, "αβ");
        assert_eq!(first.next_offset, Some(4));
        let last = skill.read("revision", "SKILL.md", 4, 4).unwrap();
        assert_eq!(last.data, "γ");
        assert!(last.next_offset.is_none());
        assert_eq!(
            skill.read("revision", "SKILL.md", 1, 4),
            Err(SkillError::Range)
        );
        assert_eq!(
            skill.read("revision", "SKILL.md", 0, 3),
            Err(SkillError::Range)
        );
    }

    #[test]
    fn binary_reads_are_base64_and_integrity_checked() {
        let bytes = [0xffu8, 0x00, 0x11];
        let mut skill = skill_with_file("asset.bin", &bytes);
        let chunk = skill.read("revision", "asset.bin", 0, 4).unwrap();
        assert!(matches!(chunk.encoding, Encoding::Base64));
        assert_eq!(chunk.data, STANDARD.encode(bytes));
        assert!(chunk.next_offset.is_none());
        skill.files.get_mut("asset.bin").unwrap().size += 1;
        assert!(matches!(
            skill.read("revision", "asset.bin", 0, 4),
            Err(SkillError::Integrity)
        ));
    }
}
