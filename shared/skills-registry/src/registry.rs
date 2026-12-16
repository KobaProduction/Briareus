//! One current GitHub library per source. No drafts, approval workflow or revision history.
use super::*;
use schemars::JsonSchema;
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
pub struct ReadRequest<'a> {
    pub digest: &'a str,
    pub path: &'a str,
    pub offset: usize,
    pub limit: usize,
}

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

    pub(crate) fn set_package_enabled(
        &mut self,
        package: String,
        enabled: bool,
        skills: &[SkillSummary],
    ) -> Result<()> {
        if !skills.iter().any(|skill| skill.package == package) {
            return Err(SkillError::NotFound);
        }
        update_disabled(&mut self.disabled_packages, package, enabled);
        Ok(())
    }

    pub(crate) fn set_skill_enabled(
        &mut self,
        key: SkillKey,
        enabled: bool,
        skills: &[SkillSummary],
    ) -> Result<()> {
        if !skills
            .iter()
            .any(|skill| skill.package == key.package && skill.name == key.name)
        {
            return Err(SkillError::NotFound);
        }
        update_disabled(&mut self.disabled_skills, key.path()?, enabled);
        Ok(())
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

fn update_disabled<T: Ord>(disabled: &mut BTreeSet<T>, key: T, enabled: bool) {
    if enabled {
        disabled.remove(&key);
    } else {
        disabled.insert(key);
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
fn validate_restored_snapshot(info: &SourceInfo, snapshot: &Option<Snapshot>) -> Result<()> {
    match (&info.active, snapshot) {
        (None, None) if info.commit.is_none() => Ok(()),
        (Some(digest), Some(snapshot))
            if snapshot.source == info.source
                && snapshot.commit == info.commit
                && snapshot.digest()? == *digest =>
        {
            snapshot.validate()
        }
        _ => Err(SkillError::Integrity),
    }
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
        validate_restored_snapshot(&info, &snapshot)?;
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
        Ok(Bootstrap {
            generation: self.info.generation,
            skills: self.bootstrap_skills()?,
        })
    }

    fn bootstrap_skills(&self) -> Result<Vec<SkillSummary>> {
        if !self.info.settings.enabled {
            return Ok(Vec::new());
        }
        let Some(snapshot) = &self.snapshot else {
            return Ok(Vec::new());
        };
        self.visible_summaries(snapshot)
    }

    fn visible_summaries(&self, snapshot: &Snapshot) -> Result<Vec<SkillSummary>> {
        let mut result = Vec::new();
        for (package, details) in &snapshot.packages {
            for (name, skill) in &details.skills {
                if self.info.settings.skill_enabled(package, name) {
                    result.push(self.summary(
                        SkillKey {
                            package: package.clone(),
                            name: name.clone(),
                        },
                        details,
                        skill,
                    )?);
                }
            }
        }
        Ok(result)
    }
    fn summary(&self, key: SkillKey, package: &Package, skill: &Skill) -> Result<SkillSummary> {
        Ok(SkillSummary {
            source: self.info.source.id.clone(),
            package: key.package,
            package_version: package.version.clone(),
            name: key.name,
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
    pub fn read(&self, key: &SkillKey, request: ReadRequest<'_>) -> Result<ReadChunk> {
        self.selected(request.digest, key)?.read(
            request.digest,
            request.path,
            request.offset,
            request.limit,
        )
    }

    pub fn review(&self, digest: &str) -> Result<Vec<SkillSummary>> {
        let snapshot = self.current(digest)?;
        let mut rows = vec![];
        for (package, p) in &snapshot.packages {
            for (name, skill) in &p.skills {
                rows.push(self.summary(
                    SkillKey {
                        package: package.clone(),
                        name: name.clone(),
                    },
                    p,
                    skill,
                )?);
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
    pub fn review_read(&self, key: &SkillKey, request: ReadRequest<'_>) -> Result<ReadChunk> {
        key.path()?;
        self.current(request.digest)?
            .skill(&key.package, &key.name)?
            .read(request.digest, request.path, request.offset, request.limit)
    }
}

#[cfg(test)]
mod visibility_tests {
    use super::*;

    fn available_skills() -> [SkillSummary; 1] {
        [SkillSummary {
            source: "fixture".into(),
            package: "fixture".into(),
            package_version: "1.0".into(),
            name: "demo".into(),
            description: "Fixture skill".into(),
            revision: "a".repeat(64),
            commit: None,
        }]
    }

    fn visibility_fixture() -> (Settings, SkillKey, [SkillSummary; 1]) {
        let skills = available_skills();
        let settings = Settings {
            enabled: true,
            ..Settings::default()
        };
        let key = SkillKey {
            package: "fixture".into(),
            name: "demo".into(),
        };
        (settings, key, skills)
    }

    #[test]
    fn package_and_skill_visibility_are_independent() {
        let (mut settings, key, skills) = visibility_fixture();
        settings
            .set_package_enabled("fixture".into(), false, &skills)
            .unwrap();
        settings
            .set_skill_enabled(key.clone(), false, &skills)
            .unwrap();
        settings
            .set_package_enabled("fixture".into(), true, &skills)
            .unwrap();
        assert!(!settings.skill_enabled("fixture", "demo"));
        settings.set_skill_enabled(key, true, &skills).unwrap();
        assert!(settings.skill_enabled("fixture", "demo"));
    }

    #[test]
    fn unknown_visibility_targets_are_rejected_without_mutation() {
        let skills = available_skills();
        let mut settings = Settings::default();
        let original = settings.clone();
        let missing = SkillKey {
            package: "fixture".into(),
            name: "missing".into(),
        };
        assert_eq!(
            settings.set_package_enabled("missing".into(), false, &skills),
            Err(SkillError::NotFound)
        );
        assert_eq!(
            settings.set_skill_enabled(missing, false, &skills),
            Err(SkillError::NotFound)
        );
        assert_eq!(settings, original);
    }
}
