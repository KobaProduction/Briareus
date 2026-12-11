//! One current GitHub library per source. No drafts, approval workflow or revision history.
use super::*;
use schemars::JsonSchema;
use std::collections::BTreeSet;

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

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Settings {
    pub enabled: bool,
    #[serde(default)]
    pub disabled_packages: BTreeSet<String>,
    #[serde(default)]
    pub disabled_skills: BTreeSet<String>,
}
impl Settings {
    fn skill_enabled(&self, package: &str, name: &str) -> bool {
        self.enabled
            && !self.disabled_packages.contains(package)
            && !self.disabled_skills.contains(&format!("{package}/{name}"))
    }
    pub(crate) fn reconcile(&mut self, snapshot: &Snapshot) {
        self.disabled_packages
            .retain(|p| snapshot.packages.contains_key(p));
        self.disabled_skills.retain(|path| {
            path.split_once('/')
                .is_some_and(|(package, name)| snapshot.skill(package, name).is_ok())
        });
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SourceInfo {
    pub source: SourceSpec,
    pub generation: u64,
    /// Current content digest, used only to detect stale reads.
    pub active: Option<String>,
    pub settings: Settings,
    pub commit: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SourceState {
    info: SourceInfo,
    snapshot: Option<Snapshot>,
}
impl SourceState {
    pub fn new(source: SourceSpec) -> Result<Self> {
        source.validate()?;
        if source.kind != SourceKind::Github {
            return Err(SkillError::InvalidSource);
        }
        Ok(Self {
            info: SourceInfo {
                source,
                generation: 0,
                active: None,
                settings: Settings::default(),
                commit: None,
            },
            snapshot: None,
        })
    }
    pub fn restore(info: SourceInfo, snapshot: Option<Snapshot>) -> Result<Self> {
        info.source.validate()?;
        if info.source.kind != SourceKind::Github {
            return Err(SkillError::InvalidSource);
        }
        if info.generation > i64::MAX as u64 {
            return Err(SkillError::Integrity);
        }
        match (&info.active, &snapshot) {
            (None, None) if info.commit.is_none() => {}
            (Some(digest), Some(snapshot))
                if snapshot.source == info.source
                    && snapshot.commit == info.commit
                    && snapshot.digest()? == *digest =>
            {
                snapshot.validate()?
            }
            _ => return Err(SkillError::Integrity),
        }
        Ok(Self { info, snapshot })
    }
    pub fn info(&self) -> SourceInfo {
        self.info.clone()
    }
    pub fn snapshot(&self) -> Option<&Snapshot> {
        self.snapshot.as_ref()
    }
    fn next_generation(&self, expected: u64) -> Result<u64> {
        if self.info.generation != expected {
            return Err(SkillError::Conflict);
        }
        expected.checked_add(1).ok_or(SkillError::Limit)
    }
    /// GitHub import/refresh atomically replaces exactly the current library.
    pub fn replace(&mut self, expected: u64, snapshot: Snapshot) -> Result<bool> {
        let next = self.next_generation(expected)?;
        if snapshot.source != self.info.source || snapshot.commit.is_none() {
            return Err(SkillError::InvalidSource);
        }
        snapshot.validate()?;
        let digest = snapshot.digest()?;
        if self.info.active.as_deref() == Some(&digest) {
            return Ok(false);
        }
        self.info.settings.reconcile(&snapshot);
        self.info.settings.enabled = true;
        self.info.commit = snapshot.commit.clone();
        self.info.active = Some(digest);
        self.info.generation = next;
        self.snapshot = Some(snapshot);
        Ok(true)
    }
    pub fn configure(&mut self, expected: u64, mut settings: Settings) -> Result<()> {
        let next = self.next_generation(expected)?;
        if let Some(snapshot) = &self.snapshot {
            settings.reconcile(snapshot);
        } else if settings.enabled
            || !settings.disabled_packages.is_empty()
            || !settings.disabled_skills.is_empty()
        {
            return Err(SkillError::Disabled);
        }
        self.info.settings = settings;
        self.info.generation = next;
        Ok(())
    }
    pub fn bootstrap(&self, service: Option<&str>) -> Result<Bootstrap> {
        if service.is_some_and(|s| !slug(s)) {
            return Err(SkillError::InvalidSource);
        }
        let mut result = Bootstrap {
            generation: self.info.generation,
            skills: vec![],
        };
        if !self.info.settings.enabled {
            return Ok(result);
        }
        let Some(snapshot) = &self.snapshot else {
            return Ok(result);
        };
        for (package, p) in &snapshot.packages {
            for (name, skill) in &p.skills {
                if self.info.settings.skill_enabled(package, name) {
                    result.skills.push(self.summary(package, name, p, skill)?);
                }
            }
        }
        Ok(result)
    }
    fn summary(
        &self,
        package: &str,
        name: &str,
        p: &Package,
        skill: &Skill,
    ) -> Result<SkillSummary> {
        Ok(SkillSummary {
            source: self.info.source.id.clone(),
            package: package.into(),
            package_version: p.version.clone(),
            name: name.into(),
            description: skill.description.clone(),
            revision: self.info.active.clone().ok_or(SkillError::Disabled)?,
            commit: self.info.commit.clone(),
        })
    }
    fn current(&self, digest: &str) -> Result<&Snapshot> {
        if self.info.active.as_deref() != Some(digest) {
            return Err(SkillError::Conflict);
        }
        self.snapshot.as_ref().ok_or(SkillError::Disabled)
    }
    fn selected(&self, digest: &str, key: &SkillKey) -> Result<&Skill> {
        key.path()?;
        if !self.info.settings.skill_enabled(&key.package, &key.name) {
            return Err(SkillError::Disabled);
        }
        self.current(digest)?.skill(&key.package, &key.name)
    }
    pub fn list_files(&self, digest: &str, key: &SkillKey) -> Result<Vec<FileInfo>> {
        Ok(self.selected(digest, key)?.list_files())
    }
    pub fn read(
        &self,
        digest: &str,
        key: &SkillKey,
        path: &str,
        offset: usize,
        limit: usize,
    ) -> Result<ReadChunk> {
        self.selected(digest, key)?
            .read(digest, path, offset, limit)
    }
    pub fn review(&self, digest: &str) -> Result<Vec<SkillSummary>> {
        let snapshot = self.current(digest)?;
        let mut rows = vec![];
        for (package, p) in &snapshot.packages {
            for (name, skill) in &p.skills {
                rows.push(self.summary(package, name, p, skill)?);
            }
        }
        Ok(rows)
    }
    pub fn review_files(&self, digest: &str, key: &SkillKey) -> Result<Vec<FileInfo>> {
        key.path()?;
        Ok(self
            .current(digest)?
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
        self.current(digest)?
            .skill(&key.package, &key.name)?
            .read(digest, path, offset, limit)
    }
}
