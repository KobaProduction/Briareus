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
fn validate_skill(name: &str, skill: &Skill, files: &mut usize, total: &mut usize) -> Result<()> {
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
        let bytes = blob.verified_bytes()?;
        *files += 1;
        *total = total.checked_add(bytes.len()).ok_or(SkillError::Limit)?;
        if *files > MAX_FILES || *total > MAX_CONTENT_BYTES {
            return Err(SkillError::Limit);
        }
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
        let (mut skills, mut files, mut total) = (0usize, 0usize, 0usize);
        for (package, p) in &self.packages {
            validate_package(package, p)?;
            for (name, skill) in &p.skills {
                skills += 1;
                if skills > 512 {
                    return Err(SkillError::Metadata);
                }
                validate_skill(name, skill, &mut files, &mut total)?;
            }
        }
        if skills == 0 {
            return Err(SkillError::Metadata);
        }
        Ok(())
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
        if offset > bytes.len() {
            return Err(SkillError::Range);
        }
        let mut end = offset.saturating_add(limit).min(bytes.len());
        let (encoding, data) = match std::str::from_utf8(&bytes) {
            Ok(text) => {
                if !text.is_char_boundary(offset) {
                    return Err(SkillError::Range);
                }
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                (Encoding::Utf8, text[offset..end].to_owned())
            }
            Err(_) => (Encoding::Base64, STANDARD.encode(&bytes[offset..end])),
        };
        Ok(ReadChunk {
            revision: revision.to_owned(),
            path: path.to_owned(),
            sha256: blob.sha256.clone(),
            total_bytes: bytes.len(),
            offset,
            next_offset: (end < bytes.len()).then_some(end),
            encoding,
            data,
        })
    }
}
