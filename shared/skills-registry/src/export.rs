//! Portable skill/plugin archives. Export is local delivery, never publication.
use super::*;
use semver::{BuildMetadata, Version};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Write},
};
use unicode_normalization::UnicodeNormalization;
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const PROVENANCE: &str = "_briareus-export.json";
const MAX_EXPORT_ENTRIES: usize = MAX_FILES + 128 * 3 + 2;

#[derive(Default)]
struct PortablePaths {
    files: BTreeSet<String>,
    directories: BTreeMap<String, String>,
}

fn portable_component(part: &str) -> bool {
    if part.len() > 255
        || part.ends_with(['.', ' '])
        || part
            .chars()
            .any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    let stem = part
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(*prefix).is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

impl PortablePaths {
    fn insert(&mut self, path: &str) -> Result<()> {
        // Registry paths are relative; generated prefixes can extend their length.
        if path.len() > 1024 || path.contains('\\') || path.chars().any(char::is_control) {
            return Err(SkillError::ExportPath);
        }
        let components: Vec<_> = path.split('/').collect();
        if components.iter().any(|p| {
            p.is_empty()
                || matches!(*p, "." | "..")
                || p.eq_ignore_ascii_case(".git")
                || !portable_component(p)
        }) {
            return Err(SkillError::ExportPath);
        }
        for i in 1..=components.len() {
            let original = components[..i].join("/");
            let folded: String = original.nfkc().flat_map(char::to_lowercase).collect();
            // Compatibility normalization must not introduce separators or traversal.
            if folded.split('/').count() != i
                || folded.contains('\\')
                || folded.split('/').any(|p| {
                    p.is_empty() || matches!(p, "." | "..") || p == ".git" || !portable_component(p)
                })
            {
                return Err(SkillError::ExportPath);
            }
            if i == components.len() {
                if self.directories.contains_key(&folded) || !self.files.insert(folded) {
                    return Err(SkillError::ExportPath);
                }
            } else {
                if self.files.contains(&folded) {
                    return Err(SkillError::ExportPath);
                }
                if let Some(previous) = self.directories.insert(folded, original.clone())
                    && previous != original
                {
                    return Err(SkillError::ExportPath);
                }
            }
        }
        Ok(())
    }
}

struct Archive {
    writer: ZipWriter<Cursor<Vec<u8>>>,
    paths: PortablePaths,
    entries: usize,
    budget: usize,
}

impl Archive {
    fn new() -> Self {
        Self {
            writer: ZipWriter::new(Cursor::new(Vec::new())),
            paths: PortablePaths::default(),
            entries: 0,
            budget: 1024,
        }
    }

    fn file(&mut self, path: &str, bytes: &[u8]) -> Result<()> {
        self.paths.insert(path)?;
        self.entries += 1;
        // Bound both local/central headers, file names and data before allocating.
        self.budget = self
            .budget
            .checked_add(bytes.len() + path.len() * 2 + 256)
            .ok_or(SkillError::Limit)?;
        if self.entries > MAX_EXPORT_ENTRIES || self.budget > MAX_SKILL_EXPORT_BYTES {
            return Err(SkillError::Limit);
        }
        self.writer
            .start_file(
                path,
                SimpleFileOptions::default()
                    .compression_method(CompressionMethod::Stored)
                    .unix_permissions(0o644),
            )
            .map_err(|_| SkillError::Storage)?;
        self.writer
            .write_all(bytes)
            .map_err(|_| SkillError::Storage)
    }

    fn json(&mut self, path: &str, value: &Value) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(value).map_err(|_| SkillError::Integrity)?;
        self.file(path, &bytes)
    }

    fn finish(self) -> Result<Vec<u8>> {
        let bytes = self
            .writer
            .finish()
            .map_err(|_| SkillError::Storage)?
            .into_inner();
        if bytes.len() > MAX_SKILL_EXPORT_BYTES {
            return Err(SkillError::Limit);
        }
        Ok(bytes)
    }
}

fn joined(prefix: &str, path: &str) -> String {
    if prefix.is_empty() {
        path.to_owned()
    } else {
        format!("{prefix}/{path}")
    }
}

fn portable_version(original: &str, revision: &str) -> Result<String> {
    let mut version = Version::parse(original).unwrap_or_else(|_| Version::new(0, 0, 0));
    // Preserve the source version in provenance, and identify edited revisions.
    let metadata = if version.build.is_empty() {
        format!("briareus.{}", &revision[..12])
    } else {
        format!("{}.briareus.{}", version.build, &revision[..12])
    };
    version.build = BuildMetadata::new(&metadata).map_err(|_| SkillError::Metadata)?;
    Ok(version.to_string())
}

fn manifests(archive: &mut Archive, prefix: &str, package: &Package, revision: &str) -> Result<()> {
    let version = portable_version(&package.version, revision)?;
    let description = if package.description.trim().is_empty() {
        format!("Approved {} skills exported from Briareus", package.name)
    } else {
        package.description.clone()
    };
    archive.json(
        &joined(prefix, "plugin.json"),
        &json!({
            "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
            "name": package.name, "version": version, "description": description
        }),
    )?;
    archive.json(
        &joined(prefix, ".codex-plugin/plugin.json"),
        &json!({
            "name": package.name, "version": version, "description": description,
            "skills": "./skills/", "interface": { "displayName": package.name }
        }),
    )
}

/// The caller checks generation, activation, enabled state and private consent.
pub(super) fn build(
    snapshot: &Snapshot,
    request: &ExportRequest,
    skills: &[SkillSummary],
) -> Result<Vec<u8>> {
    snapshot.validate()?;
    let mut archive = Archive::new();
    let mut records = Vec::new();
    let mut packages = BTreeSet::new();
    let mut marketplace = Vec::new();
    for summary in skills {
        let package = snapshot
            .packages
            .get(&summary.package)
            .ok_or(SkillError::Integrity)?;
        let skill = snapshot.skill(&summary.package, &summary.name)?;
        let prefix = match &request.target {
            ExportTarget::Skill { .. } => summary.name.clone(),
            ExportTarget::Package { .. } => format!("skills/{}", summary.name),
            ExportTarget::Marketplace => {
                format!("plugins/{}/skills/{}", summary.package, summary.name)
            }
        };
        if !matches!(request.target, ExportTarget::Skill { .. })
            && packages.insert(summary.package.clone())
        {
            let plugin_root = if matches!(request.target, ExportTarget::Marketplace) {
                format!("plugins/{}", package.name)
            } else {
                String::new()
            };
            manifests(&mut archive, &plugin_root, package, &request.revision)?;
            if matches!(request.target, ExportTarget::Marketplace) {
                marketplace.push(json!({
                    "name": package.name,
                    "source": {"source":"local", "path": format!("./{plugin_root}")},
                    "policy": {"installation":"AVAILABLE", "authentication":"ON_INSTALL"},
                    "category":"Productivity"
                }));
            }
        }
        let mut files = Vec::new();
        for (path, blob) in &skill.files {
            relative_path(path)?;
            let target = joined(&prefix, path);
            let bytes = blob.verified_bytes()?;
            archive.file(&target, &bytes)?;
            files.push(json!({"path": path, "archive_path": target, "size": blob.size, "sha256": blob.sha256}));
        }
        records.push(json!({
            "package": summary.package, "name": summary.name, "package_version": package.version,
            "public_intent": summary.public, "files": files
        }));
    }
    if matches!(request.target, ExportTarget::Marketplace) {
        archive.json(
            ".agents/plugins/marketplace.json",
            &json!({
                "name": format!("briareus-{}", snapshot.source.id),
                "interface": {"displayName": format!("Briareus / {}", snapshot.source.id)},
                "plugins": marketplace
            }),
        )?;
    }
    // A standalone skill ZIP contains one root skill folder only.
    let provenance = match &request.target {
        ExportTarget::Skill { name, .. } => joined(name, PROVENANCE),
        _ => PROVENANCE.into(),
    };
    archive.json(
        &provenance,
        &json!({
            "schema": "briareus.skills-export.v1", "source": snapshot.source,
            "revision": request.revision, "generation": request.generation,
            "commit": snapshot.commit, "parent_revision": snapshot.parent_revision,
            "target": request.target, "skills": records,
            "publication": "local-download-only"
        }),
    )?;
    archive.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_ambiguous_portable_paths() {
        for path in [
            "../escape",
            "/absolute",
            "a/../b",
            "a\\\\b",
            "a/C:drive",
            "CON.txt",
            "a/LPT1",
            "a/end.",
            "a/end ",
            "a/．．/x",
            "a/／x",
            "a/.git/x",
        ] {
            assert_eq!(
                PortablePaths::default().insert(path),
                Err(SkillError::ExportPath),
                "{path}"
            );
        }
        let mut paths = PortablePaths::default();
        paths.insert("demo/references/Guide.md").unwrap();
        assert_eq!(
            paths.insert("demo/references/guide.md"),
            Err(SkillError::ExportPath)
        );
        assert_eq!(
            paths.insert("demo/References/other.md"),
            Err(SkillError::ExportPath)
        );
        assert_eq!(paths.insert("demo/references"), Err(SkillError::ExportPath));
        let mut paths = PortablePaths::default();
        paths.insert("a/é.md").unwrap();
        assert_eq!(paths.insert("a/e\u{301}.md"), Err(SkillError::ExportPath));
    }
}
