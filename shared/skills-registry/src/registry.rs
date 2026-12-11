//! Typed active GitHub snapshots and legacy migration-compatible metadata.
//! GitHub refresh retains only one active snapshot; digests protect reads.
use super::*;
use schemars::JsonSchema;
use std::collections::{BTreeMap, BTreeSet};

const MAX_REVISIONS: usize = 4;
const MAX_RULES: usize = 512;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillKey {
    pub package: String,
    pub name: String,
}
impl SkillKey {
    pub fn path(&self) -> Result<String> {
        if !slug(&self.package) || !slug(&self.name) {
            return Err(SkillError::InvalidSource);
        }
        Ok(format!("{}/{}", self.package, self.name))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MandatoryRule {
    pub skill: SkillKey,
    pub scope: Applicability,
    pub priority: i16,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    #[serde(default)]
    pub disabled_packages: BTreeSet<String>,
    /// Keys are package/name within this source.
    #[serde(default)]
    pub disabled_skills: BTreeSet<String>,
    /// Publication intent only. No anonymous MCP route is enabled by this flag.
    #[serde(default)]
    pub public_skills: BTreeSet<String>,
    #[serde(default)]
    pub mandatory: Vec<MandatoryRule>,
}
impl Settings {
    fn skill_enabled(&self, package: &str, name: &str) -> bool {
        self.enabled
            && !self.disabled_packages.contains(package)
            && !self.disabled_skills.contains(&format!("{package}/{name}"))
    }
    fn validate(&self, snapshot: Option<&Snapshot>) -> Result<()> {
        if self.mandatory.len() > MAX_RULES
            || self.disabled_skills.len() > MAX_RULES
            || self.public_skills.len() > MAX_RULES
            || self.disabled_packages.len() > 128
        {
            return Err(SkillError::Limit);
        }
        let Some(snapshot) = snapshot else {
            return if self == &Self::default() {
                Ok(())
            } else {
                Err(SkillError::Policy)
            };
        };
        for package in &self.disabled_packages {
            if !snapshot.packages.contains_key(package) {
                return Err(SkillError::Policy);
            }
        }
        for path in self.disabled_skills.iter().chain(&self.public_skills) {
            let Some((package, name)) = path.split_once('/') else {
                return Err(SkillError::Policy);
            };
            snapshot
                .skill(package, name)
                .map_err(|_| SkillError::Policy)?;
        }
        // One explicit rule per skill/scope. Different scopes may coexist,
        // but the same skill cannot have two priorities for the same scope.
        let mut keys = BTreeSet::new();
        for rule in &self.mandatory {
            let path = rule.skill.path()?;
            snapshot
                .skill(&rule.skill.package, &rule.skill.name)
                .map_err(|_| SkillError::Policy)?;
            if !(-1000..=1000).contains(&rule.priority) {
                return Err(SkillError::Policy);
            }
            let scope = match &rule.scope {
                Applicability::All => "all".into(),
                Applicability::Service { id } if slug(id) => format!("service:{id}"),
                _ => return Err(SkillError::Policy),
            };
            if !keys.insert((path, scope)) {
                return Err(SkillError::Policy);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    approved: bool,
    snapshot: Snapshot,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceState {
    spec: SourceSpec,
    generation: u64,
    active: Option<String>,
    settings: Settings,
    revisions: BTreeMap<String, Revision>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RevisionInfo {
    pub digest: String,
    pub commit: Option<String>,
    pub parent_revision: Option<String>,
    pub approved: bool,
    pub packages: usize,
    pub skills: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SourceInfo {
    pub source: SourceSpec,
    pub generation: u64,
    pub active: Option<String>,
    pub settings: Settings,
    pub revisions: Vec<RevisionInfo>,
}
impl SourceState {
    pub fn new(spec: SourceSpec) -> Result<Self> {
        spec.validate()?;
        Ok(Self {
            spec,
            generation: 0,
            active: None,
            settings: Settings::default(),
            revisions: BTreeMap::new(),
        })
    }
    pub fn info(&self) -> SourceInfo {
        SourceInfo {
            source: self.spec.clone(),
            generation: self.generation,
            active: self.active.clone(),
            settings: self.settings.clone(),
            revisions: self
                .revisions
                .iter()
                .map(|(digest, r)| RevisionInfo {
                    digest: digest.clone(),
                    commit: r.snapshot.commit.clone(),
                    parent_revision: r.snapshot.parent_revision.clone(),
                    approved: r.approved,
                    packages: r.snapshot.packages.len(),
                    skills: r.snapshot.packages.values().map(|p| p.skills.len()).sum(),
                })
                .collect(),
        }
    }
    fn compare(&self, expected: u64) -> Result<u64> {
        if self.generation != expected {
            return Err(SkillError::Conflict);
        }
        expected.checked_add(1).ok_or(SkillError::Limit)
    }
    pub fn stage(&mut self, expected: u64, snapshot: Snapshot) -> Result<String> {
        let next = self.compare(expected)?;
        if snapshot.source != self.spec {
            return Err(SkillError::InvalidSource);
        }
        snapshot.validate()?;
        if let Some(parent) = &snapshot.parent_revision
            && self.snapshot(parent)?.commit != snapshot.commit
        {
            return Err(SkillError::Integrity);
        }
        let digest = snapshot.digest()?;
        if self.revisions.contains_key(&digest) {
            return Ok(digest);
        }
        if self.revisions.len() >= MAX_REVISIONS {
            return Err(SkillError::Limit);
        }
        self.revisions.insert(
            digest.clone(),
            Revision {
                approved: false,
                snapshot,
            },
        );
        self.generation = next;
        Ok(digest)
    }
    /// Refresh one approved GitHub library as a single active snapshot.
    /// The digest/generation are internal integrity and CAS markers, not a
    /// user-facing history. Keep pending drafts; retire superseded approved
    /// upstream snapshots only after the replacement passes every check.
    pub fn sync_upstream(&mut self, expected: u64, snapshot: Snapshot) -> Result<Option<String>> {
        let next = self.compare(expected)?;
        if self.spec.kind != SourceKind::Github || !self.settings.enabled {
            return Err(SkillError::Disabled);
        }
        let (_, active) = self.active_snapshot()?.ok_or(SkillError::Disabled)?;
        if snapshot.source != self.spec
            || snapshot.parent_revision.is_some()
            || snapshot.commit.is_none()
        {
            return Err(SkillError::InvalidSource);
        }
        snapshot.validate()?;
        if snapshot.commit == active.commit
            && active.parent_revision.is_none()
            && self.revisions.len() == 1
            && self.settings.mandatory.is_empty()
            && self.settings.public_skills.is_empty()
        {
            return Ok(None);
        }
        let mut settings = self.settings.clone();
        settings
            .disabled_packages
            .retain(|package| snapshot.packages.contains_key(package));
        settings.disabled_skills.retain(|path| {
            path.split_once('/')
                .is_some_and(|(package, name)| snapshot.skill(package, name).is_ok())
        });
        // Legacy publication and mandatory-policy settings do not belong to
        // the read-only GitHub mirror and must not block upstream changes.
        settings.public_skills.clear();
        settings.mandatory.clear();
        settings.validate(Some(&snapshot))?;
        let digest = snapshot.digest()?;
        // GitHub is the source of truth. No stored history or editable drafts.
        self.revisions.clear();
        self.revisions.insert(
            digest.clone(),
            Revision {
                approved: true,
                snapshot,
            },
        );

        self.settings = settings;
        self.active = Some(digest.clone());
        self.generation = next;
        Ok(Some(digest))
    }

    /// Operator confirms the exact candidate digest. Activating a previous
    /// approved snapshot is the same explicit action, without a network fetch.
    pub fn activate(&mut self, expected: u64, digest: &str) -> Result<()> {
        let next = self.compare(expected)?;
        let revision = self.revisions.get(digest).ok_or(SkillError::NotFound)?;
        if revision.snapshot.digest()? != digest {
            return Err(SkillError::Integrity);
        }
        self.settings.validate(Some(&revision.snapshot))?;
        self.revisions.get_mut(digest).unwrap().approved = true;
        self.active = Some(digest.to_owned());
        self.generation = next;
        Ok(())
    }
    pub fn configure(&mut self, expected: u64, settings: Settings) -> Result<()> {
        let next = self.compare(expected)?;
        settings.validate(self.active_snapshot()?.map(|(_, s)| s))?;
        self.settings = settings;
        self.generation = next;
        Ok(())
    }
    pub fn remove_revision(&mut self, expected: u64, digest: &str) -> Result<()> {
        let next = self.compare(expected)?;
        if self.active.as_deref() == Some(digest) {
            return Err(SkillError::Conflict);
        }
        if self.revisions.remove(digest).is_none() {
            return Err(SkillError::NotFound);
        }
        self.generation = next;
        Ok(())
    }
    fn active_snapshot(&self) -> Result<Option<(&str, &Snapshot)>> {
        let Some(digest) = self.active.as_deref() else {
            return Ok(None);
        };
        let revision = self.revisions.get(digest).ok_or(SkillError::Integrity)?;
        if !revision.approved
            || revision.snapshot.source != self.spec
            || revision.snapshot.digest()? != digest
        {
            return Err(SkillError::Integrity);
        }
        Ok(Some((digest, &revision.snapshot)))
    }
    pub fn bootstrap(&self, service: Option<&str>) -> Result<Bootstrap> {
        if service.is_some_and(|id| !slug(id)) {
            return Err(SkillError::InvalidSource);
        }
        let mut result = Bootstrap {
            generation: self.generation,
            skills: vec![],
            mandatory: vec![],
            advisory_only: true,
        };
        let active = self.active_snapshot()?;
        self.settings.validate(active.map(|(_, s)| s))?;
        let Some((digest, snapshot)) = active else {
            return Ok(result);
        };
        for (package, p) in &snapshot.packages {
            for (name, skill) in &p.skills {
                if !self.settings.skill_enabled(package, name) {
                    continue;
                }
                let summary = SkillSummary {
                    source: self.spec.id.clone(),
                    package: package.clone(),
                    package_version: p.version.clone(),
                    name: name.clone(),
                    description: skill.description.clone(),
                    revision: digest.into(),
                    commit: snapshot.commit.clone(),
                    parent_revision: snapshot.parent_revision.clone(),
                    public: self
                        .settings
                        .public_skills
                        .contains(&format!("{package}/{name}")),
                };
                // A service-specific rule is more specific than the global
                // rule for the same skill; neither overrides external authority.
                let rule = self
                    .settings
                    .mandatory
                    .iter()
                    .filter(|r| r.skill.package == *package && r.skill.name == *name)
                    .filter(|r| match &r.scope {
                        Applicability::All => true,
                        Applicability::Service { id } => service == Some(id),
                    })
                    .max_by_key(|r| matches!(r.scope, Applicability::Service { .. }));
                if let Some(rule) = rule {
                    result.mandatory.push(RequiredSkill {
                        skill: summary.clone(),
                        priority: rule.priority,
                        scope: rule.scope.clone(),
                    });
                }
                result.skills.push(summary);
            }
        }
        result.mandatory.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| a.skill.package.cmp(&b.skill.package))
                .then_with(|| a.skill.name.cmp(&b.skill.name))
        });
        Ok(result)
    }
    fn selected(&self, revision: &str, key: &SkillKey) -> Result<&Skill> {
        key.path()?;
        let (active, snapshot) = self.active_snapshot()?.ok_or(SkillError::Disabled)?;
        // Do not silently substitute content after a revision switch.
        if revision != active {
            return Err(SkillError::Conflict);
        }
        self.settings.validate(Some(snapshot))?;
        if !self.settings.skill_enabled(&key.package, &key.name) {
            return Err(SkillError::Disabled);
        }
        snapshot.skill(&key.package, &key.name)
    }
    /// One authoritative active snapshot and matching generation; never export a draft.
    pub(super) fn export_archive(&self, request: &ExportRequest) -> Result<Vec<u8>> {
        if self.generation != request.generation {
            return Err(SkillError::Conflict);
        }
        let (revision, snapshot) = self.active_snapshot()?.ok_or(SkillError::Disabled)?;
        if revision != request.revision {
            return Err(SkillError::Conflict);
        }
        self.settings.validate(Some(snapshot))?;
        let bootstrap = self.bootstrap(None)?;
        let selected = bootstrap
            .skills
            .into_iter()
            .filter(|skill| match &request.target {
                ExportTarget::Skill { package, name } => {
                    &skill.package == package && &skill.name == name
                }
                ExportTarget::Package { package } => &skill.package == package,
                ExportTarget::Marketplace => true,
            })
            .collect::<Vec<_>>();
        if selected.is_empty() {
            return Err(SkillError::Disabled);
        }
        if !request.allow_private && selected.iter().any(|skill| !skill.public) {
            return Err(SkillError::PrivateExport);
        }
        super::export::build(snapshot, request, &selected)
    }

    pub fn list_files(&self, revision: &str, key: &SkillKey) -> Result<Vec<FileInfo>> {
        Ok(self.selected(revision, key)?.list_files())
    }
    pub fn read(
        &self,
        revision: &str,
        key: &SkillKey,
        path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ReadChunk> {
        self.selected(revision, key)?
            .read(revision, path, offset, limit)
    }
}

impl SourceState {
    /// Storage keeps immutable snapshots separate from small revision metadata.
    pub(super) fn restore(
        info: SourceInfo,
        snapshots: BTreeMap<String, Snapshot>,
        active_only: bool,
    ) -> Result<Self> {
        info.source.validate()?;
        let limit = if info.source.kind == SourceKind::Github {
            MAX_REVISIONS * 2 // Current import plus retained drafts and their referenced parents.
        } else {
            MAX_REVISIONS
        };
        if info.revisions.len() > limit || info.generation > i64::MAX as u64 {
            return Err(SkillError::Integrity);
        }
        let mut revisions = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for r in &info.revisions {
            if !seen.insert(r.digest.clone()) {
                return Err(SkillError::Integrity);
            }
            if active_only && info.active.as_deref() != Some(&r.digest) {
                continue;
            }
            let snapshot = snapshots.get(&r.digest).ok_or(SkillError::Integrity)?;
            if snapshot.source != info.source
                || snapshot.commit != r.commit
                || snapshot.parent_revision != r.parent_revision
                || snapshot.digest()? != r.digest
                || snapshot.packages.len() != r.packages
                || snapshot
                    .packages
                    .values()
                    .map(|p| p.skills.len())
                    .sum::<usize>()
                    != r.skills
            {
                return Err(SkillError::Integrity);
            }
            revisions.insert(
                r.digest.clone(),
                Revision {
                    approved: r.approved,
                    snapshot: snapshot.clone(),
                },
            );
        }
        if revisions.len() != snapshots.len() {
            return Err(SkillError::Integrity);
        }
        let result = Self {
            spec: info.source,
            generation: info.generation,
            active: info.active,
            settings: info.settings,
            revisions,
        };
        result
            .settings
            .validate(result.active_snapshot()?.map(|(_, s)| s))?;
        Ok(result)
    }
    pub(super) fn snapshot(&self, digest: &str) -> Result<&Snapshot> {
        let r = self.revisions.get(digest).ok_or(SkillError::NotFound)?;
        if r.snapshot.digest()? != digest || r.snapshot.source != self.spec {
            return Err(SkillError::Integrity);
        }
        Ok(&r.snapshot)
    }
    /// Review is an operator-only operation and deliberately includes disabled
    /// candidates, so an operator can inspect their exact content before approval.
    pub fn review(&self, digest: &str) -> Result<Vec<SkillSummary>> {
        let snapshot = self.snapshot(digest)?;
        let mut result = vec![];
        for (package, p) in &snapshot.packages {
            for (name, skill) in &p.skills {
                result.push(SkillSummary {
                    source: self.spec.id.clone(),
                    package: package.clone(),
                    package_version: p.version.clone(),
                    name: name.clone(),
                    description: skill.description.clone(),
                    revision: digest.into(),
                    commit: snapshot.commit.clone(),
                    parent_revision: snapshot.parent_revision.clone(),
                    public: false,
                });
            }
        }
        Ok(result)
    }
    pub fn review_files(&self, digest: &str, key: &SkillKey) -> Result<Vec<FileInfo>> {
        key.path()?;
        Ok(self
            .snapshot(digest)?
            .skill(&key.package, &key.name)?
            .list_files())
    }
    pub fn review_read(
        &self,
        digest: &str,
        key: &SkillKey,
        path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ReadChunk> {
        key.path()?;
        self.snapshot(digest)?
            .skill(&key.package, &key.name)?
            .read(digest, path, offset, limit)
    }
}
